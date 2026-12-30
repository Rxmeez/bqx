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
                let owned;
                let s: &str = match f.cols[c].str(r) {
                    Some(s) => s,
                    None => {
                        owned = f.text(c, r);
                        &owned
                    }
                };
                rows += 1;
                if !values.iter().any(|x| x == s) {
                    if values.len() >= MANY {
                        // Too many distinct values: no need to scan remaining rows of this column.
                        values.push(String::new());
                        break;
                    }
                    values.push(s.to_string());
                }
            }
            if values.len() > MANY {
                break;
            }
        }
        if (1..=MANY).contains(&values.len()) && rows >= values.len() * 3 && values.iter().all(|s| s.len() <= 30 && !s.contains(['\'', '\n'])) {
            values.sort();
            out.push(Column { table: table.into(), name: field.name.clone(), values, all });
        }
    }
    out
}
/// Non-repeated `STRING` fields of a table, for `tabledata.list?selectedFields=...`
/// so value sampling skips large JSON/RECORD/ARRAY/BYTES columns.
pub fn string_fields(info: &crate::bq::types::TableInfo) -> Vec<crate::bq::types::Field> {
    info.fields.iter().filter(|f| f.ty == Ty::String && !f.repeated).cloned().collect()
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

/// The same, but only from the tables a query reads, when they were sampled.
/// Raw and cleaned tables often spell a value differently.
fn own<'a>(cols: &'a [Column], sql: &str, name: &str) -> Vec<&'a String> {
    cols.iter().filter(|c| c.name.eq_ignore_ascii_case(name) && sql.contains(&*c.table)).flat_map(|c| &c.values).collect()
}

/// A text that a query compares a column with, and where the text is.
struct Test {
    col: String,
    val: String,
    at: std::ops::Range<usize>,
    /// Compared by pattern or in another case, so spelling says nothing.
    loose: bool,
}

impl Test {
    fn holds(&self, v: &str) -> bool {
        if self.loose { !plain(&self.val).is_empty() && plain(v).contains(&plain(&self.val)) } else { v == self.val }
    }
}

fn tests(sql: &str) -> Vec<Test> {
    let toks: Vec<_> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let text = |i: usize| toks.get(i).map_or("", |t| t.text(sql));
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.is(sql, w));
    // `day` and `type` are fine names for a column.
    let name = |i: usize| toks.get(i).is_some_and(|t| matches!(t.kind, Kind::Ident | Kind::Quoted | Kind::Keyword | Kind::Type | Kind::Function)) && !is(i, "end") && !is(i, "then") && !is(i, "else");
    // The column that ends at a token, which may be the `)` of `lower(col)`.
    let column = |i: usize| match text(i) {
        ")" => (0..i).rev().find(|&k| name(k)).map(|k| (k, true)),
        _ => name(i).then_some((i, false)),
    };
    let mut out = vec![];
    for i in 0..toks.len() {
        // Output columns and results of `case` compare nothing.
        if toks[i].kind != Kind::Str || i == 0 || is(i - 1, "then") || is(i - 1, "else") || is(i + 1, "as") {
            continue;
        }
        let mut k = i - 1;
        while k > 0 && (text(k) == "," || toks[k].kind == Kind::Str) {
            k -= 1;
        }
        let list = matches!(text(k), "(" | "[");
        while list && k > 0 && (matches!(text(k), "(" | "[") || is(k, "unnest")) {
            k -= 1;
        }
        let back = |k: usize| k.checked_sub(if k > 0 && is(k - 1, "not") { 2 } else { 1 });
        let found = if list && is(k, "in") {
            back(k).and_then(column)
        } else if matches!(text(i - 1), "=" | "!=" | "<>") {
            i.checked_sub(2).and_then(column)
        } else if is(i - 1, "like") {
            back(i - 1).and_then(column).map(|c| (c.0, true))
        } else if is(i - 1, "when") {
            (0..i).rev().find(|&k| is(k, "case")).and_then(|k| column(k + 1).filter(|_| !is(k + 1, "when")))
        } else if matches!(text(i + 1), "=" | "!=" | "<>") {
            (i + 2..toks.len()).take(3).find(|&k| name(k) && text(k + 1) != "." && text(k + 1) != "(").map(|k| (k, false))
        } else if text(i - 1) == "," && i > 1 && ["starts_with", "ends_with", "contains_substr", "regexp_contains", "strpos", "instr"].iter().any(|f| (0..i).rev().find(|&k| text(k) == "(").is_some_and(|k| k > 0 && is(k - 1, f))) {
            column(i - 2).map(|c| (c.0, true))
        } else {
            None
        };
        let val = text(i).trim_start_matches(['r', 'R']).trim_matches(['\'', '"']).to_string();
        if let Some((k, loose)) = found {
            out.push(Test { col: text(k).trim_matches('`').to_string(), val, at: toks[i].start..toks[i].end, loose });
        }
    }
    out
}

