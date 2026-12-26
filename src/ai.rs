//! Local models through Ollama. Nothing here ever leaves the machine unless
//! the user points `ai.url` somewhere else.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct Ai {
    http: reqwest::Client,
    url: String,
}

impl Ai {
    pub fn new(url: &str) -> Self {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_millis(600)).build().unwrap_or_default();
        Self { http, url: url.trim_end_matches('/').into() }
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        let v: Value = self.http.get(format!("{}/api/tags", self.url)).timeout(Duration::from_secs(2)).send().await?.json().await?;
        Ok(v["models"].as_array().map_or(vec![], |a| a.iter().filter_map(|m| m["name"].as_str().map(Into::into)).collect()))
    }

    /// Loads a model so the first real completion is not a cold start.
    pub async fn warm(&self, model: &str) {
        let _ = self.http.post(format!("{}/api/generate", self.url)).json(&json!({"model": model, "keep_alive": "20m"})).send().await;
    }

    /// Fill-in-the-middle: returns text to insert between prefix and suffix.
    pub async fn complete(&self, model: &str, prefix: &str, suffix: &str) -> Result<String> {
        // Ollama silently switches to the chat template when the suffix is
        // empty, so models with known FIM tokens are always prompted raw.
        let raw = ["qwen", "codegemma"].iter().any(|m| model.contains(m));
        let prompt = if raw { format!("<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>") } else { prefix.to_string() };
        let tail = if raw { "" } else if suffix.is_empty() { "\n" } else { suffix };
        let body = json!({
            "model": model, "prompt": prompt, "suffix": tail, "raw": raw, "stream": false, "keep_alive": "20m",
            "options": {"num_predict": 40, "temperature": 0, "num_ctx": 4096, "stop": ["\n\n", ";", "--", "```", "<|"]},
        });
        let v: Value = self.http.post(format!("{}/api/generate", self.url)).timeout(Duration::from_secs(15)).json(&body).send().await?.json().await?;
        if let Some(e) = v["error"].as_str() {
            bail!("{e}");
        }
        Ok(clean(v["response"].as_str().unwrap_or(""), prefix, suffix))
    }

    /// Streams a chat answer, calling `on` with each piece of text.
    pub async fn chat(&self, model: &str, system: &str, user: &str, temperature: f32, mut on: impl FnMut(&str)) -> Result<String> {
        let body = json!({
            "model": model, "keep_alive": "20m", "stream": true,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "options": {"temperature": temperature, "num_ctx": 8192},
        });
        let mut r = self.http.post(format!("{}/api/chat", self.url)).timeout(Duration::from_secs(180)).json(&body).send().await?;
        let (mut out, mut buf) = (String::new(), Vec::new());
        while let Some(b) = r.chunk().await? {
            buf.extend_from_slice(&b);
            while let Some(i) = buf.iter().position(|&c| c == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let v: Value = serde_json::from_slice(&line).unwrap_or_default();
                if let Some(e) = v["error"].as_str() {
                    bail!("{e}");
                }
                if let Some(t) = v["message"]["content"].as_str() {
                    out.push_str(t);
                    on(t);
                }
            }
        }
        Ok(out)
    }
}

/// Small models like to echo what is already there; drop those echoes.
fn clean(s: &str, prefix: &str, suffix: &str) -> String {
    let mut s = s.trim_end().to_string();
    let line = prefix.rsplit('\n').next().unwrap_or("");
    if !line.trim().is_empty() && s.trim_start().starts_with(line.trim()) {
        s = s.trim_start()[line.trim().len()..].to_string();
    }
    if prefix.ends_with([' ', '\n']) {
        s = s.trim_start_matches(' ').to_string();
    }
    let next = suffix.trim_start().lines().next().unwrap_or("").trim();
    if !next.is_empty()
        && let Some(i) = s.find(next)
    {
        s.truncate(i);
    }
    let s = s.trim_end();
    if is_prose(s) { String::new() } else { s.to_string() }
}

/// A safety net for models that start chatting: real SQL never has four plain
/// names in a row, addresses the reader, or contains markdown.
fn is_prose(s: &str) -> bool {
    use crate::sql::Kind;
    let mut run = 0;
    s.contains("**")
        || crate::sql::lex(s).iter().any(|t| {
            run = if t.kind == Kind::Ident { run + 1 } else { 0 };
            run >= 4 || (t.kind == Kind::Ident && ["you", "your", "the", "looks", "trying"].iter().any(|w| t.is(s, w)))
        })
}

