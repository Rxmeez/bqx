//! GoogleSQL tooling. Pure functions over text: no I/O and no UI types.
pub mod complete;
pub mod diag;
pub mod dict;
pub mod format;
pub mod lexer;
pub mod scope;
pub use lexer::{Kind, Token, lex};

/// Byte range of the statement around `pos`. Scripts (DECLARE, BEGIN, loops,
/// temp tables) only make sense as a whole, so they return the full buffer.
pub fn statement_at(sql: &str, toks: &[Token], pos: usize) -> (usize, usize) {
    if is_script(sql, toks) {
        return (0, sql.len());
    }
    let mut ranges = vec![];
    let mut start = 0;
    for t in toks.iter().filter(|t| t.kind == Kind::Punct && &sql[t.start..t.end] == ";") {
        ranges.push((start, t.end));
        start = t.end;
    }
    ranges.push((start, sql.len()));
    let code = |&(a, b): &(usize, usize)| toks.iter().any(|t| t.start >= a && t.end <= b && t.kind != Kind::Comment && &sql[t.start..t.end] != ";");
    ranges.retain(code);
    // Past the last `;` the cursor still means the statement it just finished.
    let hit = ranges.iter().find(|r| pos <= r.1).or(ranges.last()).copied().unwrap_or((0, sql.len()));
    let lead = sql[hit.0..hit.1].len() - sql[hit.0..hit.1].trim_start().len();
    (hit.0 + lead, hit.0 + sql[hit.0..hit.1].trim_end().len().max(lead))
}

/// Whether someone types keywords in lower case.
pub fn writes_lower(sql: &str) -> bool {
    lex(sql).iter().find(|t| t.kind == Kind::Keyword).is_some_and(|t| sql.as_bytes()[t.start].is_ascii_lowercase())
}

/// Lowers keywords and functions; names, strings and comments stay as they are.
pub fn lower_keywords(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    // The names of a user's own functions are case-sensitive.
    let plain = |t: &&Token| matches!(t.kind, Kind::Keyword | Kind::Type) || (t.kind == Kind::Function && dict::is_function(t.text(sql)));
    let toks = lex(sql);
    // `row` is a keyword only in `current row`.
    let row = |i: usize| i > 0 && toks[i].is(sql, "row") && toks[i - 1].is(sql, "current");
    for t in toks.iter().enumerate().filter(|(i, t)| plain(t) || row(*i)).map(|x| x.1) {
        out += &sql[at..t.start];
        out += &t.text(sql).to_lowercase();
        at = t.end;
    }
    out + &sql[at..]
}

#[cfg(test)]
#[test]
fn cases_and_selections() {
    assert_eq!(lower_keywords("SELECT ROW, 1 AND CURRENT ROW"), "select ROW, 1 and current row");
    assert_eq!(lower_keywords("SELECT COUNT(*) AS N, d.MyFn(X) FROM T WHERE A = 'SELECT'"), "select count(*) as N, d.MyFn(X) from T where A = 'SELECT'");
    for (s, yes) in [("select 1", true), ("(select 1) union all (select 2)", true), ("with a as (select 1) select * from a", true), ("city", false), ("select", false), ("from t", false), ("from t |> limit 5", true), ("(a, b)", false), ("if(a, b, c)", false)] {
        assert_eq!(runnable(s), yes, "{s}");
    }
}

/// Whether a selection is meant to run by itself. Selecting a word or part of
/// an expression is just selecting.
pub fn runnable(sql: &str) -> bool {
    let toks: Vec<Token> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.text(sql).eq_ignore_ascii_case(w));
    let first = (0..toks.len()).find(|&i| !is(i, "(")).unwrap_or(0);
    const START: [&str; 28] = ["select", "with", "insert", "update", "delete", "merge", "create", "drop", "alter", "truncate", "declare", "begin", "set", "call", "export", "load", "grant", "revoke", "execute", "assert", "if", "loop", "while", "for", "repeat", "analyze", "commit", "undrop"];
    toks.len() > 1 && (START[..if first > 0 { 2 } else { START.len() }].iter().any(|w| is(first, w)) && !(is(0, "if") && is(1, "(")) || is(0, "from") && sql.contains("|>"))
}

