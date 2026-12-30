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
    let b = sql.as_bytes();
    let mut ranges = vec![];
    let mut start = 0;
    for t in toks {
        if t.kind == Kind::Punct && t.end - t.start == 1 && b[t.start] == b';' {
            ranges.push((start, t.end));
            start = t.end;
        }
    }
    if ranges.is_empty() {
        let trimmed_start = sql.len() - sql.trim_start().len();
        let trimmed_end = sql.trim_end().len().max(trimmed_start);
        return (trimmed_start, trimmed_end);
    }
    ranges.push((start, sql.len()));
    let code = |&(a, z): &(usize, usize)| {
        let lo = toks.partition_point(|t| t.start < a);
        toks[lo..].iter().take_while(|t| t.end <= z).any(|t| t.kind != Kind::Comment && !(t.kind == Kind::Punct && t.end - t.start == 1 && b[t.start] == b';'))
    };
    ranges.retain(code);
    // Past the last `;` the cursor still means the statement it just finished.
    let hit = ranges.iter().find(|r| pos <= r.1).or(ranges.last()).copied().unwrap_or((0, sql.len()));
    let lead = sql[hit.0..hit.1].len() - sql[hit.0..hit.1].trim_start().len();
    (hit.0 + lead, hit.0 + sql[hit.0..hit.1].trim_end().len().max(lead))
}