/// Pulls the query out of a chat answer.
pub fn extract_sql(s: &str) -> String {
    let body = match s.split_once("```") {
        Some((_, r)) => {
            let r = r.split_once("```").map_or(r, |x| x.0);
            r.split_once('\n').filter(|(l, _)| l.trim().chars().all(char::is_alphanumeric)).map_or(r, |x| x.1)
        }
        None => s,
    };
    body.trim().to_string()
}

pub const SYSTEM: &str = "You write GoogleSQL for BigQuery. Use only the tables and columns given. \
Quote table names with backticks exactly as given. Filter on the partition column when there is one. \
Reply with one SQL query in a ```sql block and nothing else.
Work in steps: one CTE per step in a `with` clause, each selecting from the one before by the names it gave.
Rules that are easy to get wrong in BigQuery:
- A window function cannot be nested in another one or in an aggregate. Compute it in a CTE, then aggregate in the next.
- Every selected column is aggregated or in the group by.
- Median and percentiles: approx_quantiles(x, 100)[offset(50)] with group by. percentile_cont needs over ().
- Filter on a window function with qualify, or in the next CTE.
- Date differences: date_diff(later, earlier, day). Convert a timestamp with date(x) first. Months: date_trunc(d, month).
- Rolling days: one row per day first, then rows between 6 preceding and current row.
- \"Last N days of data\" counts back from the max date in the table, not from today.
- Ratios: safe_divide(a, b). Every CTE is listed in from before its columns are used.
- First, second or next of something: number all rows with row_number() in one CTE, then compare number 2 with number 1. Never remove rows before numbering.
- A CTE never has the name of one of its columns: call it daily, not revenue.";

/// What usually helps against an error, in words a small model follows.
const HINTS: &[(&str, &str)] = &[
    ("DATEDIFF", "BigQuery has date_diff(later, earlier, day), with an underscore and the unit last."),
    ("neither grouped nor aggregated", "Add the column to the group by of that select, or compute it in a CTE before."),
    ("not allowed in GROUP BY", "Aggregate in one CTE and group by its result in the next."),
    ("STRUCT<", "That name is a CTE as well as a column. Rename the CTE."),
    ("not found inside", "That CTE or table does not have this column. Select it there first, or take it from the table that has it."),
    ("Unrecognized name", "Only columns of the tables in from exist there. Add the column to the CTE it should come from, or join its table."),
    ("nalytic function", "Compute the window function in its own CTE and use its result in the next one."),
    ("No matching signature", "Convert the argument first, for example date(x) for a timestamp."),
    ("Unexpected keyword", "If that word is a name you chose, it is reserved: pick another name. Otherwise that part is incomplete."),
    ("OVER keyword", "approx_quantiles takes no over (). For the percentile of each row use percent_rank() over (order by x)."),
    ("Syntax error", "GoogleSQL does not have this syntax. Write that part in another way."),
];

/// The values of text columns that hold few of them.
pub type Samples = Vec<(String, Vec<String>)>;

/// Picks columns such as a status or a channel. Names, emails and other free
/// text have too many different values and stay out.
pub fn samples(f: &crate::grid::frame::Frame) -> Samples {
    use crate::bq::types::Ty;
    let mut out = vec![];
    for (c, field) in f.fields.iter().enumerate().filter(|(_, x)| x.ty == Ty::String && !x.repeated) {
        let mut v: Vec<String> = vec![];
        let mut rows = 0;
        for r in (0..f.len).filter(|&r| !f.cols[c].is_null(r)) {
            let s = f.text(c, r);
            rows += 1;
            if !v.iter().any(|x| **x == *s) {
                v.push(s.to_string());
            }
            if v.len() > 12 {
                break;
            }
        }
        if (1..=12).contains(&v.len()) && rows >= v.len() * 3 && v.iter().all(|s| s.len() <= 30 && !s.contains(['\'', '\n'])) {
            v.sort();
            out.push((field.name.clone(), v));
        }
    }
    out
}

fn quoted(v: &[String]) -> String {
    v.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")
}