/// Corrects the spelling of a value to that of the table read. Nothing else is
/// ever changed here: a word of the request may be a value by chance, as the
/// `new` in New Orleans.
pub fn correct(sql: &str, cols: &[Column]) -> String {
    let mut out = sql.to_string();
    for t in tests(sql).iter().rev().filter(|t| !t.loose) {
        let (own, known) = (own(cols, sql, &t.col), known(cols, &t.col));
        if own.contains(&&t.val) {
            continue;
        }
        let alike = |v: &&&String| plain(v) == plain(&t.val);
        if let Some(v) = own.iter().find(alike).or_else(|| known.iter().find(alike).filter(|_| !known.contains(&&t.val))) {
            out.replace_range(t.at.clone(), &format!("'{v}'"));
        }
    }
    out
}

/// Conditions on numbers, dates and yes/no columns that the request says
/// nothing about.
fn unasked(request: &str, sql: &str) -> Vec<String> {
    const WORDS: [&str; 13] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve"];
    let toks: Vec<_> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let text = |i: usize| toks.get(i).map_or("", |t| t.text(sql));
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.is(sql, w));
    let low = request.to_lowercase();
    let numbers: Vec<&str> = low.split(|c: char| !c.is_ascii_digit() && c != '.').map(|w| w.trim_matches('.')).collect();
    let said = |v: &str| numbers.contains(&v) || v.parse::<usize>().ok().and_then(|n| WORDS.get(n)).is_some_and(|w| low.split(|c: char| !c.is_alphanumeric()).any(|x| x == *w));
    let named = |col: &str| col.to_lowercase().split('_').any(|w| w.len() > 3 && low.contains(w));
    let mut out = vec![];
    for i in 1..toks.len() {
        let word = matches!(toks[i].kind, Kind::Ident | Kind::Quoted);
        let (op, v) = (text(i + 1), text(i + 2));
        let flag = |i: usize| is(i, "true") || is(i, "false");
        let s = if word && matches!(op, "=" | "!=" | "<>" | "<" | ">" | "<=" | ">=") {
            let (day, at) = if is(i + 2, "date") || is(i + 2, "timestamp") { (text(i + 3), i + 3) } else { (v, i + 2) };
            let year = day.trim_matches(['\'', '"']).get(..4).filter(|y| y.bytes().all(|b| b.is_ascii_digit()));
            let odd = match toks.get(at).map(|t| t.kind) {
                // First and second place come from words such as `best`.
                Some(Kind::Number) => !matches!(day, "0" | "1" | "2") && !said(day),
                Some(Kind::Str) => year.is_some_and(|y| !low.contains(y)),
                _ => flag(at) && !named(text(i)),
            };
            odd.then(|| format!("{} {op} {day}", text(i)))
        } else if word && is(i + 1, "is") && (flag(i + 2) || is(i + 2, "not") && flag(i + 3)) {
            (!named(text(i))).then(|| format!("{} is {}{}", text(i), v, if flag(i + 2) { String::new() } else { format!(" {}", text(i + 3)) }))
        } else if word && ["is_", "has_"].iter().any(|p| text(i).to_lowercase().starts_with(p)) && !matches!(op, "." | "(" | "," | "=" | "!=" | "<>") {
            let k = if text(i - 1) == "." && i > 2 { i - 3 } else { i - 1 };
            let lead = ["where", "and", "or", "not"].iter().any(|w| is(k, w));
            (lead && !is(i + 1, "is") && !named(text(i))).then(|| text(i).to_string())
        } else {
            None
        };
        out.extend(s);
    }
    out
}

