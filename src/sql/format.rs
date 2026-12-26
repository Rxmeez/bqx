//! Token-preserving formatter: it only changes whitespace and keyword case, so
//! it can never alter what a query means.
use super::lexer::{Kind, Token, lex};

const CLAUSE: &[&str] = &["SELECT", "FROM", "WHERE", "GROUP", "HAVING", "QUALIFY", "ORDER", "LIMIT", "WINDOW", "UNION", "INTERSECT", "EXCEPT", "WITH", "SET", "VALUES", "WHEN"];
const JOIN: &[&str] = &["LEFT", "RIGHT", "INNER", "FULL", "CROSS", "JOIN", "OUTER"];

struct Level {
    /// Brackets holding a subquery break onto new lines; calls stay inline.
    query: bool,
    indent: usize,
    clause: String,
    case: usize,
}

pub fn format(s: &str) -> String {
    let toks = lex(s);
    let kw: Vec<&Token> = toks.iter().filter(|t| t.kind == Kind::Keyword).collect();
    let lower = kw.iter().filter(|t| s.as_bytes()[t.start].is_ascii_lowercase()).count() * 2 > kw.len();
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.is(s, w));
    let one = |i: usize, set: &[&str]| toks.get(i).is_some_and(|t| t.kind == Kind::Keyword && set.iter().any(|w| t.is(s, w)));
    let mut out = String::with_capacity(s.len() + s.len() / 4);
    let top = || Level { query: true, indent: 0, clause: String::new(), case: 0 };
    let mut st = vec![top()];
    let mut between = false;
    let mut brk: Option<usize> = None;

    for (i, t) in toks.iter().enumerate() {
        let text = t.text(s);
        let prev = i.checked_sub(1).map(|p| &toks[p]);
        let gap = prev.map_or("", |p| &s[p.end..t.start]);
        let lv = st.last().unwrap();
        let (query, ind) = (lv.query, lv.indent);
        let mut nl = brk.take();
        let mut blank = false;

        if t.kind == Kind::Comment {
            nl = match gap.contains('\n') {
                true => Some(nl.unwrap_or(ind)),
                false => None,
            };
            blank = gap.matches('\n').count() > 1;
        } else if t.kind == Kind::Keyword && query {
            let star_except = is(i, "EXCEPT") && is(i + 1, "(");
            let or_replace = is(i, "SET") && !st.last().unwrap().clause.eq("UPDATE") && i > 0 && !is(i - 1, ";");
            if one(i, CLAUSE) && !star_except && lv.case == 0 && !(or_replace && prev.is_none()) {
                let glued = i > 0 && (is(i - 1, "WITH") && one(i, &["ORDER"]));
                if !glued && i > 0 {
                    nl = Some(ind);
                }
                between = false;
                st.last_mut().unwrap().clause = text.to_ascii_uppercase();
            } else if one(i, JOIN) && !(i > 0 && one(i - 1, JOIN)) {
                nl = Some(ind);
                st.last_mut().unwrap().clause = "JOIN".into();
            } else if is(i, "BETWEEN") {
                between = true;
            } else if is(i, "AND") && between {
                between = false;
            } else if one(i, &["AND", "OR"]) && lv.case == 0 && matches!(lv.clause.as_str(), "WHERE" | "HAVING" | "QUALIFY" | "JOIN") {
                nl = Some(ind + 2);
            }
            let l = st.last_mut().unwrap();
            if is(i, "CASE") {
                l.case += 1;
            } else if is(i, "END") {
                l.case = l.case.saturating_sub(1);
            }
        } else if text == "|>" && query {
            nl = Some(ind);
        }
        let closing = t.kind == Kind::Punct && matches!(text, ")" | "]") && st.len() > 1;
        if closing {
            let l = st.pop().unwrap();
            if l.query {
                nl = Some(st.last().unwrap().indent);
            }
        }

        if let Some(n) = nl.filter(|_| !out.is_empty()) {
            while out.ends_with([' ', '\n']) {
                out.pop();
            }
            out.push_str(if blank { "\n\n" } else { "\n" });
            out.extend(std::iter::repeat_n(' ', n));
        } else if let Some(p) = prev
            && !out.ends_with('\n')
            && spaced(s, p, t, gap, toks.get(i + 1), i.checked_sub(2).map(|x| &toks[x]))
        {
            out.push(' ');
        }
        match t.kind {
            Kind::Keyword if lower => out.push_str(&text.to_ascii_lowercase()),
            Kind::Keyword => out.push_str(&text.to_ascii_uppercase()),
            _ => out.push_str(text.trim_end()),
        }

        let l = st.last().unwrap();
        match text {
            "(" if t.kind == Kind::Punct => {
                let q = one(i + 1, &["SELECT", "WITH"]);
                let indent = if q { l.indent + 2 } else { l.indent };
                st.push(Level { query: q, indent, clause: String::new(), case: 0 });
                if q {
                    brk = Some(indent);
                }
            }
            "[" if t.kind == Kind::Punct => {
                let indent = l.indent;
                st.push(Level { query: false, indent, clause: String::new(), case: 0 });
            }
            "," if l.query && l.case == 0 => match l.clause.as_str() {
                "SELECT" | "SET" => brk = Some(l.indent + 2),
                "WITH" | "FROM" => brk = Some(l.indent),
                _ => {}
            },
            ";" => {
                st = vec![top()];
                out.push('\n');
                if toks.get(i + 1).is_some_and(|n| n.kind != Kind::Comment || s[t.end..n.start].contains('\n')) {
                    brk = Some(0);
                }
            }
            _ => {}
        }
        // Long or multi-item select lists start on their own line.
        if is(i, "SELECT") && st.last().unwrap().query && many_items(s, &toks, i) && !one(i + 1, &["DISTINCT", "ALL", "AS"]) {
            brk = Some(st.last().unwrap().indent + 2);
        }
        if t.kind == Kind::Comment && !text.starts_with("/*") {
            brk = Some(if st.last().unwrap().clause == "SELECT" { st.last().unwrap().indent + 2 } else { st.last().unwrap().indent });
        }
    }
    let mut out: String = out.lines().map(str::trim_end).collect::<Vec<_>>().join("\n");
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

