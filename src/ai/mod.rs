//! Unified AI backend supporting local Ollama, subscription CLIs (`claude`,
//! `codex`, `gemini`), Anthropic Messages API, and OpenAI-compatible endpoints
//! (OpenAI, LM Studio, llama.cpp, vLLM). Local Ollama is the zero-config
//! default; hosted providers require an explicit session confirmation.
pub mod agent;
pub mod blueprint;
pub mod cost;
pub mod providers;
pub mod talk;
pub mod usage;
pub use blueprint::*;
pub use cost::Spent;
pub use providers::*;
pub use usage::*;

use crate::values::{self, Column};
use anyhow::{Context, Result, bail};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One message in a multi-turn AI conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMsg {
    pub role: &'static str,
    pub content: String,
}

impl ChatMsg {
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: "user", content: content.into() }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: "assistant", content: content.into() }
    }
}

/// Formats multi-turn messages as a clean transcript for CLI providers that take a single stdin prompt.
fn format_cli_transcript(messages: &[ChatMsg]) -> String {
    if messages.len() == 1 && messages[0].role == "user" {
        return messages[0].content.clone();
    }
    let mut out = String::new();
    let last_idx = messages.len().saturating_sub(1);
    if last_idx > 0 {
        out.push_str("Previous conversation turns (oldest to newest):\n");
        for m in &messages[..last_idx] {
            let tag = if m.role == "assistant" { "Assistant" } else { "User" };
            out.push_str(&format!("\n[{tag}]\n{}\n", m.content.trim()));
        }
        out.push_str("\n---\nCurrent turn:\n");
    }
    if let Some(last) = messages.last() {
        out.push_str(&last.content);
    }
    out
}

/// Claude's CLI adds the CLAUDE.md of the folder, memories, skills and hooks of
/// its user to every question, which costs ten times as much and says things
/// about other work. This leaves them out; versions that do not know it go on.
const CLI_ENV: [(&str, &str); 1] = [("CLAUDE_CODE_SAFE_MODE", "1")];

#[derive(Clone)]
pub struct Ai {
    http: reqwest::Client,
    url: String,
    provider: Provider,
    api_key_env: String,
    effort: Effort,
    /// What this copy and those made from it with `clone` have used.
    meter: Arc<Mutex<Spent>>,
}

impl Ai {
    #[cfg(test)]
    pub fn new(url: &str) -> Self {
        Self::configured(url, "ollama", "", "medium")
    }