/// A condition that keeps only recent rows although the request says nothing
/// about time, such as `= date_trunc(current_date(), month)`.
fn recent(request: &str, sql: &str) -> Option<String> {
    const TIME: &[&str] = &["today", "yesterday", "tomorrow", "current", "currently", "now", "this", "last", "past", "recent", "recently", "since", "ago", "latest", "next", "upcoming", "until", "date", "overdue", "old", "older", "age", "active", "days", "weeks", "months", "years", "hours"];
    let low = request.to_lowercase();
    if low.split(|c: char| !c.is_alphanumeric()).any(|w| TIME.contains(&w)) {
        return None;
    }
    let toks: Vec<_> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let text = |i: usize| toks[i].text(sql);
    (1..toks.len()).filter(|&i| ["current_date", "current_timestamp", "current_datetime"].iter().any(|w| toks[i].is(sql, w))).find_map(|i| {
        // Back over the functions around it, to what it is compared with.
        let k = (0..i).rev().find(|&k| text(k) != "(" && !matches!(toks.get(k + 1).map(|t| t.text(sql)), Some("(")))?;
        let compared = matches!(text(k), "=" | "<" | ">" | "<=" | ">=") || toks[k].is(sql, "between");
        compared.then(|| format!("{} {}", text(k), text(i).to_lowercase()))
    })
}

/// Names and values of the request that the draft does nothing with.
fn unused(request: &str, sql: &str, cols: &[Column]) -> Vec<String> {
    let tests = tests(sql);
    let text = plain(sql);
    let mut out: Vec<String> = vec![];
    // Names stand out by their capitals; the first word of a sentence does not.
    let words: Vec<&str> = request.split_whitespace().collect();
    let name = |w: &str| w.chars().next().is_some_and(char::is_uppercase) && w.chars().any(char::is_lowercase);
    let mut i = 1;
    while i < words.len() {
        let from = i;
        while i < words.len() && name(words[i]) && !words[i - 1].ends_with(['.', '?', '!', ':']) {
            i += 1;
            if words[i - 1].ends_with([',', '.']) {
                break;
            }
        }
        let n = words[from..i].join(" ");
        let n = n.trim_matches(|c: char| !c.is_alphanumeric()).trim_end_matches("'s");
        let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec", "mon", "tue", "wed", "thu", "fri", "sat", "sun"].iter().any(|m| n.to_lowercase().starts_with(m)) && crate::util::width(n) < 10;
        if !n.is_empty() && !month && !text.contains(&plain(n)) {
            out.push(format!("'{n}'"));
        }
        i = i.max(from + 1);
    }
    let by = clause(sql, "group").unwrap_or_default().to_lowercase();
    for c in cols.iter().filter(|c| sql.contains(&*c.table)) {
        // A column that is compared or grouped by was thought of.
        if tests.iter().any(|t| t.col.eq_ignore_ascii_case(&c.name)) || by.contains(&c.name.to_lowercase()) {
            continue;
        }
        for v in known(cols, &c.name).into_iter().filter(|v| v.len() > 3 && asked(request, v) && !text.contains(&plain(v))) {
            let seen = out.iter().any(|o| plain(o).contains(&plain(v)));
            if !seen {
                out.push(format!("{} '{v}'", c.name));
            }
        }
    }
    out
}