pub fn is_script(sql: &str, toks: &[Token]) -> bool {
    let mut prev_create = false;
    let mut start = true;
    let code: Vec<&Token> = toks.iter().filter(|t| t.kind != Kind::Comment).collect();
    for (i, t) in code.iter().enumerate() {
        let w = &sql[t.start..t.end];
        // `name: BEGIN`, a labelled block.
        let label = start && code.get(i + 1).is_some_and(|c| c.text(sql) == ":");
        if t.kind != Kind::Punct {
            let is = |k: &str| w.eq_ignore_ascii_case(k);
            if start && ["DECLARE", "BEGIN", "LOOP", "WHILE", "REPEAT", "FOR", "IF", "SET", "CASE"].iter().any(|k| is(k)) {
                return true;
            }
            if prev_create && (is("TEMP") || is("TEMPORARY")) {
                return true;
            }
            prev_create = is("CREATE") || (prev_create && (is("OR") || is("REPLACE")));
        }
        start = w == ";" || label || (start && w == ":");
    }
    false
}

/// Turns BigQuery's `… at [line:col]` into a byte offset within `sql`.
pub fn error_pos(msg: &str, sql: &str) -> Option<usize> {
    let i = msg.rfind("at [")?;
    let (l, c) = msg[i + 4..].split_once(']')?.0.split_once(':')?;
    let (l, c): (usize, usize) = (l.parse().ok()?, c.parse().ok()?);
    let mut off = 0;
    for (n, line) in sql.split_inclusive('\n').enumerate() {
        if n + 1 == l {
            return Some(off + line.char_indices().nth(c.checked_sub(1)?).map_or(line.trim_end().len(), |x| x.0));
        }
        off += line.len();
    }
    Some(sql.len())
}

/// Hash of a query with its literals left out: equal for variants of one query.
pub fn shape(sql: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for t in lex(sql).iter().filter(|t| t.kind != Kind::Comment) {
        if matches!(t.kind, Kind::Str | Kind::Number) { "?".hash(&mut h) } else { t.text(sql).to_ascii_lowercase().hash(&mut h) }
    }
    h.finish()
}

/// The literals in which `b` differs from `a`, each with the words before it.
/// Only for queries of the same shape.
pub fn variation(a: &str, b: &str) -> Option<String> {
    let of = |s: &str| lex(s).into_iter().filter(|t| t.kind != Kind::Comment).collect::<Vec<_>>();
    let (x, y) = (of(a), of(b));
    let mut out: Vec<String> = vec![];
    let mut done = 0;
    for i in 0..y.len().min(x.len()) {
        if matches!(y[i].kind, Kind::Str | Kind::Number) && x[i].text(a) != y[i].text(b) {
            let word = |t: &Token| !matches!(t.kind, Kind::Str | Kind::Number) && !matches!(t.text(b), "," | "(" | "[");
            let from = (i.saturating_sub(2).max(done)..i).rev().take_while(|&j| word(&y[j])).last().unwrap_or(i);
            out.push(b[y[from].start..y[i].end].split_whitespace().collect::<Vec<_>>().join(" "));
            done = i + 1;
        }
    }
    (!out.is_empty()).then(|| out.join("  "))
}

/// Drops leading comments and blank lines, for one-line previews.
pub fn skip_comments(sql: &str) -> &str {
    let mut s = sql.trim_start();
    loop {
        let rest = if s.starts_with("--") || s.starts_with('#') {
            s.split_once('\n').map(|x| x.1)
        } else if s.starts_with("/*") {
            s.split_once("*/").map(|x| x.1)
        } else {
            return s;
        };
        match rest.map(str::trim_start).filter(|r| !r.is_empty()) {
            Some(r) => s = r,
            None => return s,
        }
    }
}