/// The name of the top-level CTE around `pos`, as the token that defines it.
pub fn cte_at(sql: &str, toks: &[Token], stmt: (usize, usize), pos: usize) -> Option<Token> {
    let (s0, s1) = stmt;
    let lo = toks.partition_point(|t| t.start < s0);
    let hi = toks.partition_point(|t| t.end <= s1);
    let slice = &toks[lo..hi];
    let next_code = |mut k: usize| -> Option<usize> {
        while k < slice.len() {
            if slice[k].kind != Kind::Comment {
                return Some(k);
            }
            k += 1;
        }
        None
    };
    let mut i = next_code(0)?;
    if !slice[i].is(sql, "WITH") {
        return None;
    }
    i = next_code(i + 1)?;
    if slice[i].is(sql, "RECURSIVE") {
        i = next_code(i + 1)?;
    }
    let b = sql.as_bytes();
    while i < slice.len() {
        let name_tok = slice[i];
        if !matches!(name_tok.kind, Kind::Ident | Kind::Quoted | Kind::Type) {
            break;
        }
        let as_i = next_code(i + 1)?;
        if !slice[as_i].is(sql, "AS") {
            break;
        }
        let open_i = next_code(as_i + 1)?;
        if !(slice[open_i].end - slice[open_i].start == 1 && b[slice[open_i].start] == b'(') {
            break;
        }
        let mut depth = 0i32;
        let mut close_i = None;
        for (k, tok) in slice.iter().enumerate().skip(open_i) {
            if tok.kind == Kind::Comment {
                continue;
            }
            if tok.end - tok.start == 1 {
                match b[tok.start] {
                    b'(' | b'[' => depth += 1,
                    b')' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            close_i = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let ci = close_i?;
        let close_end = slice[ci].end;
        if pos >= name_tok.start && pos <= close_end {
            return Some(name_tok);
        }
        // Early stop: CTEs are strictly ordered in the buffer, so once a CTE
        // starts past `pos`, no later CTE can contain `pos`.
        if name_tok.start > pos {
            return None;
        }
        let Some(sep_i) = next_code(ci + 1) else { break };
        if slice[sep_i].end - slice[sep_i].start == 1 && b[slice[sep_i].start] == b',' {
            let Some(ni) = next_code(sep_i + 1) else { break };
            i = ni;
        } else {
            break;
        }
    }
    None
}

/// If `pos` lies inside a top-level CTE (`WITH [RECURSIVE] name AS (...)`) of the
/// active statement, returns `(cte_name, preview_sql)` where `preview_sql` preserves
/// all preceding CTEs plus the target CTE and appends `SELECT * FROM <cte> LIMIT <limit>`.
/// Returns `None` if the cursor is outside any CTE definition (e.g. in the final SELECT).
pub fn cte_preview_sql(sql: &str, toks: &[Token], pos: usize, limit: usize) -> Option<(String, String)> {
    let (s0, s1) = statement_at(sql, toks, pos);
    let code: Vec<Token> = toks.iter().copied().filter(|t| t.kind != Kind::Comment && t.start >= s0 && t.end <= s1).collect();
    if code.is_empty() {
        return None;
    }
    let is = |i: usize, w: &str| code.get(i).is_some_and(|t| t.text(sql).eq_ignore_ascii_case(w));
    if !is(0, "WITH") {
        return None;
    }
    let with_start = code[0].start;
    let mut i = 1;
    if is(i, "RECURSIVE") {
        i += 1;
    }
    let mut hit: Option<(String, usize)> = None;
    while i < code.len() {
        let name_tok = code.get(i)?;
        if !matches!(name_tok.kind, Kind::Ident | Kind::Quoted | Kind::Type) {
            break;
        }
        let raw_name = name_tok.text(sql);
        let clean_name = raw_name.trim_matches('`').to_string();
        if !is(i + 1, "AS") || !is(i + 2, "(") {
            break;
        }
        // Find matching closing ')' for this CTE.
        let open_idx = i + 2;
        let mut depth = 0i32;
        let mut close_idx = None;
        for (k, tok) in code.iter().enumerate().skip(open_idx) {
            match tok.text(sql) {
                "(" | "[" => depth += 1,
                ")" | "]" => {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(k);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close_i = close_idx?;
        let close_end = code[close_i].end;
        if pos >= name_tok.start && pos <= close_end {
            hit = Some((clean_name, close_end));
            break;
        }
        if is(close_i + 1, ",") {
            i = close_i + 2;
        } else {
            break;
        }
    }
    let (name, prefix_end) = hit?;
    let prefix = sql[with_start..prefix_end].trim_end();
    let lower = writes_lower(prefix);
    let quoted = if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !dict::is_keyword(&name) {
        name.clone()
    } else {
        format!("`{name}`")
    };
    let tail = if lower {
        format!("select * from {quoted}\nlimit {limit}")
    } else {
        format!("SELECT * FROM {quoted}\nLIMIT {limit}")
    };
    Some((name, format!("{prefix}\n{tail}")))
}

#[cfg(test)]
#[test]
fn cte_preview_extracts_prefix_and_ignores_final_select() {
    let q = "WITH\n  raw AS (SELECT 1 AS id),\n  cleaned AS (SELECT id FROM raw WHERE id > 0),\n  joined AS (SELECT c.id FROM cleaned c JOIN (SELECT 1 AS id) x USING (id))\nSELECT * FROM joined";
    let toks = lex(q);
    // Inside `raw`
    let p_raw = q.find("SELECT 1").unwrap();
    let (n1, s1) = cte_preview_sql(q, &toks, p_raw, 1000).unwrap();
    assert_eq!(n1, "raw");
    assert!(s1.contains("raw AS (SELECT 1 AS id)\nSELECT * FROM raw\nLIMIT 1000"), "{s1}");
    assert!(!s1.contains("cleaned"));

    // Inside `cleaned` -> includes `raw` + `cleaned`, excludes `joined`
    let p_clean = q.find("WHERE id > 0").unwrap();
    let (n2, s2) = cte_preview_sql(q, &toks, p_clean, 500).unwrap();
    assert_eq!(n2, "cleaned");
    assert!(s2.contains("raw AS") && s2.contains("cleaned AS") && !s2.contains("joined"), "{s2}");
    assert!(s2.ends_with("SELECT * FROM cleaned\nLIMIT 500"), "{s2}");

    // Inside `joined` (contains nested subquery parens)
    let p_join = q.find("JOIN").unwrap();
    let (n3, s3) = cte_preview_sql(q, &toks, p_join, 1000).unwrap();
    assert_eq!(n3, "joined");
    assert!(s3.contains("SELECT * FROM joined\nLIMIT 1000"), "{s3}");

    // Cursor in final SELECT -> None
    let p_end = q.rfind("SELECT * FROM joined").unwrap() + 5;
    assert!(cte_preview_sql(q, &toks, p_end, 1000).is_none());

    // WITH RECURSIVE & lowercase style
    let rec = "with recursive tree as (select 1 as n) select * from tree";
    let (nr, sr) = cte_preview_sql(rec, &lex(rec), rec.find("select 1").unwrap(), 100).unwrap();
    assert_eq!(nr, "tree");
    assert!(sr.starts_with("with recursive tree as (select 1 as n)") && sr.ends_with("select * from tree\nlimit 100"), "{sr}");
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
    for (s, yes) in [
        ("select * from t", false),
        ("select * from t;", false),
        ("-- order by a\nselect 'order by' from t limit 5", false),
        ("select x, row_number() over (order by x) from (select * from t order by x)", false),
        ("select array_agg(x order by y)[offset(0)] from t", false),
        ("with a as (select 1 order by 1) select * from a", false),
        ("select * from t Order /* so */ By x", true),
        ("(select 1) union all (select 2) order by 1", true),
        ("(select * from t order by x)", true),
        ("with a as (select 1) (select * from a order by 1)", true),
        ("from t |> order by x |> limit 5", true),
        ("from t |> where a", false),
        ("select 1; select 2", true),
        ("begin select 1; end", true),
        ("call p()", true),
        ("", true),
    ] {
        assert_eq!(ordered(s), yes, "{s}");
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

/// Whether the rows of this query may come in an order that means something. It
/// is false only for a plain query without an `order by` of its own.
pub fn ordered(sql: &str) -> bool {
    let toks: Vec<Token> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.text(sql).eq_ignore_ascii_case(w));
    let mut depth = 0;
    !(is(0, "select") || is(0, "with") || is(0, "from"))
        || (0..toks.len()).any(|i| match toks[i].text(sql) {
            "(" => {
                depth += 1;
                // `with a as (..) (select .. order by x)`
                depth == 1 && i > 0 && is(i - 1, ")")
            }
            ")" => {
                depth -= 1;
                false
            }
            // More than one statement.
            ";" => i + 1 < toks.len(),
            _ => depth == 0 && is(i, "order") && is(i + 1, "by"),
        })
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

/// Where `word` first appears, whatever the case of ASCII letters.
pub fn find_ci(hay: &str, word: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), word.as_bytes());
    let Some(first) = n.first() else { return Some(0) };
    let last = h.len().checked_sub(n.len())?;
    // Nearly every place is ruled out by its first byte.
    (0..=last).find(|&i| h[i].eq_ignore_ascii_case(first) && h[i..i + n.len()].eq_ignore_ascii_case(n))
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

/// Whether a SQL query is a pure read-only `SELECT` or performs a non-SELECT /
/// mutating operation (`DELETE`, `TRUNCATE`, `ALTER`, `INSERT`, `UPDATE`,
/// `MERGE`, `DROP`, `CREATE`, `EXPORT`, `LOAD`, scripts, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteKind {
    ReadOnly,
    Mutating(Vec<String>),
}

impl WriteKind {
    pub fn is_mutating(&self) -> bool {
        matches!(self, Self::Mutating(_))
    }

    pub fn ops(&self) -> &[String] {
        match self {
            Self::ReadOnly => &[],
            Self::Mutating(v) => v,
        }
    }
}

/// Classifies whether `sql` (optionally combined with BigQuery's dry-run
/// `statement_type`) is a pure read-only `SELECT` or a non-SELECT / mutating
/// operation that requires explicit user approval under `read_only_guard`.
pub fn classify_write(sql: &str, dry_statement: &str) -> WriteKind {
    let toks: Vec<Token> = lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let mut ops: Vec<String> = Vec::new();
    let mut push_op = |op: &str| {
        let up = op.to_ascii_uppercase();
        if !ops.iter().any(|x| x == &up) {
            ops.push(up);
        }
    };

    let mut paren: i32 = 0;
    let mut case_depth: i32 = 0;
    let mut at_start = true;
    let mut in_proc = false;
    let mut i = 0usize;

    while i < toks.len() {
        let t = toks[i];
        let txt = t.text(sql);

        // Track balanced parentheses and CASE..END blocks so THEN/ELSE inside
        // SELECT CASE expressions are never confused with procedural IF..THEN.
        if t.kind == Kind::Punct {
            match txt {
                "(" | "[" => {
                    if at_start && txt == "(" {
                        // Parenthesized query, e.g. `(SELECT 1) UNION ALL (SELECT 2)`.
                        at_start = false;
                    }
                    paren += 1;
                    i += 1;
                    continue;
                }
                ")" | "]" => {
                    paren = (paren - 1).max(0);
                    i += 1;
                    continue;
                }
                ";" if paren == 0 => {
                    at_start = true;
                    case_depth = 0;
                    i += 1;
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }

        if paren > 0 {
            if txt.eq_ignore_ascii_case("CASE") {
                case_depth += 1;
            } else if txt.eq_ignore_ascii_case("END") {
                case_depth = (case_depth - 1).max(0);
            }
            i += 1;
            continue;
        }

        if txt.eq_ignore_ascii_case("CASE") {
            case_depth += 1;
            if at_start {
                push_op("CASE");
                at_start = false;
            }
            i += 1;
            continue;
        }
        if txt.eq_ignore_ascii_case("END") {
            if case_depth > 0 {
                case_depth -= 1;
            } else {
                at_start = false;
            }
            i += 1;
            continue;
        }

        if at_start {
            // Skip statement labels like `lbl: BEGIN ...`
            if i + 1 < toks.len() && toks[i + 1].text(sql) == ":" {
                i += 2;
                continue;
            }
            if txt.eq_ignore_ascii_case("SELECT") || txt.eq_ignore_ascii_case("FROM") {
                at_start = false;
                i += 1;
                continue;
            }
            if txt.eq_ignore_ascii_case("WITH") {
                // Skip CTE definitions `WITH [RECURSIVE] name AS [[NOT] MATERIALIZED] (...), ...`
                // and inspect the actual statement verb that follows the CTE list.
                let mut k = i + 1;
                if toks.get(k).is_some_and(|x| x.is(sql, "RECURSIVE")) {
                    k += 1;
                }
                loop {
                    if k + 2 >= toks.len() || !toks[k + 1].is(sql, "AS") {
                        break;
                    }
                    let mut open_idx = k + 2;
                    if toks.get(open_idx).is_some_and(|x| x.is(sql, "NOT")) {
                        open_idx += 1;
                    }
                    if toks.get(open_idx).is_some_and(|x| x.is(sql, "MATERIALIZED")) {
                        open_idx += 1;
                    }
                    if toks.get(open_idx).is_none_or(|x| x.text(sql) != "(") {
                        break;
                    }
                    let mut d = 0i32;
                    k = open_idx;
                    while k < toks.len() {
                        match toks[k].text(sql) {
                            "(" | "[" => d += 1,
                            ")" | "]" => {
                                d -= 1;
                                if d == 0 {
                                    k += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                    if toks.get(k).is_some_and(|x| x.text(sql) == ",") {
                        k += 1;
                    } else {
                        break;
                    }
                }
                i = k;
                // Keep `at_start = true` so the main verb after the CTE list is checked!
                continue;
            }
            if txt.eq_ignore_ascii_case("BEGIN") {
                // Procedural block start: keep scanning inside the block for inner ops.
                push_op("BEGIN");
                in_proc = true;
                at_start = true;
                i += 1;
                continue;
            }
            if txt.eq_ignore_ascii_case("IF")
                || txt.eq_ignore_ascii_case("WHILE")
                || txt.eq_ignore_ascii_case("LOOP")
                || txt.eq_ignore_ascii_case("REPEAT")
                || txt.eq_ignore_ascii_case("FOR")
                || txt.eq_ignore_ascii_case("MERGE")
            {
                in_proc = true;
            }
            if txt.eq_ignore_ascii_case("EXECUTE") && toks.get(i + 1).is_some_and(|x| x.is(sql, "IMMEDIATE")) {
                push_op("EXECUTE IMMEDIATE");
                at_start = false;
                i += 2;
                continue;
            }
            if !matches!(
                txt.to_ascii_uppercase().as_str(),
                "ELSE" | "ELSEIF" | "WHEN" | "EXCEPTION" | "ENDIF" | "END" | "UNTIL"
            ) {
                push_op(txt);
            }
            at_start = false;
            i += 1;
            continue;
        }

        // Inside a procedural block (outside `CASE ... END`), keywords like
        // `THEN`, `ELSE`, `DO`, `LOOP`, `REPEAT` introduce a nested statement.
        // Never trigger inside plain `SELECT` queries where `repeat`, `loop`, or `do`
        // can appear as unreserved column names or aliases.
        if in_proc
            && case_depth == 0
            && (txt.eq_ignore_ascii_case("THEN")
                || txt.eq_ignore_ascii_case("ELSE")
                || txt.eq_ignore_ascii_case("DO")
                || txt.eq_ignore_ascii_case("LOOP")
                || txt.eq_ignore_ascii_case("REPEAT"))
        {
            at_start = true;
        }
        i += 1;
    }

    // If concrete mutating ops were found inside a `BEGIN ... END` block, drop
    // generic `BEGIN` so the badge highlights the real mutation (`DELETE`, etc.).
    drop(push_op);
    if ops.len() > 1 {
        ops.retain(|o| o != "BEGIN");
    }

    if !dry_statement.is_empty() && !dry_statement.eq_ignore_ascii_case("SELECT") && ops.is_empty() {
        ops.push(dry_statement.replace('_', " ").to_ascii_uppercase());
    }

    if ops.is_empty() { WriteKind::ReadOnly } else { WriteKind::Mutating(ops) }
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

    #[test]
    fn classifies_read_only_vs_mutating_statements() {
        // Pure SELECT / WITH / pipe queries (including tricky column names & CASE..THEN..ELSE)
        for q in [
            "SELECT 1",
            "  -- comment\n  SELECT id, delete_flag, update_time, REPLACE(name, 'a', 'b'), CASE WHEN x > 1 THEN created_at ELSE dropped_at END FROM `p.d.orders`",
            "SELECT repeat AS is_repeat, o.loop, o.do FROM `p.d.orders` o",
            "WITH a AS NOT MATERIALIZED (SELECT * FROM t), b AS MATERIALIZED (SELECT id FROM a) SELECT * FROM b",
            "WITH a AS (SELECT * FROM t), b AS (SELECT id FROM a) SELECT * FROM b",
            "(SELECT 1) UNION ALL (SELECT 2)",
            "FROM `p.d.orders` |> WHERE status = 'ok' |> SELECT COUNT(*)",
        ] {
            assert_eq!(classify_write(q, "SELECT"), WriteKind::ReadOnly, "expected ReadOnly for: {q}");
            assert_eq!(classify_write(q, ""), WriteKind::ReadOnly, "expected ReadOnly (no dry) for: {q}");
        }

        // Non-SELECT / destructive / write statements
        assert_eq!(classify_write("DELETE FROM `p.d.orders` WHERE id = 1", "DELETE"), WriteKind::Mutating(vec!["DELETE".into()]));
        assert_eq!(classify_write("TRUNCATE TABLE `p.d.orders`", "TRUNCATE_TABLE"), WriteKind::Mutating(vec!["TRUNCATE".into()]));
        assert_eq!(classify_write("ALTER TABLE `p.d.orders` ADD COLUMN note STRING", "ALTER_TABLE"), WriteKind::Mutating(vec!["ALTER".into()]));
        assert_eq!(classify_write("INSERT INTO `p.d.orders` SELECT * FROM staging", "INSERT"), WriteKind::Mutating(vec!["INSERT".into()]));
        assert_eq!(classify_write("UPDATE `p.d.orders` SET status = 'done' WHERE id = 1", "UPDATE"), WriteKind::Mutating(vec!["UPDATE".into()]));
        assert_eq!(classify_write("DROP TABLE `p.d.orders`", "DROP_TABLE"), WriteKind::Mutating(vec!["DROP".into()]));
        assert_eq!(classify_write("CREATE TABLE `p.d.copy` AS SELECT 1", "CREATE_TABLE_AS_SELECT"), WriteKind::Mutating(vec!["CREATE".into()]));
        assert_eq!(classify_write("MERGE `p.d.t` T USING s S ON T.id = S.id WHEN MATCHED THEN DELETE", "MERGE"), WriteKind::Mutating(vec!["MERGE".into(), "DELETE".into()]));
        assert_eq!(classify_write("EXPORT DATA OPTIONS(uri='gs://b/*.parquet', format='PARQUET') AS SELECT 1", "EXPORT_DATA"), WriteKind::Mutating(vec!["EXPORT".into()]));
        assert_eq!(classify_write("SELECT 1; DELETE FROM `p.d.orders` WHERE true;", "SCRIPT"), WriteKind::Mutating(vec!["DELETE".into()]));
        assert_eq!(classify_write("BEGIN TRUNCATE TABLE `p.d.orders`; END;", "SCRIPT"), WriteKind::Mutating(vec!["TRUNCATE".into()]));
        assert_eq!(classify_write("EXECUTE IMMEDIATE 'DROP TABLE p.d.t'", "SCRIPT"), WriteKind::Mutating(vec!["EXECUTE IMMEDIATE".into()]));
        assert_eq!(classify_write("DECLARE x INT64 DEFAULT 1; SELECT x;", "SCRIPT"), WriteKind::Mutating(vec!["DECLARE".into()]));
        // Even if tokens look like SELECT, a non-SELECT dry-run statement type triggers guardrail.
        assert_eq!(classify_write("SELECT 1", "CREATE_TABLE"), WriteKind::Mutating(vec!["CREATE TABLE".into()]));
    }
}