/// A condition on the wrong column, or one that was made up, as a complaint for
/// the model. A value the request names is never one: it may be rare.
pub fn complaint(request: &str, sql: &str, cols: &[Column]) -> Option<String> {
    let mut out = String::new();
    for t in tests(sql) {
        let here = known(cols, &t.col);
        if here.is_empty() || here.iter().any(|v| t.holds(v)) {
            continue;
        }
        let other = cols.iter().filter(|c| !c.name.eq_ignore_ascii_case(&t.col)).find_map(|c| Some((c, c.values.iter().find(|v| plain(v) == plain(&t.val))?)));
        if let Some((c, v)) = other {
            out += &format!("'{v}' is a value of {} in {}, not of {}. ", c.name, c.table, t.col);
        } else if !asked(request, &t.val) {
            out += &format!("The request does not mention {} = '{}'. Remove that condition. ", t.col, t.val);
        }
    }
    if let Some(c) = recent(request, sql) {
        out += &format!("The request says nothing about time, but `{c}()` keeps only recent rows. Remove that condition. ");
    }
    (!out.is_empty()).then_some(out)
}

/// Whether a second draft only moved or removed conditions.
pub fn faithful(request: &str, before: &str, after: &str) -> bool {
    let old = tests(before);
    let new = tests(after);
    // A value the request names must not vanish either.
    new.iter().all(|t| old.iter().any(|o| plain(&o.val) == plain(&t.val))) && old.iter().filter(|o| asked(request, &o.val)).all(|o| new.iter().any(|t| plain(&t.val) == plain(&o.val)))
}

