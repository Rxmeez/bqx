//! Models through Ollama (local default) or any OpenAI-compatible endpoint
//! (llama.cpp server, LM Studio, vLLM, or opt-in remote APIs). Nothing ever
//! leaves the machine unless the user explicitly points `ai.url` elsewhere.
use crate::values::{self, Column};
use anyhow::{Result, bail};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Ollama,
    OpenAi,
}

impl Provider {
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("openai") { Self::OpenAi } else { Self::Ollama }
    }
}

/// True when `url` targets loopback (`localhost`, `127.0.0.1`, `::1`).
pub fn is_local_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    match u.host_str() {
        Some(h) if h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1" || h == "[::1]" => true,
        Some(h) if h.starts_with("127.") => h.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()),
        _ => false,
    }
}

#[derive(Clone)]
pub struct Ai {
    http: reqwest::Client,
    url: String,
    provider: Provider,
    api_key_env: String,
}

impl Ai {
    #[cfg(test)]
    pub fn new(url: &str) -> Self {
        Self::configured(url, "ollama", "")
    }

    pub fn configured(url: &str, provider: &str, api_key_env: &str) -> Self {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_millis(1200)).build().unwrap_or_default();
        Self {
            http,
            url: url.trim_end_matches('/').into(),
            provider: Provider::parse(provider),
            api_key_env: api_key_env.trim().into(),
        }
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    fn auth(&self, rq: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if !self.api_key_env.is_empty()
            && let Ok(key) = std::env::var(&self.api_key_env)
            && !key.trim().is_empty()
        {
            return rq.bearer_auth(key.trim());
        }
        rq
    }

    fn openai_base(&self) -> String {
        if self.url.ends_with("/v1") { self.url.clone() } else { format!("{}/v1", self.url) }
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        match self.provider {
            Provider::Ollama => {
                let v: Value = self.http.get(format!("{}/api/tags", self.url)).timeout(Duration::from_secs(2)).send().await?.json().await?;
                Ok(v["models"].as_array().map_or(vec![], |a| a.iter().filter_map(|m| m["name"].as_str().map(Into::into)).collect()))
            }
            Provider::OpenAi => {
                let rq = self.auth(self.http.get(format!("{}/models", self.openai_base())).timeout(Duration::from_secs(4)));
                let resp = rq.send().await?;
                if !resp.status().is_success() {
                    bail!("AI server returned {}", resp.status());
                }
                let v: Value = resp.json().await?;
                Ok(v["data"].as_array().map_or(vec![], |a| a.iter().filter_map(|m| m["id"].as_str().map(Into::into)).collect()))
            }
        }
    }

    /// Loads a model so the first real completion is not a cold start.
    pub async fn warm(&self, model: &str) {
        if self.provider == Provider::Ollama {
            let _ = self.http.post(format!("{}/api/generate", self.url)).json(&json!({"model": model, "keep_alive": "20m"})).send().await;
        }
    }