pub fn sample_notes(all: &[(String, Samples)]) -> String {
    let lines: Vec<_> = all.iter().flat_map(|(t, s)| s.iter().map(move |(c, v)| format!("  {c} in {t}: {}\n", quoted(v)))).collect();
    if lines.is_empty() { String::new() } else { format!("Values in a sample of rows, spelled exactly like this:\n{}", lines.concat()) }
}

/// Each `column = 'text'`, `!=` and `in (…)` of a query.
fn compared(sql: &str) -> Vec<(String, String)> {
    use crate::sql::Kind;
    let toks: Vec<_> = crate::sql::lex(sql).into_iter().filter(|t| t.kind != Kind::Comment).collect();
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
        if k > 0 && matches!(toks[k - 1].kind, Kind::Ident | Kind::Quoted) {
            out.push((text(k - 1).trim_matches('`').to_lowercase(), text(i).trim_matches(['\'', '"']).to_string()));
        }
    }
    out
}

/// Explains which compared values the sample does not have.
pub fn unseen(sql: &str, all: &[(String, Samples)]) -> Option<String> {
    let mut out = String::new();
    for (col, val) in compared(sql) {
        let known: Vec<_> = all.iter().filter(|(t, _)| sql.contains(t.as_str())).flat_map(|(_, s)| s).filter(|(c, _)| c.eq_ignore_ascii_case(&col)).collect();
        if known.is_empty() || known.iter().any(|(_, v)| v.contains(&val)) {
            continue;
        }
        out += &format!("No row in the sample has {col} = '{val}'. It holds {}. ", quoted(&known[0].1));
        // The value may belong to another column.
        for (t, s) in all {
            for (c, v) in s.iter().filter(|(c, _)| !c.eq_ignore_ascii_case(&col)) {
                if let Some(x) = v.iter().find(|x| x.eq_ignore_ascii_case(&val)) {
                    out += &format!("'{x}' is a value of {c} in {t}. ");
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What a draft takes for granted, for the user to check.
pub fn assumes(sql: &str, all: &[(String, Samples)]) -> String {
    let mut v: Vec<String> = vec![];
    for (col, val) in compared(sql) {
        let known = all.iter().flat_map(|(_, s)| s).filter(|(c, _)| c.eq_ignore_ascii_case(&col)).any(|(_, v)| v.contains(&val));
        let s = format!("{col} '{val}'{}", if known { "" } else { " (not seen in the first rows)" });
        if !v.contains(&s) {
            v.push(s);
        }
    }
    v.truncate(3);
    if v.is_empty() { String::new() } else { format!("It relies on {}. ", v.join(", ")) }
}

/// Renames CTEs, because small models give one the name of its own column and
/// BigQuery then takes the name for the whole row.
pub fn rename_ctes(sql: &str) -> String {
    let toks: Vec<_> = crate::sql::lex(sql).into_iter().filter(|t| !matches!(t.kind, crate::sql::Kind::Comment)).collect();
    let is = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.is(sql, w));
    let ctes: Vec<&str> = (1..toks.len()).filter(|&i| (is(i - 1, "with") || is(i - 1, ",") || is(i - 1, "recursive")) && is(i + 1, "as") && is(i + 2, "(")).map(|i| toks[i].text(sql)).collect();
    let mut out = sql.to_string();
    for i in (1..toks.len()).rev() {
        let t = &toks[i];
        let table = is(i - 1, "from") || is(i - 1, "join") || is(i + 1, ".") || (is(i + 1, "as") && is(i + 2, "("));
        if table && ctes.iter().any(|c| t.is(sql, c)) {
            out.insert_str(t.end, "_rows");
        }
    }
    out
}

/// Names the real columns that look like the one a query made up, and what the
/// tables it reads have instead.
/// `request` lists the tables as `-- name (column TYPE, …)`.
fn like(request: &str, sql: &str, error: &str) -> String {
    let Some(name) = error.split_once("Unrecognized name: ").map(|x| x.1).or_else(|| error.split_once("Name ").filter(|x| x.1.contains("not found inside")).map(|x| x.1)) else { return String::new() };
    let name = name.split([' ', ';']).next().unwrap_or("").rsplit('.').next().unwrap_or("").to_lowercase();
    let mut out = vec![];
    let tables: Vec<_> = request.lines().filter_map(|l| l.strip_prefix("-- ")?.split_once(" (")).collect();
    for (table, cols) in &tables {
        for c in cols.split(", ").filter_map(|c| c.split(' ').next()) {
            let low = c.to_lowercase();
            if low.len() > 2 && name.len() > 2 && (low.contains(&name) || name.contains(&low)) {
                out.push(format!("{c} in {table}"));
            }
        }
    }
    out.truncate(6);
    let mut s = if out.is_empty() { String::new() } else { format!("\nColumns that exist: {}.", out.join(", ")) };
    for (table, cols) in tables {
        let cols: Vec<_> = cols.rsplit_once(')').map_or(cols, |x| x.0).split(", ").filter_map(|c| c.split(' ').next()).collect();
        if sql.contains(table) && !cols.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
            s += &format!("\n{table} has no {name}. It has only: {}.", cols.join(", "));
        }
    }
    s
}

/// Asks for a correction: the error, the line it is in and a hint.
pub fn repair(request: &str, sql: &str, error: &str) -> String {
    let line = error.rsplit_once(" at [").and_then(|x| x.1.split(':').next()?.parse::<usize>().ok()).and_then(|n| sql.lines().nth(n.checked_sub(1)?));
    let at = line.map_or(String::new(), |l| format!("\nThe error is in this line: {}", l.trim()));
    let hint = HINTS.iter().find(|h| error.contains(h.0)).map_or(String::new(), |h| format!("\n{}", h.1));
    format!("{request}\n\nYou answered:\n```sql\n{sql}\n```\nBigQuery rejected it: {error}{at}{hint}{}\nReply with the whole corrected query.", like(request, sql, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_echoes() {
        assert_eq!(clean("select a from t", "select a", ""), " from t");
        assert_eq!(clean(" It looks like you want to select all columns", "select * from c", ""), "");
        assert_eq!(clean(" x\nfrom t", "select ", "\nfrom t"), "x");
    }

    #[test]
    fn extracts_fenced_sql() {
        assert_eq!(extract_sql("Sure:\n```sql\nselect 1\n```\nDone"), "select 1");
        assert_eq!(extract_sql("select 2"), "select 2");
        assert_eq!(extract_sql("```\nselect 3"), "select 3");
    }

    #[test]
    fn ctes_get_their_own_names() {
        let s = rename_ctes("with rev as (select d, sum(x) as rev from t group by d), b as (select avg(rev) as m from rev) select rev.d, m from rev join b on true");
        assert_eq!(s, "with rev_rows as (select d, sum(x) as rev from t group by d), b_rows as (select avg(rev) as m from rev_rows) select rev_rows.d, m from rev_rows join b_rows on true");
    }

    #[test]
    fn repairs_point_at_the_line() {
        let s = repair("r", "select a\nfrom t", "Unrecognized name: a at [1:8]");
        assert!(s.contains("this line: select a\nOnly columns"));
        assert!(!repair("r", "select a", "odd").contains("this line"));
        let s = repair("Tables:\n-- `d.c` (id INT64, city STRING) partitioned by x\n", "select 1", "Name customer_city not found inside o at [1:1]");
        assert!(s.contains("Columns that exist: city in `d.c`."), "{s}");
        let s = repair("-- `d.c` (id INT64, city STRING) partitioned by x\n", "select day from `d.c`", "Unrecognized name: day at [1:8]");
        assert!(s.contains("`d.c` has no day. It has only: id, city."), "{s}");
    }

    #[test]
    fn values_are_checked_against_the_sample() {
        let all = vec![("`d.o`".to_string(), vec![("channel".to_string(), vec!["social".to_string(), "web".into()])]), ("`d.s`".to_string(), vec![("city".to_string(), vec!["chicago".to_string()])])];
        assert!(unseen("select 1 from `d.o` where channel in ('web', 'social')", &all).is_none());
        let e = unseen("select 1 from `d.o` o where o.channel not in ('web', 'Chicago')", &all).unwrap();
        assert_eq!(e, "No row in the sample has channel = 'Chicago'. It holds 'social', 'web'. 'chicago' is a value of city in `d.s`. ");
        assert_eq!(assumes("select 1 from `d.o` where channel = 'web' and x = 'y'", &all), "It relies on channel 'web', x 'y' (not seen in the first rows). ");
        assert_eq!(assumes("select 'web' as channel", &all), "");
    }
}