/// SQL laid out for a preview `w` columns wide: formatted only when a line
/// would be cut off, otherwise exactly as written.
pub fn readable(sql: &str, w: usize) -> std::borrow::Cow<'_, str> {
    let s = sql.trim();
    if s.len() < 20_000 && s.lines().any(|l| crate::util::width(l) > w) { format::format(s).into() } else { s.into() }
}

pub fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Runs SQL that only exists at run time. A dry run counts it as zero bytes
/// and still calls its answer precise.
pub fn dynamic(s: &str) -> bool {
    let toks: Vec<Token> = lex(s).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.text(s).eq_ignore_ascii_case(w));
    (0..toks.len()).any(|i| {
        let starts = i == 0 || [";", "begin", "then", "else", "do", "loop", "repeat"].iter().any(|w| is(i - 1, w));
        (is(i, "execute") && is(i + 1, "immediate")) || (starts && is(i, "call"))
    })
}

/// Quotes a dotted path only when GoogleSQL requires it.
pub fn quote_path(p: &str) -> String {
    let plain = p.split('.').all(|s| {
        !s.is_empty() && s.bytes().all(is_ident) && !s.as_bytes()[0].is_ascii_digit() && !dict::is_reserved(s)
    });
    if plain { p.into() } else { format!("`{p}`") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(sql: &str, pos: usize) -> &str {
        let (a, b) = statement_at(sql, &lex(sql), pos);
        &sql[a..b]
    }

    #[test]
    fn finds_dynamic_sql() {
        for s in ["execute immediate 'x'", "select 1; EXECUTE IMMEDIATE q", "call d.p()", "begin call d.p(); end"] {
            assert!(dynamic(s), "{s}");
        }
        for s in ["select 1", "select call from t", "select 'execute immediate'", "-- call x\nselect 1"] {
            assert!(!dynamic(s), "{s}");
        }
    }

    #[test]
    fn picks_statement_under_cursor() {
        let s = "select 1;\n\nselect ';' as x;\n-- done\n";
        assert_eq!(at(s, 3), "select 1;");
        assert_eq!(at(s, 15), "select ';' as x;");
        assert_eq!(at(s, s.len()), "select ';' as x;");
    }

    #[test]
    fn scripts_run_whole() {
        let s = "declare x int64 default 1; select x;";
        assert_eq!(at(s, 30), s);
        assert!(is_script("create or replace temp table t as select 1; select * from t", &lex("create or replace temp table t as select 1; select * from t")));
        for s in ["lbl: begin select 1; end lbl", "case when true then select 1; end case", "select 1; x: loop break; end loop"] {
            assert!(is_script(s, &lex(s)), "{s}");
            assert_eq!(statement_at(s, &lex(s), 0), (0, s.len()));
        }
        assert!(!is_script("select case when a then 1 end; select 2", &lex("select case when a then 1 end; select 2")));
        assert!(!is_script("select if(true,1,2); select 2", &lex("select if(true,1,2); select 2")));
    }

    #[test]
    fn locates_errors() {
        assert_eq!(error_pos("Unrecognized name: foo at [2:3]", "select\n  foo"), Some(9));
        assert_eq!(error_pos("nope", "x"), None);
    }

    #[test]
    fn previews_skip_comments() {
        assert_eq!(skip_comments("-- a\n/* b */ # c\n select 1 -- d"), "select 1 -- d");
        assert_eq!(skip_comments("-- only"), "-- only");
    }

    #[test]
    fn quotes_when_needed() {
        assert_eq!(quote_path("a.b_c"), "a.b_c");
        assert_eq!(quote_path("my-proj.a.b"), "`my-proj.a.b`");
        assert_eq!(quote_path("a.order"), "`a.order`");
    }
}