    /// Fill-in-the-middle: returns text to insert between prefix and suffix.
    pub async fn complete(&self, model: &str, prefix: &str, suffix: &str) -> Result<String> {
        match self.provider {
            Provider::Ollama => {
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
            Provider::OpenAi => {
                let mut body = json!({
                    "model": model, "prompt": prefix, "max_tokens": 40, "temperature": 0,
                    "stop": ["\n\n", ";", "--", "```"],
                });
                if !suffix.is_empty() {
                    body["suffix"] = suffix.into();
                }
                let rq = self.auth(self.http.post(format!("{}/completions", self.openai_base())).timeout(Duration::from_secs(15)).json(&body));
                let v: Value = rq.send().await?.json().await?;
                if let Some(e) = v["error"]["message"].as_str().or_else(|| v["error"].as_str()) {
                    bail!("{e}");
                }
                let txt = v["choices"][0]["text"].as_str().unwrap_or("");
                Ok(clean(txt, prefix, suffix))
            }
        }
    }

    /// Streams a chat answer, calling `on` with each piece of text.
    pub async fn chat(&self, model: &str, system: &str, user: &str, temperature: f32, mut on: impl FnMut(&str)) -> Result<String> {
        match self.provider {
            Provider::Ollama => {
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
            Provider::OpenAi => {
                let body = json!({
                    "model": model,
                    "stream": true,
                    "temperature": temperature,
                    "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
                });
                let rq = self.auth(self.http.post(format!("{}/chat/completions", self.openai_base())).timeout(Duration::from_secs(180)).json(&body));
                let mut r = rq.send().await?;
                if !r.status().is_success() {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    let v: Value = serde_json::from_str(&txt).unwrap_or_default();
                    let msg = v["error"]["message"].as_str().unwrap_or(&txt);
                    bail!("AI server ({st}): {}", msg.trim());
                }
                let (mut out, mut buf) = (String::new(), Vec::new());
                while let Some(b) = r.chunk().await? {
                    buf.extend_from_slice(&b);
                    while let Some(i) = buf.iter().position(|&c| c == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        if let Some(tok) = parse_sse_line(&String::from_utf8_lossy(&line))? {
                            out.push_str(&tok);
                            on(&tok);
                        }
                    }
                }
                Ok(out)
            }
        }
    }
}

/// Parses one Server-Sent Event line from an OpenAI-compatible `/v1/chat/completions` stream.
pub fn parse_sse_line(line: &str) -> Result<Option<String>> {
    let line = line.trim();
    let Some(data) = line.strip_prefix("data:") else { return Ok(None) };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(data).unwrap_or_default();
    if let Some(e) = v["error"]["message"].as_str().or_else(|| v["error"].as_str()) {
        bail!("{e}");
    }
    Ok(v["choices"][0]["delta"]["content"].as_str().map(String::from))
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
- Group by exactly what the request names after \"per\", \"each\" or \"in each\", and nothing else: no extra date, id or name. An average per city is one avg() over all its rows, not an average of averages.
- Add no condition that the request does not ask for: no status, no date, no \"this month\". A place, status or other value that the request names stays that value, even when it is not in the sample.
- A CTE never has the name of one of its columns: call it daily, not revenue.";

/// How to do what small models get wrong, said only when a request is about it.
/// A rule that is always there is soon ignored. Any of the words is enough.
const RECIPES: &[(&[&str], &str)] = &[
    (&["weekday", "day of the week", "days of the week", "day of week", "day name", "name of the day"], "Name of the weekday: format_date('%A', date(x)). Group by that alone, without the date. Never number or name the days yourself."),
    (&["second", "third", "fourth", "2nd", "3rd", "next order", "between their", "between the first"], "To compare the first with a later one: number the rows with row_number() over (partition by who order by time) as n in one CTE. Then one row for each who: select who, date_diff(date(max(if(n = 2, time, null))), date(max(if(n = 1, time, null))), day) from it group by who having max(n) >= 2. Use 3 for the third."),
    (&["never", "without any", "have no ", "has no ", "had no "], "Those without any: select t.name from t where not exists (select 1 from o where o.id = t.id). The inner select has only that one condition: any row at all counts, whatever its status."),
    (&["percent", "share", "ratio", "proportion", "rate of", " rate"], "Share of rows of a kind: 100 * countif(condition) / count(*) from the table, group by what it is per. One select over all rows: no where, no CTE for each count, no join of two counts."),
    (&["best", "most", "top", "largest", "biggest", "highest", "lowest", "smallest"], "The best one in each group: first aggregate by group and item only, then in the next CTE keep it with qualify row_number() over (partition by group order by total desc) = 1. For the single row with the largest value, do not aggregate: qualify row_number() over (partition by group order by value desc, time) = 1 keeps its other columns."),
    (&["running", "cumulative", "so far", "to date"], "Running total: aggregate by day or month in one CTE, then sum(total) over (order by day) in the next."),
    (&["previous", "month before", "week before", "day before", "year before", "change from", "growth", "compared"], "Change from the one before: aggregate by period in one CTE, then lag(total) over (order by period) as before in the next. The difference or change is total - before. Only if the request says percent or growth: 100 * safe_divide(total - before, before)."),
];

/// The recipes for a request, to go before it.
pub fn recipes(request: &str) -> String {
    let low = request.to_lowercase();
    let r: Vec<_> = RECIPES.iter().filter(|r| r.0.iter().any(|w| low.contains(w))).map(|r| format!("- {}\n", r.1)).collect();
    if r.is_empty() { String::new() } else { format!("How to do this in BigQuery:\n{}\n", r.concat()) }
}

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

/// Writes a query and corrects it until `check` accepts it. Returns what is
/// still wrong when it never does. `asked` is all that the user said.
#[allow(clippy::too_many_arguments)]
pub async fn draft(ai: &Ai, m: &str, user: &str, asked: &str, values: &[Column], check: impl Fn(String) -> BoxFuture<'static, Result<()>>, step: impl Fn(&str, Option<String>), write: impl Fn(&str)) -> Result<(String, Option<anyhow::Error>)> {
    step("writing", None);
    let mut sql = extract_sql(&ai.chat(m, SYSTEM, user, 0.1, &write).await?);
    step("checking", None);
    let mut wrong = check(sql.clone()).await.err();
    // Repair, start afresh, repair: small models repeat their mistakes.
    for n in 0..3 {
        if wrong.as_ref().is_some_and(|e| e.to_string().contains("STRUCT<")) {
            let other = rename_ctes(&sql);
            if check(other.clone()).await.is_ok() {
                (sql, wrong) = (other, None);
            }
        }
        let Some(e) = &wrong else { break };
        let (ask, heat) = if n == 1 { (user.to_string(), 0.7) } else { (repair(user, &sql, &e.to_string()), 0.1) };
        step(&format!("{}, attempt {}", if n == 1 { "starting over" } else { "repairing" }, n + 2), Some(e.to_string()));
        sql = extract_sql(&ai.chat(m, SYSTEM, &ask, heat, &write).await?);
        step("checking", None);
        wrong = check(sql.clone()).await.err();
    }
    if wrong.is_none() {
        // A value that no row has gives an empty answer, not an error.
        sql = values::correct(&sql, values);
        if let Some(e) = values::complaint(asked, &sql, values) {
            step("correcting a condition", Some(e.clone()));
            let other = extract_sql(&ai.chat(m, SYSTEM, &revise(user, &sql, &e), 0.1, &write).await?);
            step("checking", None);
            let other = values::correct(&other, values);
            if values::faithful(asked, &sql, &other) && check(other.clone()).await.is_ok() {
                sql = other;
            }
        }
    }
    Ok((sql, wrong))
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
    /// Judge new instructions by new questions, not by those they were written for.
    /// BQX_PROJECT=.. MODELS=a,b [SET=0] [OLLAMA=url] cargo test --release model_check -- --ignored --nocapture
    #[test]
    #[ignore = "needs BigQuery and Ollama"]
    fn model_check() {
        use crate::bq::client::{Client, RunOpts};
        use futures::FutureExt;
        use std::time::Instant;
        let (bq, o) = (Client::new().unwrap(), RunOpts { max_bytes: Some(1), ..Default::default() });
        let project = std::env::var("BQX_PROJECT").unwrap();
        let ai = Ai::new(&std::env::var("OLLAMA").unwrap_or("http://localhost:11434".into()));
        // Models see names with a dataset, as in the app.
        let whole = |tables: &str, sql: &str| format!("{tables} ({})", sql.trim().trim_end_matches(';').replace("shop.", "").replace("support.", "").replace("fleet.", ""));
        // Rows as text; numbers rounded, midnight and the first of a month left out.
        let rows = async |tables: &str, sql: &str| -> Result<Vec<Vec<String>>> {
            let sql = whole(tables, sql);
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
            for (set, text) in include_str!("model_check.txt").trim().split("\n\n====\n\n").enumerate() {
            if std::env::var("SET").is_ok_and(|s| s != set.to_string()) {
                continue;
            }
            let mut parts = text.split("\n\n");
            let (tables, notes) = (parts.next().unwrap(), parts.next().unwrap());
            let cases: Vec<(&str, &str)> = parts.map(|c| c.split_once('\n').unwrap()).collect();
            // The same values as the notes give: `  city: 'Berlin', 'London'`.
            let values: Vec<Column> = notes.lines().filter_map(|l| l.strip_prefix("  ")?.split_once(": ")).map(|(name, v)| {
                let table = notes.lines().find(|l| l.starts_with("-- ") && l.contains(&format!(" {name} "))).unwrap();
                Column { table: table[3..].split(' ').next().unwrap().into(), name: name.into(), values: v.split(", ").map(|v| v.trim_matches('\'').into()).collect(), all: true }
            }).collect();
            let mut want = vec![];
            for (q, sql) in &cases {
                // One line for each fair reading of the question.
                let mut all = vec![];
                for s in sql.lines() {
                    all.push(rows(tables, s).await.unwrap_or_else(|e| panic!("{q}: {e}")));
                    assert!(!all.last().unwrap()[0].is_empty(), "{q}: no rows");
                }
                want.push(all);
            }
            println!("set {set}: {} questions, all references run", cases.len());
            for m in std::env::var("MODELS").unwrap_or_default().split(',').filter(|m| !m.is_empty()) {
                ai.warm(m).await;
                let (mut right, mut first, mut valid, mut times, mut firsts) = (0, 0, 0, vec![], vec![]);
                for ((q, _), want) in cases.iter().zip(&want) {
                    let (user, t) = (format!("{notes}\n\n{}Request: {q}", recipes(q)), Instant::now());
                    let (tries, seen) = (std::cell::Cell::new(0), std::cell::Cell::new(None));
                    let check = |s: String| {
                        tries.set(tries.get() + 1);
                        let (bq, project, o, s) = (bq.clone(), project.clone(), o.clone(), whole(tables, &s));
                        async move { bq.dry_run(&project, &s, &o).await.map(|_| ()) }.boxed()
                    };
                    let first_word = |_: &str| if seen.get().is_none() { seen.set(Some(t.elapsed())) };
                    let (sql, res) = match draft(&ai, m, &user, q, &values, check, |_, _| (), first_word).await {
                        Ok((s, None)) => (s.clone(), Ok(s)),
                        Ok((s, Some(e))) => (s, Err(e)),
                        Err(e) => (String::new(), Err(e)),
                    };
                    let (tries, seen) = (tries.get(), seen.get());
                    let took = t.elapsed().as_secs_f64();
                    let got = match res { Ok(s) => rows(tables, &s).await, Err(e) => Err(e) };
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
                println!("== set {set} {m}: {right}/{} right, {first} at the first try, {valid} valid, median {:.1}s, slowest {:.1}s, first word {:.1}s\n", cases.len(), times[times.len() / 2], times.last().unwrap(), firsts.get(firsts.len() / 2).unwrap_or(&0.0));
            }
            }
        });
    }

    #[test]
    fn recipes_come_only_when_asked_for() {
        assert_eq!(recipes("orders by status"), "");
        assert!(recipes("Orders per Day of the Week").contains("format_date('%A'"));
        assert!(recipes("days between their first and second order").contains("row_number()"));
        // Nothing here is about shares or rankings.
        assert!(!recipes("running total of revenue").contains("countif"));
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
    fn openai_sse_and_local_url_checks() {
        assert!(is_local_url("http://localhost:11434"));
        assert!(is_local_url("http://127.0.0.1:8080/v1"));
        assert!(is_local_url("http://[::1]:1234"));
        assert!(!is_local_url("https://api.openai.com/v1"));
        assert!(!is_local_url("http://gpu-box.internal:11434"));

        assert_eq!(parse_sse_line("data: {\"choices\":[{\"delta\":{\"content\":\"select \"}}]}").unwrap().as_deref(), Some("select "));
        assert_eq!(parse_sse_line("data: [DONE]").unwrap(), None);
        assert_eq!(parse_sse_line(": keep-alive").unwrap(), None);
        assert!(parse_sse_line("data: {\"error\":{\"message\":\"rate limit\"}}").is_err());
    }
}