/// What a draft takes for granted, for the user to check, and whether any of
/// it is doubtful.
pub fn assumes(request: &str, sql: &str, cols: &[Column]) -> (String, bool) {
    let (mut fine, mut extra, mut missing) = (vec![], vec![], vec![]);
    for t in tests(sql) {
        let here = known(cols, &t.col);
        let s = format!("{} '{}'", t.col, t.val);
        if here.is_empty() || here.iter().any(|v| t.holds(v)) {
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
    for s in unasked(request, sql).into_iter().chain(recent(request, sql).map(|c| format!("only recent rows ({c})"))) {
        if !extra.contains(&s) {
            extra.push(s);
        }
    }
    let idle = unused(request, sql, cols);
    let doubt = !extra.is_empty() || !missing.is_empty() || !idle.is_empty();
    let mut out = String::new();
    for (lead, mut v) in [("It relies on", fine), ("Not in your words:", extra), ("It does not use", idle), ("Careful:", missing)] {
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
    (out, doubt)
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
        assert_eq!(correct("select 1 from `d.big` where store = 'Brooklyn'", &c), "select 1 from `d.big` where store = 'brooklyn'");
        // Another value is never swapped in, only pointed out.
        let q = "select 1 from `d.big` where store = 'chicago'";
        assert_eq!(correct(q, &c), q);
        assert_eq!(assumes(r, q, &c), ("Not in your words: store 'chicago' (of brooklyn, chicago). It does not use 'Brooklyn'. ".into(), true));
        assert_eq!(assumes("orders in brooklyn", "select 1 from `d.o`", &c), ("It does not use store 'brooklyn'. ".into(), true));
        // Unknown everywhere: kept, and pointed out.
        let q = "select 1 from `d.big` where store = 'Paris'";
        assert_eq!(correct(q, &c), q);
        assert!(complaint("revenue in Paris", q, &c).is_none());
        let (s, doubt) = assumes("revenue in Paris", q, &c);
        assert!(doubt && s == "Careful: store 'Paris' is not in the rows sampled (store has brooklyn, chicago). ", "{s}");
        assert!(!faithful("revenue in Paris", q, "select 1 from `d.big` where store = 'chicago'"));
        assert!(!faithful("revenue in Paris", q, "select 1 from `d.big`"));
        let q = "select 1 from t where city = 'New Orleans' and kind = 'x'";
        assert!(!faithful("repeat customers in New Orleans", q, "select 1 from t where city = 'New Orleans' and kind = 'new'"));
        assert!(faithful("repeat customers in New Orleans", q, "select 1 from t where store = 'new-orleans'"));
    }

    #[test]
    fn a_word_that_is_a_value_by_chance_changes_nothing() {
        let c = vec![col("`d.c`", "kind", &["new", "returning"], true), col("`d.c`", "pay", &["card", "cash", "voucher"], true)];
        for q in ["select 1 from `d.c` where kind = 'returning'", "select 1 from `d.c` where pay = 'voucher'"] {
            assert_eq!(correct(q, &c), q);
        }
        // Each table has its own spelling.
        let c = vec![col("`d.raw`", "status", &["RETURNED"], true), col("`d.clean`", "status", &["returned"], true)];
        assert_eq!(correct("select 1 from `d.raw` where status = 'returned'", &c), "select 1 from `d.raw` where status = 'RETURNED'");
        assert_eq!(correct("select 1 from `d.clean` where status = 'returned'", &c), "select 1 from `d.clean` where status = 'returned'");
    }

    #[test]
    fn every_way_to_compare_is_seen() {
        let c = vec![col("`d.c`", "city", &["Leeds", "London"], true)];
        for w in ["lower(city) = 'london'", "upper(c.city) = 'LONDON'", "city like 'London%'", "city not like 'Lon%'", "starts_with(city, 'Lon')", "'London' = city", "'London' = c.city", "city in unnest(['London'])", "city not in ('London', 'Leeds')", "case city when 'London' then 'a' else 'b' end = 'a'"] {
            let (s, doubt) = assumes("all orders", &format!("select 1 from `d.c` c where {w}"), &c);
            assert!(doubt && s.contains("Not in your words: city 'L") || s.contains("city 'london'"), "{w}: {s}");
        }
        assert_eq!(tests("select 'x' as city, if(a, 'b', 'c'), format_date('%Y', d) from t").len(), 0);
    }

    #[test]
    fn only_this_month_must_be_asked_for() {
        let q = "select city, count(*) from t where date_trunc(d, month) = date_trunc(current_date(), month) group by 1";
        assert!(complaint("orders per city", q, &[]).unwrap().contains("nothing about time"));
        assert!(assumes("orders per city", q, &[]).0.contains("only recent rows"));
        assert!(complaint("orders per city this month", q, &[]).is_none());
        assert!(recent("revenue per city", "select 1 from t where d >= date_sub(current_date(), interval 30 day)").is_some());
        assert!(recent("revenue per city", "select 1 from t where d between '2020-01-01' and current_date()").is_none());
        // No condition: the date is only shown or subtracted.
        assert!(recent("tenure of each customer", "select date_diff(current_date(), signup, day) as n from t").is_none());
    }

    #[test]
    fn numbers_dates_and_flags_nobody_asked_for() {
        let f = |r: &str, w: &str| assumes(r, &format!("select 1 from t where {w}"), &[]).0;
        assert_eq!(f("sessions per day", "built_at >= '2023-01-01'"), "Not in your words: built_at >= '2023-01-01'. ");
        assert_eq!(f("sessions per day", "is_paid = true and total > 20"), "Not in your words: is_paid = true, total > 20. ");
        assert_eq!(f("sessions per day", "o.is_paid and rn = 1"), "Not in your words: is_paid. ");
        for (r, w) in [("orders above 50", "total > 50"), ("more than five events", "n > 5"), ("unpaid orders", "is_paid = false"), ("the top 3", "rn <= 3"), ("best month", "rn = 1")] {
            assert_eq!(f(r, w), "", "{r}");
        }
        assert!(!f("orders in 2025", "d >= '2025-01-01' and d < date '2025-12-31'").contains("did not"));
        assert_eq!(f("average total in New Orleans", "x"), "It does not use 'New Orleans'. ");
        assert_eq!(f("Orders in March for ROI", "x"), "");
    }

    #[test]
    fn conditions_nobody_asked_for_are_named() {
        let c = cols();
        let q = "select 1 from `d.o` where channel in ('social') and status = 'placed' and day = '2026-01-01'";
        let (s, doubt) = assumes("social orders", q, &c);
        assert!(doubt && s == "It relies on channel 'social' (of social, web), day '2026-01-01'. Not in your words: status 'placed'. ", "{s}");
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