fn many_items(s: &str, toks: &[Token], sel: usize) -> bool {
    let mut d = 0;
    for t in &toks[sel + 1..] {
        match t.text(s) {
            "(" | "[" => d += 1,
            ")" | "]" if d == 0 => return false,
            ")" | "]" => d -= 1,
            "," if d == 0 => return true,
            ";" => return false,
            w if d == 0 && w.eq_ignore_ascii_case("FROM") => return false,
            _ => {}
        }
    }
    false
}

fn spaced(s: &str, p: &Token, t: &Token, gap: &str, next: Option<&Token>, before: Option<&Token>) -> bool {
    let (a, b) = (p.text(s), t.text(s));
    let touching = gap.is_empty();
    if p.kind == Kind::Template || t.kind == Kind::Template {
        return !touching;
    }
    if t.kind == Kind::Comment || p.kind == Kind::Comment {
        return true;
    }
    if t.kind == Kind::Punct {
        return match b {
            "," | ";" | ")" | "]" | "." => false,
            "(" => !(p.kind == Kind::Function || (touching && a == ">") || (touching && matches!(p.kind, Kind::Ident | Kind::Quoted | Kind::Type)) || matches!(a, "(" | "["))
                && !(touching && p.kind == Kind::Keyword),
            "[" => !(matches!(p.kind, Kind::Ident | Kind::Quoted | Kind::Type) || (touching && a == ">") || matches!(a, "(" | "[" | ")" | "]")),
            _ => !touching,
        };
    }
    if p.kind == Kind::Punct && matches!(a, "(" | "[" | ".") {
        return false;
    }
    // Type parameters: `array<int64>`, but `a < b`.
    if touching && (a == "<" && before.is_some_and(|x| x.kind == Kind::Type) || matches!(b, "<" | ">") && p.kind == Kind::Type || a == ">" && b == ">") {
        return false;
    }
    // `my-project`, `count(*)`, `t.*` and signs keep their original spacing.
    if touching && (matches!(a, "-" | "*" | "+" | "~") || matches!(b, "-" | "*")) {
        let sign = matches!(a, "-" | "+") && before.is_none_or(|x| matches!(x.kind, Kind::Op | Kind::Keyword) || matches!(x.text(s), "(" | "," | "["));
        let tight = next.is_some_and(|n| n.start == t.end) || p.kind == Kind::Op;
        return !(sign || tight);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn squash(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase()
    }

    const Q: &[&str] = &[
        "select a, b.c, count(*) as n from `x-y.d.t` t left join d.u on t.id=u.id and u.x between 1 and 2 where a=1 and b in (select z from q) group by 1,2 order by n desc limit 10",
        "WITH a AS (SELECT 1 AS x), b AS (SELECT * EXCEPT(x) FROM a) SELECT * FROM b; select -1, a[0], x-1, my-proj.a from my-proj.d.t",
        "select case when a then 1 else 2 end, -- trailing\n  sum(x) over (partition by y order by z) from t -- end\n",
        "select a<b, x>y, a<=3, struct<a int64, b array<string>>(1, ['x','y']) from t",
        "from d.t |> where x > 1 |> aggregate count(*) as n group by y",
        "select {{ ref('a') }}.x, array<int64>[1,2], cast(x as int64) from {{ ref('a') }}",
        "/* head */ select 1 # c\n;\n\n-- next\nselect 2",
        "merge into d.t t using d.s s on t.id=s.id when matched then update set a=1, b=2 when not matched then insert(a) values(1)",
    ];

    #[test]
    fn preserves_tokens_and_is_idempotent() {
        for q in Q {
            let f = format(q);
            assert_eq!(squash(q), squash(&f), "\n{f}");
            let kinds = |s: &str| lex(s).iter().map(|t| t.kind).collect::<Vec<_>>();
            assert_eq!(kinds(q), kinds(&f), "\n{f}");
            assert_eq!(format(&f), f, "not idempotent:\n{f}");
        }
    }

    #[test]
    fn lays_out_clauses() {
        let f = format("select a,b from t where x=1 and y=2");
        assert_eq!(f, "select\n  a,\n  b\nfrom t\nwhere x = 1\n  and y = 2\n");
        assert_eq!(format("SELECT x FROM (SELECT 1 AS x)"), "SELECT x\nFROM (\n  SELECT 1 AS x\n)\n");
    }
}