    pub fn configured(url: &str, provider: &str, api_key_env: &str, effort: &str) -> Self {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_millis(1200)).build().unwrap_or_default();
        Self {
            http,
            url: url.trim_end_matches('/').into(),
            provider: Provider::parse(provider),
            api_key_env: api_key_env.trim().into(),
            effort: Effort::parse(effort),
            meter: Default::default(),
        }
    }

    /// A copy that counts from zero, for one piece of work.
    pub fn metered(&self) -> Self {
        Self { meter: Default::default(), ..self.clone() }
    }

    pub fn spent(&self) -> Spent {
        *self.meter.lock().unwrap()
    }

    pub fn charge(&self, s: Spent) {
        self.meter.lock().unwrap().add(s);
    }

    /// Notes what a line of an answer says about its cost.
    fn count(&self, model: &str, line: &str) {
        if let Some(s) = cost::read(self.provider, model, line) {
            self.charge(s);
        }
    }

    /// Options for Claude's CLI: no tools, and none of the user's MCP servers,
    /// which would add twenty thousand tokens to every question.
    fn claude_args(&self, model: &str, system: &str, live: bool) -> Vec<String> {
        let mut a = vec!["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages", "--no-session-persistence", "--strict-mcp-config", "--tools", "", "--effort", self.effort.id(), "--system-prompt", system];
        if live {
            a.extend(["--input-format", "stream-json"]);
        }
        if !model.is_empty() && model != "default" && !model.contains(':') {
            a.extend(["--model", model]);
        }
        a.into_iter().map(Into::into).collect()
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn effort(&self) -> Effort {
        self.effort
    }

    fn resolve_key(&self, fallback_env: &str) -> Option<String> {
        let name = if self.api_key_env.is_empty() { fallback_env } else { self.api_key_env.as_str() };
        if !name.is_empty()
            && let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
        None
    }

    fn auth(&self, rq: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let base = self.openai_base();
        let fallback = if base.contains("api.openai.com") { "OPENAI_API_KEY" } else { "" };
        if let Some(key) = self.resolve_key(fallback) {
            return rq.bearer_auth(key);
        }
        rq
    }

    pub fn effective_url(&self) -> String {
        match self.provider {
            Provider::OpenAi => self.openai_base(),
            Provider::Anthropic => self.anthropic_url(),
            _ => self.url.clone(),
        }
    }

    pub fn is_local(&self) -> bool {
        self.provider.is_local(&self.effective_url())
    }

    fn openai_base(&self) -> String {
        let base = if self.url.contains("localhost:11434") && self.resolve_key("OPENAI_API_KEY").is_some() {
            "https://api.openai.com/v1"
        } else {
            self.url.as_str()
        };
        let trimmed = base.trim_end_matches('/');
        if trimmed.ends_with("/v1")
            || trimmed.ends_with("/v2")
            || trimmed.contains("/v1beta")
            || trimmed.contains("/openai")
        {
            trimmed.to_string()
        } else {
            format!("{trimmed}/v1")
        }
    }

    fn anthropic_url(&self) -> String {
        if self.url.is_empty() || self.url.contains("localhost:11434") || self.url.contains("127.0.0.1:11434") {
            "https://api.anthropic.com/v1/messages".into()
        } else if self.url.ends_with("/v1/messages") {
            self.url.clone()
        } else {
            format!("{}/v1/messages", self.url.trim_end_matches("/v1"))
        }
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
            Provider::Anthropic => {
                if self.resolve_key("ANTHROPIC_API_KEY").is_none() {
                    bail!("Set ANTHROPIC_API_KEY (or ai.api_key_env) to use Anthropic API");
                }
                Ok(self.provider.curated_models().iter().map(|s| (*s).to_string()).collect())
            }
            Provider::ClaudeCli | Provider::CodexCli | Provider::Antigravity => {
                let prov = self.provider;
                let (st, detail) = tokio::task::spawn_blocking(move || cli_auth_status(prov))
                    .await
                    .unwrap_or((ProviderStatus::Unavailable, "auth check failed".into()));
                if st != ProviderStatus::Ready {
                    bail!("{detail}");
                }
                Ok(prov.curated_models().iter().map(|s| (*s).to_string()).collect())
            }
        }
    }

    /// Runs a live end-to-end health check for `(self.provider, model)` and
    /// returns the response time in milliseconds. Never spawns an interactive
    /// OAuth flow for unauthenticated CLIs (checks auth status first).
    pub async fn verify_live(&self, model: &str) -> Result<u64> {
        let t0 = std::time::Instant::now();
        match self.provider {
            Provider::Ollama => {
                let models = self.models().await.context("Ollama is not reachable at the configured URL")?;
                let target = if model.is_empty() || model == "default" {
                    self.provider.default_ask_model()
                } else {
                    model
                };
                let found = models.iter().any(|x| x == target || x.split(':').next() == Some(target));
                if !found {
                    bail!("Model '{target}' is not pulled in Ollama yet (run: ollama pull {target})");
                }
                Ok(t0.elapsed().as_millis() as u64)
            }
            Provider::OpenAi => {
                let models = self.models().await?;
                if models.is_empty() {
                    bail!("Server responded, but returned no available models");
                }
                Ok(t0.elapsed().as_millis() as u64)
            }
            Provider::Anthropic => {
                let key = self.resolve_key("ANTHROPIC_API_KEY").context("Set ANTHROPIC_API_KEY in your shell")?;
                let m = if model.is_empty() || model == "default" { self.provider.default_ask_model() } else { model };
                let body = json!({
                    "model": m,
                    "max_tokens": 4,
                    "messages": [{"role": "user", "content": "OK"}],
                });
                let resp = self
                    .http
                    .post(self.anthropic_url())
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .timeout(Duration::from_secs(12))
                    .json(&body)
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    let st = resp.status();
                    let txt = resp.text().await.unwrap_or_default();
                    let v: Value = serde_json::from_str(&txt).unwrap_or_default();
                    let msg = v["error"]["message"].as_str().unwrap_or(&txt);
                    bail!("Anthropic API ({st}): {}", msg.trim());
                }
                Ok(t0.elapsed().as_millis() as u64)
            }
            Provider::ClaudeCli | Provider::CodexCli | Provider::Antigravity => {
                let prov = self.provider;
                let (st, detail) = tokio::task::spawn_blocking(move || cli_auth_status(prov))
                    .await
                    .unwrap_or((ProviderStatus::Unavailable, "auth check failed".into()));
                if st != ProviderStatus::Ready {
                    bail!("{detail}");
                }
                let ping = tokio::time::timeout(
                    Duration::from_secs(20),
                    self.chat(model, "Reply with OK and nothing else.", "ping", 0.0, |_| {}),
                )
                .await
                .map_err(|_| anyhow::anyhow!("{} timed out after 20s — check network or sign-in", prov.badge()))??;
                if ping.trim().is_empty() {
                    bail!("{} returned an empty reply", prov.badge());
                }
                Ok(t0.elapsed().as_millis() as u64)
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
            // Subscription CLIs & Anthropic Messages API are for Ask / Dashboards, not 200ms FIM ghost text.
            _ => Ok(String::new()),
        }
    }

    /// Streams a chat answer, calling `on` with each piece of text.
    pub async fn chat(&self, model: &str, system: &str, user: &str, temperature: f32, on: impl FnMut(&str)) -> Result<String> {
        self.chat_stream(model, system, user, temperature, on, |_| {}).await
    }

    /// Streams a single-turn chat answer, emitting answer tokens to `on` and live thinking deltas to `on_think`.
    pub async fn chat_stream(
        &self,
        model: &str,
        system: &str,
        user: &str,
        temperature: f32,
        on: impl FnMut(&str),
        on_think: impl FnMut(&str),
    ) -> Result<String> {
        self.chat_messages_stream(model, system, &[ChatMsg::user(user)], temperature, on, on_think).await
    }

    /// Streams a multi-turn conversation across all 6 providers: sends native
    /// `messages[]` arrays to Ollama/OpenAI/Anthropic and a clean compacted
    /// transcript to CLI providers (`claude`, `codex`, `agy`).
    pub async fn chat_messages_stream(
        &self,
        model: &str,
        system: &str,
        messages: &[ChatMsg],
        temperature: f32,
        mut on: impl FnMut(&str),
        mut on_think: impl FnMut(&str),
    ) -> Result<String> {
        match self.provider {
            Provider::Ollama => {
                let think = matches!(self.effort, Effort::High | Effort::Max);
                let mut msgs = vec![json!({"role": "system", "content": system})];
                for m in messages {
                    msgs.push(json!({"role": m.role, "content": m.content}));
                }
                let body = json!({
                    "model": model, "keep_alive": "20m", "stream": true, "think": think,
                    "messages": msgs,
                    "options": {"temperature": temperature, "num_ctx": 12288},
                });
                let mut r = self.http.post(format!("{}/api/chat", self.url)).timeout(Duration::from_secs(180)).json(&body).send().await?;
                if !r.status().is_success() {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    let v: Value = serde_json::from_str(&txt).unwrap_or_default();
                    let msg = v["error"].as_str().unwrap_or(&txt);
                    bail!("Ollama ({st}): {}", msg.trim());
                }
                let (mut out, mut buf) = (String::new(), Vec::new());
                while let Some(b) = r.chunk().await? {
                    buf.extend_from_slice(&b);
                    while let Some(i) = buf.iter().position(|&c| c == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        let v: Value = serde_json::from_slice(&line).unwrap_or_default();
                        if v["done"] == true {
                            self.count(model, &String::from_utf8_lossy(&line));
                        }
                        if let Some(e) = v["error"].as_str() {
                            bail!("{e}");
                        }
                        if let Some(th) = v["message"]["thinking"].as_str()
                            && !th.is_empty()
                        {
                            on_think(th);
                        }
                        if let Some(t) = v["message"]["content"].as_str()
                            && !t.is_empty()
                        {
                            out.push_str(t);
                            on(t);
                        }
                    }
                }
                Ok(out)
            }
            Provider::OpenAi => {
                let m = if model.is_empty() || model == "default" { self.provider.default_ask_model() } else { model };
                let mut msgs = vec![json!({"role": "system", "content": system})];
                for msg in messages {
                    msgs.push(json!({"role": msg.role, "content": msg.content}));
                }
                let ml = m.to_ascii_lowercase();
                let is_reasoning = ml.starts_with("o1") || ml.starts_with("o3") || ml.starts_with("o4") || ml.starts_with("gpt-5");
                let mut body = json!({
                    "model": m,
                    "stream": true,
                    "messages": msgs,
                });
                if is_reasoning {
                    let eff = if self.effort == Effort::Max { "high" } else { self.effort.id() };
                    body["reasoning_effort"] = eff.into();
                } else {
                    body["temperature"] = temperature.into();
                }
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
                        let line = String::from_utf8_lossy(&line);
                        self.count(m, &line);
                        match parse_sse_line(&line)? {
                            Some(CliChunk::Delta(tok)) => {
                                out.push_str(&tok);
                                on(&tok);
                            }
                            Some(CliChunk::Thinking(th)) => on_think(&th),
                            Some(CliChunk::Full(tok)) => {
                                out.push_str(&tok);
                                on(&tok);
                            }
                            None => {}
                        }
                    }
                }
                Ok(out)
            }
            Provider::Anthropic => {
                let key = self.resolve_key("ANTHROPIC_API_KEY").context("Missing ANTHROPIC_API_KEY environment variable")?;
                let m = if model.is_empty() || model == "default" { self.provider.default_ask_model() } else { model };
                let msgs: Vec<Value> = messages.iter().map(|msg| json!({"role": msg.role, "content": msg.content})).collect();
                let mut body = json!({
                    "model": m,
                    "max_tokens": if thinks_by_itself(m) { 32_000 } else if matches!(self.effort, Effort::High | Effort::Max) { 12_000 } else { 4096 },
                    "stream": true,
                    "system": system,
                    "messages": msgs,
                });
                if thinks_by_itself(m) {
                    body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
                    body["output_config"] = json!({"effort": self.effort.id()});
                } else {
                    match self.effort {
                        Effort::High => body["thinking"] = json!({"type": "enabled", "budget_tokens": 4096}),
                        Effort::Max => body["thinking"] = json!({"type": "enabled", "budget_tokens": 8192}),
                        _ => body["temperature"] = temperature.into(),
                    }
                }
                // What a conversation of several messages repeats is read from the cache.
                if messages.len() > 1 {
                    body["cache_control"] = json!({"type": "ephemeral"});
                }
                let mut r = self
                    .http
                    .post(self.anthropic_url())
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .timeout(Duration::from_secs(180))
                    .json(&body)
                    .send()
                    .await?;
                if !r.status().is_success() {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    let v: Value = serde_json::from_str(&txt).unwrap_or_default();
                    let msg = v["error"]["message"].as_str().unwrap_or(&txt);
                    bail!("Anthropic API ({st}): {}", msg.trim());
                }
                let (mut out, mut buf) = (String::new(), Vec::new());
                while let Some(b) = r.chunk().await? {
                    buf.extend_from_slice(&b);
                    while let Some(i) = buf.iter().position(|&c| c == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        let line = String::from_utf8_lossy(&line);
                        self.count(m, &line);
                        match parse_anthropic_sse_line(&line)? {
                            Some(CliChunk::Delta(tok)) => {
                                out.push_str(&tok);
                                on(&tok);
                            }
                            Some(CliChunk::Thinking(th)) => on_think(&th),
                            Some(CliChunk::Full(tok)) => {
                                out.push_str(&tok);
                                on(&tok);
                            }
                            None => {}
                        }
                    }
                }
                Ok(out)
            }
            Provider::ClaudeCli => {
                let prompt = format_cli_transcript(messages);
                self.cli_chat(Provider::ClaudeCli, model, system, &prompt, on, on_think).await
            }
            Provider::CodexCli => {
                let prompt = format_cli_transcript(messages);
                self.cli_chat(Provider::CodexCli, model, system, &prompt, on, on_think).await
            }
            Provider::Antigravity => {
                let prompt = format_cli_transcript(messages);
                self.cli_chat(Provider::Antigravity, model, system, &prompt, on, on_think).await
            }
        }
    }

    async fn cli_chat(
        &self,
        kind: Provider,
        model: &str,
        system: &str,
        user: &str,
        mut on: impl FnMut(&str),
        mut on_think: impl FnMut(&str),
    ) -> Result<String> {
        let bin = kind.cli_bin().context("Not a CLI provider")?;
        let use_model = (!model.is_empty() && model != "default" && !model.contains(':')).then(|| model.to_string());
        let (args, stdin_payload): (Vec<String>, String) = match kind {
            Provider::ClaudeCli => {
                (self.claude_args(model, system, false), user.to_string())
            }
            Provider::CodexCli => {
                let codex_effort = if self.effort == Effort::Max { "high" } else { self.effort.id() };
                let mut a = vec![
                    "exec".into(),
                    "--skip-git-repo-check".into(),
                    "--ephemeral".into(),
                    "--sandbox".into(),
                    "read-only".into(),
                    "--effort".into(),
                    codex_effort.into(),
                    "--json".into(),
                ];
                if let Some(m) = use_model {
                    a.push("--model".into());
                    a.push(m);
                }
                a.push("-".into());
                (a, format!("System instructions:\n{system}\n\n{user}"))
            }
            Provider::Antigravity => {
                let mut a = vec![
                    "--input-format".into(),
                    "stream-json".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                    "--disable-slash-commands".into(),
                    "--effort".into(),
                    self.effort.id().into(),
                ];
                if let Some(m) = use_model {
                    a.push("--model".into());
                    a.push(m);
                }
                let content = format!("System instructions:\n{system}\n\n{user}");
                let line = format!("{}\n", json!({"event": "user", "message": {"content": content}}));
                (a, line)
            }
            _ => unreachable!(),
        };

        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
        let mut child = tokio::process::Command::new(bin)
            .args(&args)
            .envs(CLI_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| anyhow::anyhow!("Could not start `{bin}`: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stdin_payload.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
        let stderr = child.stderr.take();
        let err_task = tokio::spawn(async move {
            let mut s = String::new();
            if let Some(mut e) = stderr {
                let _ = e.read_to_string(&mut s).await;
            }
            s
        });
        let mut out = String::new();
        let mut streamed = false;
        if let Some(stdout) = child.stdout.take() {
            let mut lines = AsyncBufReader::new(stdout).lines();
            while let Some(line) = tokio::time::timeout(Duration::from_secs(120), lines.next_line())
                .await
                .map_err(|_| anyhow::anyhow!("`{bin}` timed out waiting for output (120s idle)"))??
            {
                self.count(model, &line);
                let parsed = match kind {
                    Provider::ClaudeCli => parse_claude_stream_line(&line, streamed),
                    Provider::CodexCli => parse_codex_stream_line(&line),
                    Provider::Antigravity => parse_agy_stream_line(&line, streamed),
                    _ => Ok(None),
                }?;
                if let Some(chunk) = parsed {
                    match chunk {
                        CliChunk::Delta(t) => {
                            streamed = true;
                            out.push_str(&t);
                            on(&t);
                        }
                        CliChunk::Thinking(th) => {
                            on_think(&th);
                        }
                        CliChunk::Full(t) => {
                            if !streamed {
                                on(&t);
                                out = t;
                            }
                        }
                    }
                }
            }
        }
        let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .map_err(|_| anyhow::anyhow!("`{bin}` did not exit cleanly"))??;
        let stderr_txt = err_task.await.unwrap_or_default();
        if !status.success() {
            let msg = stderr_txt.trim();
            let msg = if msg.is_empty() {
                format!("`{bin}` exited with {status}")
            } else {
                format!("`{bin}` failed: {}", msg.lines().last().unwrap_or(msg))
            };
            bail!("{msg}");
        }
        if out.trim().is_empty() {
            bail!("`{bin}` returned an empty response (check that you are signed in)");
        }
        Ok(out)
    }
}

/// Claude models up to 4.5 take a number of tokens to think with. Later ones
/// decide themselves, and refuse that number and a temperature.
fn thinks_by_itself(model: &str) -> bool {
    !["claude-3", "-4-0", "-4-1", "-4-5", "-4-2025"].iter().any(|old| model.contains(old))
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

pub const SYSTEM: &str = "You are the SQL assistant inside bqx, an interactive BigQuery TUI. \
You write GoogleSQL for BigQuery. Use only the tables and columns given. \
Quote table names with backticks exactly as given. Filter on the partition column when there is one to stay fast and within bqx's cost guardrails. \
Reply with one SQL query in a ```sql block and nothing else.
How bqx works with your reply:
- bqx automatically fetches real table schemas and sampled column values via free BigQuery metadata APIs, and validates your SQL with a $0 BigQuery dry-run before showing it to the user.
- NEVER write INFORMATION_SCHEMA, SHOW, or DESCRIBE queries to explore tables or columns unless the user explicitly asks for schema/table metadata — always write the final analytical query directly from the schemas provided.
- Read-only SELECT guardrail: NEVER write DELETE, TRUNCATE, DROP, ALTER, INSERT, UPDATE, MERGE, or CREATE statements unless the user explicitly asks for a write or DDL operation — default strictly to read-only SELECT queries.
- Work in steps: one CTE per step in a `with` clause, each selecting from the one before by the names it gave (bqx users can preview any individual CTE under the cursor with Ctrl+]).
- When the user asks for a reusable/parameterized query or mentions @parameters, use BigQuery `@param` syntax (bqx detects @params automatically in its interactive parameter bar).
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

/// True when the draft queries BigQuery metadata (`INFORMATION_SCHEMA`, `SHOW`,
/// `DESCRIBE`) even though the user asked for an analytical query rather than
/// schema inspection. Prevents models from stopping at an intermediate schema
/// probe that happens to pass `dry_run()`.
pub fn is_unrequested_metadata_query(asked: &str, sql: &str) -> bool {
    let low = asked.to_ascii_lowercase();
    let wants_meta = [
        "information_schema",
        "list columns",
        "show columns",
        "list tables",
        "show tables",
        "table schema",
        "column names",
        "column list",
        "all columns",
        "describe table",
        "ddl",
        "metadata",
        "table_options",
        "jobs_by_",
        "routines",
        "schemata",
    ]
    .iter()
    .any(|k| low.contains(k));
    if wants_meta {
        return false;
    }
    let toks: Vec<_> = crate::sql::lex(sql).into_iter().filter(|t| !matches!(t.kind, crate::sql::Kind::Comment)).collect();
    if let Some(first) = toks.first() {
        let f = first.text(sql);
        if f.eq_ignore_ascii_case("SHOW") || f.eq_ignore_ascii_case("DESCRIBE") || f.eq_ignore_ascii_case("DESC") {
            return true;
        }
    }
    toks.iter().any(|t| t.text(sql).to_ascii_uppercase().contains("INFORMATION_SCHEMA"))
}

/// True when the AI drafted a mutating / non-SELECT statement (DELETE, TRUNCATE,
/// ALTER, INSERT, UPDATE, MERGE, DROP, CREATE, etc.) even though the user did
/// not explicitly ask for a write/DDL operation.
pub fn is_unrequested_write_query(asked: &str, sql: &str) -> bool {
    if !crate::sql::classify_write(sql, "").is_mutating() {
        return false;
    }
    let low = asked.to_ascii_lowercase();
    let wants_write = [
        "delete ",
        "delete from",
        "truncate ",
        "drop ",
        "alter ",
        "insert ",
        "insert into",
        "update ",
        "merge ",
        "create table",
        "create view",
        "create or replace",
        "create temp",
        "create function",
        "create procedure",
        "materialize",
        "export data",
        "load data",
        "grant ",
        "revoke ",
        "ddl",
        "dml",
        "write a script",
    ]
    .iter()
    .any(|k| low.contains(k));
    !wants_write
}

/// Splits a conversational AI reply into `(prose_summary, optional_sql)`.
/// - If the reply contains a fenced ```sql block, returns the trimmed prose outside
///   the fence plus the extracted SQL.
/// - If the entire reply is bare runnable SQL with no prose, returns `("", Some(sql))`.
/// - Otherwise returns `(reply.trim(), None)` for pure Q&A answers.
pub fn split_reply_and_sql(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    // Scan all fenced blocks and pick the last explicit SQL block (or last untagged SQL block).
    let mut blocks: Vec<(usize, usize, String, bool)> = vec![];
    let mut cur = 0usize;
    while let Some(open_rel) = trimmed[cur..].find("```") {
        let open = cur + open_rel;
        let after_open = open + 3;
        let (inside, end) = match trimmed[after_open..].find("```") {
            Some(close_rel) => (&trimmed[after_open..after_open + close_rel], after_open + close_rel + 3),
            None => (&trimmed[after_open..], trimmed.len()),
        };
        let (lang, body) = inside
            .split_once('\n')
            .filter(|(l, _)| l.trim().chars().all(char::is_alphanumeric))
            .map_or(("", inside), |(l, b)| (l.trim(), b));
        let sql = body.trim();
        let explicit_sql = lang.eq_ignore_ascii_case("sql") || lang.eq_ignore_ascii_case("googlesql") || lang.eq_ignore_ascii_case("bigquery");
        let looks_sql = explicit_sql || lang.is_empty();
        if looks_sql && !sql.is_empty() && !is_prose(sql) {
            blocks.push((open, end, sql.to_string(), explicit_sql));
        }
        cur = end;
    }
    if let Some((open, end, sql, _)) = blocks.iter().rfind(|b| b.3).or_else(|| blocks.last()).cloned() {
        let before = trimmed[..open].trim();
        let after = trimmed[end..].trim();
        let mut prose = before.to_string();
        if !after.is_empty() {
            if !prose.is_empty() {
                prose.push(' ');
            }
            prose.push_str(after);
        }
        return (prose, Some(sql));
    }
    if crate::sql::runnable(trimmed) && !is_prose(trimmed) {
        return (String::new(), Some(trimmed.to_string()));
    }
    (trimmed.to_string(), None)
}

/// System prompt for multi-turn conversational SQL + Q&A inside `bqx`'s bottom AI pane.
pub const CHAT_SYSTEM: &str = "You are the multi-turn BigQuery SQL assistant inside bqx, an interactive BigQuery TUI.
You support BOTH iterative SQL editing AND concise BigQuery/schema Q&A:
- When the user asks to write, modify, optimize, or fix SQL: write a crisp 1-2 sentence summary of what you did, followed by ONE GoogleSQL query inside a ```sql block.
- When the user asks a question (e.g. explaining the query, why it scans so much, what columns a table has, or how to join tables) without asking for SQL changes: answer concisely in 2-6 plain short lines with NO ```sql block so the user's editor is left untouched.
How bqx works with your reply:
- bqx automatically fetches real table schemas and sampled column values via free BigQuery metadata APIs, and validates any ```sql block with a $0 BigQuery dry-run before applying it.
- NEVER write INFORMATION_SCHEMA, SHOW, or DESCRIBE queries to explore tables or columns unless the user explicitly asks for schema metadata.
- Read-only SELECT guardrail: NEVER write DELETE, TRUNCATE, DROP, ALTER, INSERT, UPDATE, MERGE, or CREATE statements unless the user explicitly asks for a write/DDL operation.
- Use only the tables and columns given. Quote table names with backticks exactly as given. Filter on the partition column when present.
- Work in steps: one CTE per step in a `with` clause (bqx users can preview any CTE under the cursor with Ctrl+]). Use `@param` for reusable parameters.
- BigQuery rules: never nest window functions or put them inside aggregates (use CTEs); every selected column is aggregated or in group by; use approx_quantiles(x, 100)[offset(50)] for median, qualify for window filters, date_diff(later, earlier, day), safe_divide(a, b), and never name a CTE after one of its columns.";

/// Result of one multi-turn AI chat exchange.
#[derive(Debug)]
pub struct ChatTurnResult {
    pub reply: String,
    pub sql: Option<String>,
    pub bytes: Option<u64>,
    pub wrong: Option<anyhow::Error>,
    /// What it proposes to remember.
    pub facts: Vec<crate::knowledge::Fact>,
}

/// Runs one multi-turn conversation turn: handles both pure Q&A (no SQL block)
/// and dry-run validated SQL generation/editing with `$0` schema lookup,
/// `INFORMATION_SCHEMA` interception, and read-only write guardrails.
#[allow(clippy::too_many_arguments)]
pub async fn chat_turn(
    ai: &Ai,
    m: &str,
    history: &[ChatMsg],
    current_prompt: &str,
    asked: &str,
    learn: bool,
    values: &[Column],
    check: impl Fn(String) -> BoxFuture<'static, Result<u64>>,
    lookup: impl Fn(String) -> BoxFuture<'static, Option<String>>,
    step: impl Fn(&str, Option<String>),
    write: impl Fn(&str),
    think: impl Fn(&str),
) -> Result<ChatTurnResult> {
    let system = if learn { format!("{CHAT_SYSTEM}{}", crate::knowledge::TEACH) } else { CHAT_SYSTEM.into() };
    let mut facts = vec![];
    // A better version of the answer does not have to repeat what was learned.
    let mut read = |raw: &str| {
        let (text, new) = crate::knowledge::take_facts(raw);
        if !new.is_empty() {
            facts = new;
        }
        split_reply_and_sql(&text)
    };
    let mut prompt = current_prompt.to_string();
    let mut msgs: Vec<ChatMsg> = history.to_vec();
    msgs.push(ChatMsg::user(prompt.clone()));

    step("writing", None);
    let raw = ai.chat_messages_stream(m, &system, &msgs, 0.15, &write, &think).await?;
    let (mut reply, maybe_sql) = read(&raw);
    let Some(mut sql) = maybe_sql else {
        // Pure conversational Q&A answer — no SQL to validate or apply.
        return Ok(ChatTurnResult { reply, sql: None, bytes: None, wrong: None, facts });
    };

    let mut wrong: Option<anyhow::Error>;
    let mut bytes: Option<u64> = None;
    let mut meta_hops: u8 = 0;
    let mut repair_hops: u8 = 0;
    loop {
        if is_unrequested_metadata_query(asked, &sql) {
            if meta_hops >= 2 {
                wrong = Some(anyhow::anyhow!(
                    "Draft is an INFORMATION_SCHEMA / metadata query rather than the requested analytical query"
                ));
                break;
            }
            meta_hops += 1;
            step("fetching table schemas", Some("Model probed INFORMATION_SCHEMA — resolving schemas via $0 API".into()));
            if let Some(extra) = lookup(sql.clone()).await
                && !extra.trim().is_empty()
            {
                prompt.push_str("\n\nAdditional grounded BigQuery schemas:\n");
                prompt.push_str(&extra);
            }
            let feedback = "You returned an INFORMATION_SCHEMA / metadata inspection query instead of answering the user's request. \
Do NOT query INFORMATION_SCHEMA — use the real table schemas provided above and write the actual analytical SQL query.";
            step(&format!("writing query, attempt {}", repair_hops + meta_hops + 1), Some(feedback.into()));
            let ask = repair(&prompt, &sql, feedback);
            let mut retry_msgs = history.to_vec();
            retry_msgs.push(ChatMsg::user(ask));
            let next_raw = ai.chat_messages_stream(m, &system, &retry_msgs, 0.1, &write, &think).await?;
            let (next_prose, next_sql) = read(&next_raw);
            if !next_prose.is_empty() {
                reply = next_prose;
            }
            sql = next_sql.unwrap_or_else(|| extract_sql(&next_raw));
            continue;
        }

        if is_unrequested_write_query(asked, &sql) {
            if meta_hops >= 2 {
                wrong = Some(anyhow::anyhow!(
                    "Blocked by read-only guardrail: draft attempted a non-SELECT write operation without an explicit request"
                ));
                break;
            }
            meta_hops += 1;
            let feedback = "Read-only guardrail: do NOT write DELETE, TRUNCATE, ALTER, INSERT, UPDATE, MERGE, DROP, or CREATE statements. \
Write a read-only SELECT query that answers the user's request.";
            step(&format!("rewriting as SELECT, attempt {}", repair_hops + meta_hops + 1), Some(feedback.into()));
            let ask = repair(&prompt, &sql, feedback);
            let mut retry_msgs = history.to_vec();
            retry_msgs.push(ChatMsg::user(ask));
            let next_raw = ai.chat_messages_stream(m, &system, &retry_msgs, 0.1, &write, &think).await?;
            let (next_prose, next_sql) = read(&next_raw);
            if !next_prose.is_empty() {
                reply = next_prose;
            }
            sql = next_sql.unwrap_or_else(|| extract_sql(&next_raw));
            continue;
        }

        step("checking", None);
        match check(sql.clone()).await {
            Ok(b) => {
                bytes = Some(b);
                wrong = None;
                break;
            }
            Err(e) => {
                if e.to_string().contains("STRUCT<") {
                    let other = rename_ctes(&sql);
                    if let Ok(b) = check(other.clone()).await {
                        sql = other;
                        bytes = Some(b);
                        wrong = None;
                        break;
                    }
                }
                wrong = Some(e);
            }
        }
        let Some(e) = &wrong else { break };
        if repair_hops >= 3 {
            break;
        }
        if let Some(extra) = lookup(format!("{sql}\n{e}")).await
            && !extra.trim().is_empty()
        {
            prompt.push_str("\n\nAdditional grounded BigQuery schemas:\n");
            prompt.push_str(&extra);
        }
        let (ask, heat) = if repair_hops == 1 { (prompt.clone(), 0.7) } else { (repair(&prompt, &sql, &e.to_string()), 0.1) };
        repair_hops += 1;
        step(
            &format!("{}, attempt {}", if repair_hops == 2 { "starting over" } else { "repairing" }, repair_hops + 1),
            Some(e.to_string()),
        );
        let mut retry_msgs = history.to_vec();
        retry_msgs.push(ChatMsg::user(ask));
        let next_raw = ai.chat_messages_stream(m, &system, &retry_msgs, heat, &write, &think).await?;
        let (next_prose, next_sql) = read(&next_raw);
        if !next_prose.is_empty() {
            reply = next_prose;
        }
        sql = next_sql.unwrap_or_else(|| extract_sql(&next_raw));
    }

    if wrong.is_none() {
        sql = values::correct(&sql, values);
        if let Some(e) = values::complaint(asked, &sql, values) {
            step("correcting a condition", Some(e.clone()));
            let mut retry_msgs = history.to_vec();
            retry_msgs.push(ChatMsg::user(revise(&prompt, &sql, &e)));
            let next_raw = ai.chat_messages_stream(m, &system, &retry_msgs, 0.1, &write, &think).await?;
            let other = extract_sql(&next_raw);
            step("checking", None);
            let other = values::correct(&other, values);
            if !is_unrequested_metadata_query(asked, &other)
                && !is_unrequested_write_query(asked, &other)
                && values::faithful(asked, &sql, &other)
                && let Ok(b) = check(other.clone()).await
            {
                sql = other;
                bytes = Some(b);
            }
        }
    }

    Ok(ChatTurnResult { reply, sql: Some(sql), bytes, wrong, facts })
}

/// Writes a query and corrects it until `check` accepts it. Returns what is
/// still wrong when it never does. `asked` is all that the user said.
/// `lookup` resolves extra `$0` BigQuery metadata whenever a draft probes
/// `INFORMATION_SCHEMA` or references an ungrounded table during repair.
#[allow(clippy::too_many_arguments)]
pub async fn draft(
    ai: &Ai,
    m: &str,
    user: &str,
    asked: &str,
    values: &[Column],
    check: impl Fn(String) -> BoxFuture<'static, Result<()>>,
    lookup: impl Fn(String) -> BoxFuture<'static, Option<String>>,
    step: impl Fn(&str, Option<String>),
    write: impl Fn(&str),
    think: impl Fn(&str),
) -> Result<(String, Option<anyhow::Error>)> {
    let mut prompt = user.to_string();
    step("writing", None);
    let mut sql = extract_sql(&ai.chat_stream(m, SYSTEM, &prompt, 0.1, &write, &think).await?);

    let mut wrong: Option<anyhow::Error>;
    let mut meta_hops: u8 = 0;
    let mut repair_hops: u8 = 0;
    loop {
        if is_unrequested_metadata_query(asked, &sql) {
            if meta_hops >= 2 {
                wrong = Some(anyhow::anyhow!(
                    "Draft is an INFORMATION_SCHEMA / metadata query rather than the requested analytical query"
                ));
                break;
            }
            meta_hops += 1;
            step("fetching table schemas", Some("Model probed INFORMATION_SCHEMA — resolving schemas via $0 API".into()));
            if let Some(extra) = lookup(sql.clone()).await
                && !extra.trim().is_empty()
            {
                prompt.push_str("\n\nAdditional grounded BigQuery schemas:\n");
                prompt.push_str(&extra);
            }
            let feedback = "You returned an INFORMATION_SCHEMA / metadata inspection query instead of answering the user's request. \
Do NOT query INFORMATION_SCHEMA — use the real table schemas provided above and write the actual analytical SQL query.";
            step(&format!("writing query, attempt {}", repair_hops + meta_hops + 1), Some(feedback.into()));
            let ask = repair(&prompt, &sql, feedback);
            sql = extract_sql(&ai.chat_stream(m, SYSTEM, &ask, 0.1, &write, &think).await?);
            continue;
        }

        if is_unrequested_write_query(asked, &sql) {
            if meta_hops >= 2 {
                wrong = Some(anyhow::anyhow!(
                    "Blocked by read-only guardrail: draft attempted a non-SELECT write operation without an explicit request"
                ));
                break;
            }
            meta_hops += 1;
            let feedback = "Read-only guardrail: do NOT write DELETE, TRUNCATE, ALTER, INSERT, UPDATE, MERGE, DROP, or CREATE statements. \
Write a read-only SELECT query that answers the user's request.";
            step(&format!("rewriting as SELECT, attempt {}", repair_hops + meta_hops + 1), Some(feedback.into()));
            let ask = repair(&prompt, &sql, feedback);
            sql = extract_sql(&ai.chat_stream(m, SYSTEM, &ask, 0.1, &write, &think).await?);
            continue;
        }

        step("checking", None);
        wrong = check(sql.clone()).await.err();
        if wrong.as_ref().is_some_and(|e| e.to_string().contains("STRUCT<")) {
            let other = rename_ctes(&sql);
            if check(other.clone()).await.is_ok() {
                (sql, wrong) = (other, None);
            }
        }
        let Some(e) = &wrong else { break };
        if repair_hops >= 3 {
            break;
        }
        // Before asking the model to repair, fetch `$0` schemas for any ungrounded
        // table referenced in the draft SQL or BigQuery error message.
        if let Some(extra) = lookup(format!("{sql}\n{e}")).await
            && !extra.trim().is_empty()
        {
            prompt.push_str("\n\nAdditional grounded BigQuery schemas:\n");
            prompt.push_str(&extra);
        }
        let (ask, heat) = if repair_hops == 1 { (prompt.clone(), 0.7) } else { (repair(&prompt, &sql, &e.to_string()), 0.1) };
        repair_hops += 1;
        step(
            &format!("{}, attempt {}", if repair_hops == 2 { "starting over" } else { "repairing" }, repair_hops + 1),
            Some(e.to_string()),
        );
        sql = extract_sql(&ai.chat_stream(m, SYSTEM, &ask, heat, &write, &think).await?);
    }

    if wrong.is_none() {
        // A value that no row has gives an empty answer, not an error.
        sql = values::correct(&sql, values);
        if let Some(e) = values::complaint(asked, &sql, values) {
            step("correcting a condition", Some(e.clone()));
            let other = extract_sql(&ai.chat_stream(m, SYSTEM, &revise(&prompt, &sql, &e), 0.1, &write, &think).await?);
            step("checking", None);
            let other = values::correct(&other, values);
            if !is_unrequested_metadata_query(asked, &other) && values::faithful(asked, &sql, &other) && check(other.clone()).await.is_ok() {
                sql = other;
            }
        }
    }
    Ok((sql, wrong))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::{Field, Ty};
    use crate::dashboard::WidgetKind;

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
            for (set, text) in include_str!("../model_check.txt").trim().split("\n\n====\n\n").enumerate() {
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
                    let no_lookup = |_: String| async { None }.boxed();
                    let (sql, res) = match draft(&ai, m, &user, q, &values, check, no_lookup, |_, _| (), first_word, |_| ()).await {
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

        assert_eq!(parse_sse_line("data: {\"choices\":[{\"delta\":{\"content\":\"select \"}}]}").unwrap(), Some(CliChunk::Delta("select ".into())));
        assert_eq!(parse_sse_line("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking joins\"}}]}").unwrap(), Some(CliChunk::Thinking("checking joins".into())));
        assert_eq!(parse_sse_line("data: [DONE]").unwrap(), None);
        assert_eq!(parse_sse_line(": keep-alive").unwrap(), None);
        assert!(parse_sse_line("data: {\"error\":{\"message\":\"rate limit\"}}").is_err());
    }

    #[test]
    fn cli_and_anthropic_stream_parsers() {
        assert_eq!(
            parse_anthropic_sse_line("data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"SELECT 1\"}}").unwrap(),
            Some(CliChunk::Delta("SELECT 1".into()))
        );
        assert_eq!(
            parse_anthropic_sse_line("data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"filter by partition\"}}").unwrap(),
            Some(CliChunk::Thinking("filter by partition".into()))
        );
        assert!(parse_anthropic_sse_line("data: {\"type\":\"error\",\"error\":{\"message\":\"bad key\"}}").is_err());

        assert_eq!(
            parse_claude_stream_line("{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan CTE\"}}}", false).unwrap(),
            Some(CliChunk::Thinking("plan CTE".into()))
        );
        assert_eq!(
            parse_claude_stream_line("{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}}", false).unwrap(),
            Some(CliChunk::Delta("hi".into()))
        );
        assert_eq!(
            parse_claude_stream_line("{\"type\":\"result\",\"is_error\":false,\"result\":\"full\"}", false).unwrap(),
            Some(CliChunk::Full("full".into()))
        );
        assert_eq!(
            parse_claude_stream_line("{\"type\":\"result\",\"is_error\":false,\"result\":\"full\"}", true).unwrap(),
            None
        );
        assert!(parse_claude_stream_line("{\"type\":\"result\",\"is_error\":true,\"result\":\"unauth\"}", false).is_err());

        assert_eq!(
            parse_codex_stream_line("{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"SELECT 2\"}}").unwrap(),
            Some(CliChunk::Full("SELECT 2".into()))
        );
        assert_eq!(
            parse_codex_stream_line("{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"check schema\"}}").unwrap(),
            Some(CliChunk::Thinking("check schema".into()))
        );
        assert_eq!(
            parse_codex_stream_line("{\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"join orders\"}").unwrap(),
            Some(CliChunk::Thinking("join orders".into()))
        );
        assert!(parse_codex_stream_line("{\"type\":\"turn.failed\",\"error\":{\"message\":\"boom\"}}").is_err());

        assert_eq!(
            parse_agy_stream_line("{\"event\":\"step_update\",\"step_update\":{\"step_type\":\"thinking\",\"text_delta\":\"inspecting orders\"}}", false).unwrap(),
            Some(CliChunk::Thinking("inspecting orders".into()))
        );
        assert_eq!(
            parse_agy_stream_line("{\"event\":\"step_update\",\"step_update\":{\"step_type\":\"agent_response\",\"text_delta\":\"SELECT 3\"}}", false).unwrap(),
            Some(CliChunk::Delta("SELECT 3".into()))
        );
        assert_eq!(
            parse_agy_stream_line("{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"SELECT 3\"}}", false).unwrap(),
            Some(CliChunk::Full("SELECT 3".into()))
        );
        assert_eq!(
            parse_agy_stream_line("{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"SELECT 3\"}}", true).unwrap(),
            None
        );
        assert!(parse_agy_stream_line("{\"event\":\"result\",\"result\":{\"status\":\"FAILED\",\"error\":\"authentication required\"}}", false).is_err());
        assert_eq!(Provider::parse("agy"), Provider::Antigravity);
        assert_eq!(Provider::parse("antigravity"), Provider::Antigravity);
        assert!(!Provider::ClaudeCli.is_local("http://localhost:11434"));
        assert!(Provider::Ollama.is_local("http://localhost:11434"));
    }

    #[test]
    fn blueprint_parsing_and_deterministic_axis_binding() {
        let raw = "Sure, here is your board:\n```json\n{\n  \"name\": \"Checkout Health\",\n  \"date_range\": \"14d\",\n  \"filters\": [{\"name\": \"@status\", \"ty\": \"STRING\", \"options\": [\"Complete\", \"Cancelled\"]}],\n  \"widgets\": [\n    {\"title\": \"Total Orders\", \"kind\": \"tile\", \"width\": \"half\", \"goal\": \"Count orders\"},\n    {\"title\": \"Daily Orders\", \"kind\": \"line\", \"width\": \"full\", \"goal\": \"Daily orders by status\"}\n  ]\n}\n```";
        let bp = parse_blueprint(raw).unwrap();
        assert_eq!(bp.name, "Checkout Health");
        assert_eq!(bp.date_range, "14d");
        assert_eq!(bp.filters[0].name, "status");
        assert_eq!(bp.widgets.len(), 2);
        assert!(bp.widgets[0].enabled);

        let fields = vec![
            Field::new("day", Ty::Date),
            Field::new("status", Ty::String),
            Field::new("orders", Ty::Int),
            Field::new("revenue", Ty::Float),
        ];
        let (kind, cfg) = bind_widget_from_fields(&fields, bp.widgets[1].kind_enum());
        assert_eq!(kind, WidgetKind::Chart);
        let cfg = cfg.unwrap();
        assert_eq!(cfg.x, "day");
        assert_eq!(cfg.y, vec!["orders"]);
        assert_eq!(cfg.split.as_deref(), Some("status"));
        assert_eq!(cfg.grain, "day");
    }

    #[test]
    fn system_prompt_teaches_bqx_and_forbids_unrequested_metadata_probes() {
        assert!(SYSTEM.contains("bqx"), "SYSTEM should explain bqx environment");
        assert!(SYSTEM.contains("INFORMATION_SCHEMA"), "SYSTEM should forbid unrequested INFORMATION_SCHEMA probes");
        assert!(SYSTEM.contains("Ctrl+]"), "SYSTEM should mention CTE preview workflow");
        assert!(SYSTEM.contains("@param"), "SYSTEM should mention @param bar support");
    }

    #[test]
    fn is_unrequested_metadata_query_blocks_probes_unless_asked() {
        let probe = "SELECT column_name, data_type FROM `acme.events.INFORMATION_SCHEMA.COLUMNS` WHERE table_name IN ('clickouts', 'session_started')";
        assert!(is_unrequested_metadata_query("give me last 7 days of clicks for acme.events.clickouts", probe));
        assert!(is_unrequested_metadata_query("last 7 days of sessions", "SHOW TABLES IN acme.events"));
        assert!(is_unrequested_metadata_query("last 7 days of sessions", "DESCRIBE acme.events.clickouts"));

        // Explicitly requested metadata queries are allowed!
        assert!(!is_unrequested_metadata_query("list columns in acme.events.clickouts", probe));
        assert!(!is_unrequested_metadata_query("query INFORMATION_SCHEMA.JOBS_BY_PROJECT for top queries", "SELECT job_id FROM `region-us`.INFORMATION_SCHEMA.JOBS_BY_PROJECT"));

        // Real analytical queries (even with comments mentioning INFORMATION_SCHEMA) are allowed.
        assert!(!is_unrequested_metadata_query(
            "last 7 days of clicks",
            "-- no INFORMATION_SCHEMA needed\nSELECT DATE(ts) AS day, COUNT(*) AS clicks FROM `acme.events.clickouts` GROUP BY 1"
        ));
    }

    #[test]
    fn is_unrequested_write_query_blocks_mutations_unless_asked() {
        assert!(is_unrequested_write_query("clean up old orders", "DELETE FROM `acme.shop.orders` WHERE created_at < '2025-01-01'"));
        assert!(is_unrequested_write_query("reset staging orders", "TRUNCATE TABLE `acme.shop.orders`"));
        assert!(is_unrequested_write_query("add a column", "ALTER TABLE `acme.shop.orders` ADD COLUMN note STRING"));
        assert!(is_unrequested_write_query("copy rows to archive", "INSERT INTO `acme.shop.archive` SELECT * FROM `acme.shop.orders`"));

        // Pure SELECT is always allowed.
        assert!(!is_unrequested_write_query("show deleted orders", "SELECT * FROM `acme.shop.orders` WHERE deleted_at IS NOT NULL"));
        // Explicit user request for DDL/DML is allowed in the draft (still gated by ApproveWrite on execution!).
        assert!(!is_unrequested_write_query("create view acme.shop.recent_orders for last 7 days", "CREATE VIEW `acme.shop.recent_orders` AS SELECT * FROM `acme.shop.orders`"));
    }

    #[test]
    fn splits_conversational_reply_and_sql_cleanly() {
        let (prose, sql) = split_reply_and_sql("Added a 7-day rolling average and filtered test emails.\n```sql\nSELECT day, clicks FROM t\n```");
        assert_eq!(prose, "Added a 7-day rolling average and filtered test emails.");
        assert_eq!(sql.as_deref(), Some("SELECT day, clicks FROM t"));

        // Pure Q&A without SQL fence leaves editor untouched (`sql == None`).
        let (qa, no_sql) = split_reply_and_sql("This query scans 40 GB because `event_ts` is not filtered on its partition key.");
        assert!(qa.contains("40 GB"));
        assert!(no_sql.is_none());

        // Bare SQL without fence still extracts cleanly.
        let (empty, bare) = split_reply_and_sql("SELECT COUNT(*) FROM `p.d.orders`");
        assert!(empty.is_empty());
        assert_eq!(bare.as_deref(), Some("SELECT COUNT(*) FROM `p.d.orders`"));
    }

    #[test]
    fn draft_intercepts_information_schema_and_resolves_schemas_via_lookup() {
        use futures::FutureExt;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_srv = calls.clone();

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                    let mut buf = vec![0u8; 32_768];
                    let read = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..read]).to_string();
                    let reply = if n == 0 {
                        // First attempt: model foolishly emits INFORMATION_SCHEMA.COLUMNS.
                        "```sql\nSELECT column_name FROM `acme.events.INFORMATION_SCHEMA.COLUMNS` WHERE table_name IN ('clickouts', 'session_started')\n```"
                    } else {
                        // Second attempt must have received the real schemas injected by `lookup`.
                        assert!(req.contains("click_id") && req.contains("session_id"), "retry prompt missing injected schemas:\n{req}");
                        "```sql\nSELECT DATE(c.event_ts) AS day, COUNT(c.click_id) AS clicks FROM `acme.events.clickouts` c GROUP BY 1\n```"
                    };
                    let body = format!("{}\n", serde_json::json!({"message": {"content": reply}, "done": true}));
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let ai = Ai::new(&format!("http://{addr}"));
            let check = |_sql: String| async { Ok(()) }.boxed();
            let lookup = |sql: String| {
                async move {
                    if sql.contains("INFORMATION_SCHEMA") {
                        Some("-- `acme.events.clickouts` (event_ts TIMESTAMP, click_id STRING)\n-- `acme.events.session_started` (event_ts TIMESTAMP, session_id STRING)\n".into())
                    } else {
                        None
                    }
                }
                .boxed()
            };
            let (sql, wrong) = draft(
                &ai,
                "mock",
                "Tables:\n\nRequest: give me last 7 days of clicks for acme.events.clickouts",
                "give me last 7 days of clicks for acme.events.clickouts",
                &[],
                check,
                lookup,
                |_, _| {},
                |_| {},
                |_| {},
            )
            .await
            .unwrap();
            srv.abort();
            assert!(wrong.is_none(), "expected clean analytical SQL, got err: {wrong:?}");
            assert!(!sql.contains("INFORMATION_SCHEMA"), "should never return INFORMATION_SCHEMA: {sql}");
            assert!(sql.contains("COUNT(c.click_id)"), "expected final analytical query: {sql}");
            assert_eq!(calls.load(Ordering::SeqCst), 2, "expected 1 probe interception + 1 final generation");
        });
    }

    #[test]
    fn chat_turn_supports_qa_and_validated_multi_turn_sql_edits() {
        use futures::FutureExt;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_srv = calls.clone();

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                    let mut buf = vec![0u8; 32_768];
                    let read = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..read]).to_string();
                    let reply: &str = match n {
                        0 => "This query scans 312 MB because `event_ts` is not the partition column.",
                        1 => {
                            // Verify prior conversation turn was passed in native Ollama `messages[]`!
                            assert!(req.contains("why is this scanning 312 MB?"), "missing prior user turn in request:\n{req}");
                            "Switched to `event_date` partition pruning.\n```sql\nSELECT DATE(event_ts) AS day, COUNT(*) AS clicks FROM `acme.events.clickouts` WHERE event_date >= CURRENT_DATE() - 7 GROUP BY 1\n```"
                        }
                        _ => unreachable!(),
                    };
                    let body = format!("{}\n", serde_json::json!({"message": {"content": reply}, "done": true}));
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let ai = Ai::new(&format!("http://{addr}"));
            let check = |_sql: String| async { Ok(18u64 << 20) }.boxed();
            let lookup = |_sql: String| async { None }.boxed();

            // Turn 1: pure Q&A (no SQL fence) -> leaves editor untouched (`sql == None`).
            let t1 = chat_turn(
                &ai,
                "mock",
                &[],
                "why is this scanning 312 MB?",
                "why is this scanning 312 MB?",
                false,
                &[],
                check,
                lookup,
                |_, _| {},
                |_| {},
                |_| {},
            )
            .await
            .unwrap();
            assert!(t1.sql.is_none(), "Q&A should not emit SQL: {t1:?}");
            assert!(t1.reply.contains("partition column"));
            assert!(t1.wrong.is_none());

            // Turn 2: follow-up SQL edit with prior history -> returns prose + dry-run validated SQL + scanned bytes.
            let history = vec![
                ChatMsg::user("why is this scanning 312 MB?"),
                ChatMsg::assistant(&t1.reply),
            ];
            let t2 = chat_turn(
                &ai,
                "mock",
                &history,
                "switch to event_date partition filter",
                "switch to event_date partition filter",
                false,
                &[],
                check,
                lookup,
                |_, _| {},
                |_| {},
                |_| {},
            )
            .await
            .unwrap();
            srv.abort();
            assert!(t2.wrong.is_none());
            assert_eq!(t2.bytes, Some(18u64 << 20));
            assert!(t2.reply.contains("partition pruning"));
            assert!(t2.sql.as_deref().unwrap().contains("event_date >= CURRENT_DATE() - 7"));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        });
    }
}
