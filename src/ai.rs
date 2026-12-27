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
            // Newer models think for a minute before they write a query. BigQuery
            // checks the answer anyway. Models that cannot think ignore this.
            "model": model, "keep_alive": "20m", "stream": true, "think": false,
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

/// The query in an answer that is still being written.
pub fn partial_sql(s: &str) -> String {
    // Until its line ends, what follows the fence is the name of the language.
    if s.split_once("```").is_some_and(|(_, r)| !r.contains('\n')) { String::new() } else { extract_sql(s) }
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
- Add no condition that the request does not ask for. A place, status or other value that the request names stays that value, even when it is not in the sample.
- A CTE never has the name of one of its columns: call it daily, not revenue.";

/// What usually helps against an error, in words a small model follows.
const HINTS: &[(&str, &str)] = &[
    ("DATEDIFF", "BigQuery has date_diff(later, earlier, day), with an underscore and the unit last."),
    ("Function not found", "BigQuery has extract(year from d), date_trunc(d, month), date_diff(later, earlier, day) and format_date('%Y-%m', d)."),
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

/// Asks for a change to a draft that BigQuery accepts.
pub fn revise(request: &str, sql: &str, what: &str) -> String {
    format!("{request}\n\nYou answered:\n```sql\n{sql}\n```\n{what}\nChange only that and reply with the whole query.")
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

    /// Drafts from several models, judged by the rows they return. The tables
    /// exist only inside the queries, so nothing is billed.
    /// BQX_PROJECT=.. MODELS=a,b [OLLAMA=url] cargo test --release model_check -- --ignored --nocapture
    #[test]
    #[ignore = "needs BigQuery and Ollama"]
    fn model_check() {
        use crate::bq::client::{Client, RunOpts};
        use std::time::Instant;
        const TABLES: &str = "with orders as (select i as order_id, mod(i * 7, 40) as customer_id, ['completed', 'cancelled', 'pending'][offset(if(mod(i, 5) < 3, 0, mod(i, 5) - 2))] as status, cast(10 + mod(i * 37, 190) as numeric) as amount, timestamp_add(timestamp '2026-01-01', interval i * 17 hour) as created_at from unnest(generate_array(1, 500)) i), customers as (select i as customer_id, concat('Customer ', i) as name, ['London', 'Paris', 'Berlin'][offset(mod(i, 3))] as city, date_add(date '2025-06-01', interval i * 5 day) as signup_date from unnest(generate_array(0, 44)) i), order_items as (select i as item_id, 1 + mod(i, 500) as order_id, ['shoes', 'bags', 'hats', 'coats'][offset(mod(div(i, 3), 4))] as category, 1 + mod(i, 4) as quantity, cast(5 + mod(i * 13, 60) as numeric) as unit_price from unnest(generate_array(1, 1200)) i)";
        const NOTES: &str = "Tables:\n-- `shop.orders` (order_id INT64, customer_id INT64, status STRING, amount NUMERIC, created_at TIMESTAMP)\n-- `shop.customers` (customer_id INT64, name STRING, city STRING, signup_date DATE)\n-- `shop.order_items` (item_id INT64, order_id INT64, category STRING, quantity INT64, unit_price NUMERIC)\nSome values of columns, spelled exactly like this. There may be others:\n  category: 'bags', 'coats', 'hats', 'shoes'\n  city: 'Berlin', 'London', 'Paris'\n  status: 'cancelled', 'completed', 'pending'\n";
        let (bq, o) = (Client::new().unwrap(), RunOpts { max_bytes: Some(1), ..Default::default() });
        let project = std::env::var("BQX_PROJECT").unwrap();
        let ai = Ai::new(&std::env::var("OLLAMA").unwrap_or("http://localhost:11434".into()));
        let cases: Vec<(&str, &str)> = include_str!("model_check.txt").trim().split("\n\n").map(|c| c.split_once('\n').unwrap()).collect();
        // Models see names with a dataset, as in the app.
        let whole = |sql: &str| format!("{TABLES} ({})", sql.trim().trim_end_matches(';').replace("shop.", ""));
        // Rows as text; numbers rounded, midnight and the first of a month left out.
        let rows = async |sql: &str| -> Result<Vec<Vec<String>>> {
            let sql = whole(sql);
            let dry = bq.dry_run(&project, &sql, &o).await?;
            anyhow::ensure!(dry.bytes == 0 && !dry.unknown && dry.statement == "SELECT", "not free");
            let s = bq.start(&project, &sql, &o, 2000).await?;
            let f = match s.first { Some(f) => f, None => bq.wait(&s.job, 2000).await? }.frame;
            Ok((0..f.cols.len()).map(|c| (0..f.len).map(|r| {
                let t = f.text(c, r);
                t.parse::<f64>().map_or_else(|_| t.trim_end_matches(" UTC").trim_end_matches("00:00:00").trim().trim_end_matches("-01").to_string(), |n| format!("{:.1}", n + 1e-9))
            }).collect()).collect())
        };
        // Extra columns, other names and another order are all fine.
        fn same(want: &[Vec<String>], got: &[Vec<String>]) -> bool {
            fn pick(want: &[Vec<String>], got: &[Vec<String>], used: &mut Vec<usize>) -> bool {
                if used.len() == want.len() {
                    let sorted = |cols: Vec<&Vec<String>>| {
                        let mut r: Vec<Vec<String>> = (0..cols[0].len()).map(|i| cols.iter().map(|c| c[i].clone()).collect()).collect();
                        r.sort();
                        r
                    };
                    return sorted(want.iter().collect()) == sorted(used.iter().map(|&i| &got[i]).collect());
                }
                (0..got.len()).any(|i| {
                    let fits = !used.contains(&i) && got[i].len() == want[used.len()].len();
                    fits && {
                        used.push(i);
                        let ok = pick(want, got, used);
                        used.pop();
                        ok
                    }
                })
            }
            pick(want, got, &mut vec![])
        }
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut want = vec![];
            for (q, sql) in &cases {
                // One line for each fair reading of the question.
                let mut all = vec![];
                for s in sql.lines() {
                    all.push(rows(s).await.unwrap_or_else(|e| panic!("{q}: {e}")));
                    assert!(!all.last().unwrap()[0].is_empty(), "{q}: no rows");
                }
                want.push(all);
            }
            println!("{} questions, all references run", cases.len());
            for m in std::env::var("MODELS").unwrap_or_default().split(',').filter(|m| !m.is_empty()) {
                ai.warm(m).await;
                let (mut right, mut first, mut valid, mut times, mut firsts) = (0, 0, 0, vec![], vec![]);
                for ((q, _), want) in cases.iter().zip(&want) {
                    let (user, t) = (format!("{NOTES}\nRequest: {q}"), Instant::now());
                    let (mut ask, mut heat, mut tries, mut seen) = (user.clone(), 0.1, 0, None);
                    let (sql, res) = loop {
                        let sql = match ai.chat(m, SYSTEM, &ask, heat, |_| _ = seen.get_or_insert(t.elapsed())).await {
                            Ok(s) => extract_sql(&s),
                            Err(e) => break (String::new(), Err(e)),
                        };
                        tries += 1;
                        match bq.dry_run(&project, &whole(&sql), &o).await {
                            Err(e) if tries < 4 => (ask, heat) = if tries == 2 { (user.clone(), 0.7) } else { (repair(&user, &sql, &e.to_string()), 0.1) },
                            Err(e) => break (sql, Err(e)),
                            Ok(_) => break (sql.clone(), Ok(sql)),
                        }
                    };
                    let took = t.elapsed().as_secs_f64();
                    let got = match res { Ok(s) => rows(&s).await, Err(e) => Err(e) };
                    let ok = got.as_ref().is_ok_and(|g| want.iter().any(|w| same(w, g)));
                    (right, first, valid) = (right + usize::from(ok), first + usize::from(ok && tries == 1), valid + usize::from(got.is_ok()));
                    times.push(took);
                    firsts.extend(seen.map(|s| s.as_secs_f64()));
                    println!("{m} {} {took:5.1}s {tries}x  {q}", if ok { "right" } else if got.is_ok() { "WRONG" } else { "ERROR" });
                    if !ok {
                        println!("{}\n{}", got.err().map_or(String::new(), |e| e.to_string()), sql.lines().map(|l| format!("      {l}\n")).collect::<String>());
                    }
                }
                times.sort_by(f64::total_cmp);
                firsts.sort_by(f64::total_cmp);
                println!("== {m}: {right}/{} right, {first} at the first try, {valid} valid, median {:.1}s, slowest {:.1}s, first word {:.1}s\n", cases.len(), times[times.len() / 2], times.last().unwrap(), firsts.get(firsts.len() / 2).unwrap_or(&0.0));
            }
        });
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
}
