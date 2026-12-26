//! What AI drafts may say about data: the values that columns such as a status
//! or a channel hold, and which of a draft's conditions do not fit them.
use crate::bq::types::Ty;
use crate::grid::frame::Frame;
use crate::sql::{Kind, lex};

/// A column with few values, from a sample of the table.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub table: String,
    pub name: String,
    pub values: Vec<String>,
    /// The sample was the whole table.
    pub all: bool,
}

/// Rows to read, as `(start, count)`. Tables are often sorted, so a few places
/// say more than the top does.
pub fn places(rows: u64) -> Vec<(u64, u64)> {
    const N: u64 = 5;
    if rows <= 500 { vec![(0, 500)] } else { (0..N).map(|i| ((rows - 100) * i / (N - 1), 100)).collect() }
}

/// Picks columns such as a status or a channel. Names, emails and other free
/// text have too many different values and stay out.
pub fn columns(table: &str, parts: &[Frame], all: bool) -> Vec<Column> {
    let Some(first) = parts.first() else { return vec![] };
    let mut out = vec![];
    for (c, field) in first.fields.iter().enumerate().filter(|(_, x)| x.ty == Ty::String && !x.repeated) {
        let mut values: Vec<String> = vec![];
        let mut rows = 0;
        for f in parts {
            for r in (0..f.len).filter(|&r| !f.cols[c].is_null(r)) {
                let s = f.text(c, r);
                rows += 1;
                if values.len() <= MANY && !values.iter().any(|x| **x == *s) {
                    values.push(s.to_string());
                }
            }
        }
        if (1..=MANY).contains(&values.len()) && rows >= values.len() * 3 && values.iter().all(|s| s.len() <= 30 && !s.contains(['\'', '\n'])) {
            values.sort();
            out.push(Column { table: table.into(), name: field.name.clone(), values, all });
        }
    }
    out
}
const MANY: usize = 20;

fn quoted(v: &[String]) -> String {
    v.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")
}

/// Letters and digits in lower case, so that `Gift card` is `gift_card`.
fn plain(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Everything known about columns of this name. Tables share their keys, so a
/// value from one is good in another.
fn known<'a>(cols: &'a [Column], name: &str) -> Vec<&'a String> {
    let mut v: Vec<_> = cols.iter().filter(|c| c.name.eq_ignore_ascii_case(name)).flat_map(|c| &c.values).collect();
    v.sort();
    v.dedup();
    v
}

/// Whether the request mentions a value.
fn asked(request: &str, value: &str) -> bool {
    let words: Vec<String> = request.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(plain).collect();
    let v = plain(value);
    // Whole words, one or several: `app` is not in `apple`.
    !v.is_empty() && (0..words.len()).any(|i| {
        let mut s = String::new();
        words[i..].iter().any(|w| {
            s += w;
            s == v || s.strip_suffix('s') == Some(&v)
        })
    })
}

/// The lines about values in the prompt.
pub fn notes(cols: &[Column], used: &[String]) -> String {
    let mut out = String::new();
    let mut done: Vec<&str> = vec![];
    for c in cols.iter().filter(|c| used.contains(&c.table)) {
        let v: Vec<String> = known(cols, &c.name).into_iter().cloned().collect();
        // One value says little and tempts a model to filter on it.
        if v.len() > 1 && !done.contains(&c.name.as_str()) {
            done.push(&c.name);
            out += &format!("  {}: {}\n", c.name, quoted(&v));
        }
    }
    if out.is_empty() { out } else { format!("Some values of columns, spelled exactly like this. There may be others:\n{out}") }
}

/// A `column = 'text'`, `!=` or part of `in (…)`, and where the text is.
struct Test {
    col: String,
    val: String,
    at: std::ops::Range<usize>,
}

fn tests(sql: &str) -> Vec<Test> {
    let toks: Vec<_> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let text = |i: usize| toks[i].text(sql);
    let mut out = vec![];
    for i in 2..toks.len() {
        if toks[i].kind != Kind::Str {
            continue;
        }
        let mut k = i - 1;
        if matches!(text(k), "(" | ",") {
            while k > 1 && (text(k) == "," || toks[k].kind == Kind::Str) {
                k -= 1;
            }
            if text(k) != "(" || !toks[k - 1].is(sql, "in") {
                continue;
            }
            k -= if k > 2 && toks[k - 2].is(sql, "not") { 2 } else { 1 };
        } else if !matches!(text(k), "=" | "!=" | "<>") {
            continue;
        }
        // `day` and `type` are fine names for a column.
        if k > 0 && matches!(toks[k - 1].kind, Kind::Ident | Kind::Quoted | Kind::Keyword | Kind::Type | Kind::Function) && !toks[k - 1].is(sql, "end") {
            let val = text(i).trim_matches(['\'', '"']).to_string();
            out.push(Test { col: text(k - 1).trim_matches('`').to_string(), val, at: toks[i].start..toks[i].end });
        }
    }
    out
}

