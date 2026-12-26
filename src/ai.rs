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
    pub async fn chat(&self, model: &str, system: &str, user: &str, mut on: impl FnMut(&str)) -> Result<String> {
        let body = json!({
            "model": model, "keep_alive": "20m", "stream": true,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "options": {"temperature": 0.1, "num_ctx": 8192},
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
Reply with one SQL query in a ```sql block and nothing else.";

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
}