/// Corrects what needs no model: the spelling of a value, and a value that
/// stands where the request names another one of the same column.
pub fn correct(request: &str, sql: &str, cols: &[Column]) -> String {
    let all = tests(sql);
    let mut out = sql.to_string();
    for t in all.iter().rev() {
        let known = known(cols, &t.col);
        let alike = known.iter().find(|v| ***v != t.val && plain(v) == plain(&t.val)).filter(|_| !known.contains(&&t.val));
        let meant: Vec<_> = known.iter().filter(|v| asked(request, v)).collect();
        let lone = all.iter().filter(|x| x.col.eq_ignore_ascii_case(&t.col)).count() == 1;
        let new = match (alike, &meant[..]) {
            (Some(v), _) => v,
            (None, [v]) if lone && !asked(request, &t.val) => *v,
            _ => continue,
        };
        out.replace_range(t.at.clone(), &format!("'{new}'"));
    }
    out
}

/// A condition on the wrong column, or one that was made up, as a complaint for
/// the model. A value the request names is never one: it may be rare.
pub fn complaint(request: &str, sql: &str, cols: &[Column]) -> Option<String> {
    let mut out = String::new();
    for t in tests(sql) {
        let here = known(cols, &t.col);
        if here.is_empty() || here.contains(&&t.val) {
            continue;
        }
        let other = cols.iter().filter(|c| !c.name.eq_ignore_ascii_case(&t.col)).find_map(|c| Some((c, c.values.iter().find(|v| plain(v) == plain(&t.val))?)));
        if let Some((c, v)) = other {
            out += &format!("'{v}' is a value of {} in {}, not of {}. ", c.name, c.table, t.col);
        } else if !asked(request, &t.val) {
            out += &format!("The request does not mention {} = '{}'. Remove that condition. ", t.col, t.val);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Whether a second draft kept to the request: no new value that nobody named.
pub fn faithful(request: &str, before: &str, after: &str) -> bool {
    let old = tests(before);
    let new = tests(after);
    // A value the request names must not vanish either.
    new.iter().all(|t| asked(request, &t.val) || old.iter().any(|o| o.val == t.val)) && old.iter().filter(|o| asked(request, &o.val)).all(|o| new.iter().any(|t| plain(&t.val) == plain(&o.val)))
}

/// What a draft takes for granted, for the user to check, and whether any of
/// it is doubtful.
pub fn assumes(request: &str, sql: &str, cols: &[Column]) -> (String, bool) {
    let (mut fine, mut extra, mut missing) = (vec![], vec![], vec![]);
    for t in tests(sql) {
        let here = known(cols, &t.col);
        let s = format!("{} '{}'", t.col, t.val);
        if here.is_empty() || here.contains(&&t.val) {
            let list = if here.is_empty() || asked(request, &t.val) { &mut fine } else { &mut extra };
            // The other values show a near miss, such as `card` for a gift card.
            let s = if (2..=6).contains(&here.len()) { format!("{s} (of {})", here.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")) } else { s };
            if !list.contains(&s) {
                list.push(s);
            }
        } else {
            let all = cols.iter().filter(|c| c.name.eq_ignore_ascii_case(&t.col)).all(|c| c.all);
            let has: Vec<String> = here.iter().take(6).map(|v| v.to_string()).collect();
            let s = format!("{s} is {} ({} has {}{})", if all { "in no row" } else { "not in the rows sampled" }, t.col, has.join(", "), if here.len() > 6 { ", …" } else { "" });
            if !missing.contains(&s) {
                missing.push(s);
            }
        }
    }
    let mut out = String::new();
    for (lead, mut v) in [("It relies on", fine), ("You did not ask for", extra), ("Careful:", missing.clone())] {
        v.truncate(3);
        if !v.is_empty() {
            out += &format!("{lead} {}. ", v.join(", "));
        }
    }
    if let Some(g) = clause(sql, "group") {
        out += &format!("Groups by {g}. ");
    }
    if let Some(g) = clause(sql, "partition") {
        out += &format!("Ranks or compares within {g}. ");
    }
    (out.clone(), !missing.is_empty() || out.contains("You did not"))
}

/// The columns of the last `group by` or `partition by`, unless they are only numbers.
fn clause(sql: &str, word: &str) -> Option<String> {
    let toks: Vec<_> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let i = (1..toks.len()).rev().find(|&i| toks[i].is(sql, "by") && toks[i - 1].is(sql, word))?;
    let mut depth = 0;
    let end = toks[i + 1..].iter().take_while(|t| {
        depth += match t.text(sql) { "(" => 1, ")" => -1, _ => 0 };
        depth >= 0 && t.text(sql) != ";" && !(depth == 0 && ["order", "having", "limit", "qualify", "window", "union", "rows", "range"].iter().any(|w| t.is(sql, w)))
    });
    let v: Vec<_> = end.collect();
    let s = &sql[v.first()?.start..v.last()?.end];
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (s.chars().any(char::is_alphabetic) && s.len() <= 60).then_some(s)
}

#[cfg(test)]
mod tests_ {
    use super::*;

    fn col(table: &str, name: &str, v: &[&str], all: bool) -> Column {
        Column { table: table.into(), name: name.into(), values: v.iter().map(|s| s.to_string()).collect(), all }
    }

    fn cols() -> Vec<Column> {
        vec![col("`d.big`", "store", &["chicago"], false), col("`d.o`", "store", &["brooklyn", "chicago"], true), col("`d.o`", "channel", &["social", "web"], true), col("`d.o`", "status", &["placed"], true)]
    }

    #[test]
    fn the_place_asked_for_stays() {
        let c = cols();
        let r = "yearly revenue in Brooklyn";
        assert_eq!(correct(r, "select 1 from `d.big` where store = 'chicago'", &c), "select 1 from `d.big` where store = 'brooklyn'");
        assert_eq!(correct(r, "select 1 from `d.big` where store = 'Brooklyn'", &c), "select 1 from `d.big` where store = 'brooklyn'");
        // Unknown everywhere: kept, and pointed out.
        let q = "select 1 from `d.big` where store = 'Paris'";
        assert_eq!(correct("revenue in Paris", q, &c), q);
        assert!(complaint("revenue in Paris", q, &c).is_none());
        let (s, doubt) = assumes("revenue in Paris", q, &c);
        assert!(doubt && s == "Careful: store 'Paris' is not in the rows sampled (store has brooklyn, chicago). ", "{s}");
        assert!(!faithful("revenue in Paris", q, "select 1 from `d.big` where store = 'chicago'"));
        assert!(!faithful("revenue in Paris", q, "select 1 from `d.big`"));
    }

    #[test]
    fn conditions_nobody_asked_for_are_named() {
        let c = cols();
        let q = "select 1 from `d.o` where channel in ('social') and status = 'placed' and day = '2026-01-01'";
        let (s, doubt) = assumes("social orders", q, &c);
        assert!(doubt && s == "It relies on channel 'social' (of social, web), day '2026-01-01'. You did not ask for status 'placed'. ", "{s}");
        assert!(complaint("all orders", "select 1 from `d.o` where status = 'Shipped'", &c).unwrap().contains("does not mention"));
        assert!(complaint("web orders", "select 1 from `d.o` where store = 'Web'", &c).unwrap().contains("'web' is a value of channel"));
        assert_eq!(assumes("x", "select 'web' as channel, count(*) from t group by week, store order by 1", &c), ("Groups by week, store. ".into(), false));
        assert_eq!(assumes("x", "select rank() over (partition by city order by n desc) from t", &c).0, "Ranks or compares within city. ");
    }

    #[test]
    fn samples_come_from_all_over_a_table() {
        assert_eq!(places(300), [(0, 500)]);
        assert_eq!(places(1_000_100), [(0, 100), (250_000, 100), (500_000, 100), (750_000, 100), (1_000_000, 100)]);
        assert!(notes(&cols(), &["`d.big`".into()]).contains("store: 'brooklyn', 'chicago'"));
        assert!(!notes(&cols(), &["`d.o`".into()]).contains("placed"));
        assert!(asked("paid by gift cards", "gift_card") && !asked("apple orders", "app"));
    }
}
