//! Unified AI backend supporting local Ollama, subscription CLIs (`claude`,
//! `codex`, `gemini`), Anthropic Messages API, and OpenAI-compatible endpoints
//! (OpenAI, LM Studio, llama.cpp, vLLM). Local Ollama is the zero-config
//! default; hosted providers require an explicit session confirmation.
use crate::bq::types::{Field, Ty};
use crate::dashboard::{CardWidth, ChartCfg, DashFilter, WidgetKind};
use crate::values::{self, Column};
use anyhow::{Context, Result, bail};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Ollama,
    ClaudeCli,
    CodexCli,
    Antigravity,
    Anthropic,
    OpenAi,
}

pub const ALL_PROVIDERS: [Provider; 6] = [
    Provider::Ollama,
    Provider::ClaudeCli,
    Provider::CodexCli,
    Provider::Antigravity,
    Provider::Anthropic,
    Provider::OpenAi,
];

impl Provider {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-cli" | "claude_cli" => Self::ClaudeCli,
            "codex" | "codex-cli" | "codex_cli" => Self::CodexCli,
            "antigravity" | "agy" | "gemini" | "gemini-cli" | "gemini_cli" => Self::Antigravity,
            "anthropic" => Self::Anthropic,
            "openai" => Self::OpenAi,
            _ => Self::Ollama,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::ClaudeCli => "claude",
            Self::CodexCli => "codex",
            Self::Antigravity => "antigravity",
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama (local)",
            Self::ClaudeCli => "Claude (Claude Code CLI)",
            Self::CodexCli => "OpenAI Codex (ChatGPT CLI)",
            Self::Antigravity => "Antigravity (agy CLI)",
            Self::Anthropic => "Anthropic API",
            Self::OpenAi => "OpenAI-compatible API",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::ClaudeCli => "Claude",
            Self::CodexCli => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Ollama => "◉",
            Self::ClaudeCli | Self::Anthropic => "✺",
            Self::CodexCli | Self::OpenAi => "❂",
            Self::Antigravity => "Λ",
        }
    }

    pub fn cli_bin(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCli => Some("claude"),
            Self::CodexCli => Some("codex"),
            Self::Antigravity => Some("agy"),
            _ => None,
        }
    }

    pub fn is_local(self, url: &str) -> bool {
        match self {
            Self::Ollama | Self::OpenAi => is_local_url(url),
            Self::ClaudeCli | Self::CodexCli | Self::Antigravity | Self::Anthropic => false,
        }
    }

    pub fn supports_ghost(self) -> bool {
        matches!(self, Self::Ollama | Self::OpenAi)
    }

    pub fn default_ask_model(self) -> &'static str {
        match self {
            Self::Ollama => "qwen2.5-coder:7b",
            Self::ClaudeCli => "sonnet",
            Self::CodexCli => "default",
            Self::Antigravity => "default",
            Self::Anthropic => "claude-sonnet-4-5",
            Self::OpenAi => "gpt-4.1",
        }
    }

    pub fn curated_models(self) -> &'static [&'static str] {
        match self {
            Self::Ollama => &["qwen2.5-coder:7b", "qwen2.5-coder:14b", "qwen2.5-coder:32b"],
            Self::ClaudeCli => &["sonnet", "opus", "haiku"],
            Self::CodexCli => &["default", "gpt-5.4", "gpt-5.3-codex", "o4-mini"],
            Self::Antigravity => &["default", "gemini-4-neon", "gemini-4-helium", "gemini-4-carbon", "gemini-4-hydrogen"],
            Self::Anthropic => &["claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"],
            Self::OpenAi => &["gpt-4.1", "gpt-4o", "o4-mini"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    Max,
}

pub const ALL_EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];

impl Effort {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Self::Low,
            "high" => Self::High,
            "max" | "xhigh" => Self::Max,
            _ => Self::Medium,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Max => "Max",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DetectedProvider {
    pub provider: Provider,
    pub available: bool,
    pub detail: String,
    pub models: Vec<String>,
}

/// Pure-Rust PATH lookup so detection runs in <1ms without spawning shells.
pub fn which_bin(bin: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Probes which AI providers are ready on this machine (CLIs on PATH, API keys, local Ollama).
pub async fn detect_providers(url: &str, api_key_env: &str) -> Vec<DetectedProvider> {
    let ollama_models = Ai::configured(url, "ollama", "", "medium").models().await.ok();
    let has_env = |name: &str| !name.is_empty() && std::env::var(name).is_ok_and(|v| !v.trim().is_empty());
    let has_anthropic = has_env(if api_key_env.is_empty() { "ANTHROPIC_API_KEY" } else { api_key_env }) || has_env("ANTHROPIC_API_KEY");
    let has_openai = has_env(if api_key_env.is_empty() { "OPENAI_API_KEY" } else { api_key_env }) || has_env("OPENAI_API_KEY") || (!url.contains("11434") && !url.is_empty());

    ALL_PROVIDERS
        .into_iter()
        .map(|provider| match provider {
            Provider::Ollama => match &ollama_models {
                Some(m) => DetectedProvider { provider, available: !m.is_empty(), detail: format!("local · {} model{}", m.len(), if m.len() == 1 { "" } else { "s" }), models: m.clone() },
                None => DetectedProvider { provider, available: false, detail: "not running on localhost:11434".into(), models: vec![] },
            },
            Provider::ClaudeCli | Provider::CodexCli => {
                let bin = provider.cli_bin().unwrap_or("");
                if which_bin(bin).is_some() {
                    DetectedProvider { provider, available: true, detail: format!("{bin} CLI found · uses your login"), models: provider.curated_models().iter().map(|s| (*s).into()).collect() }
                } else {
                    DetectedProvider { provider, available: false, detail: format!("{bin} CLI not installed"), models: provider.curated_models().iter().map(|s| (*s).into()).collect() }
                }
            }
            Provider::Antigravity => {
                let models: Vec<String> = provider.curated_models().iter().map(|s| (*s).into()).collect();
                if which_bin("agy").is_some() {
                    let signed_in = StdCommand::new("agy").args(["login", "--status"]).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
                    if signed_in {
                        DetectedProvider { provider, available: true, detail: "agy CLI signed in · uses your Google account".into(), models }
                    } else {
                        DetectedProvider { provider, available: true, detail: "agy CLI found · run `agy login` if needed".into(), models }
                    }
                } else {
                    DetectedProvider { provider, available: false, detail: "agy CLI not installed (antigravity.google)".into(), models }
                }
            }
            Provider::Anthropic => DetectedProvider {
                provider,
                available: has_anthropic,
                detail: if has_anthropic { "ANTHROPIC_API_KEY ready".into() } else { "set ANTHROPIC_API_KEY".into() },
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
            Provider::OpenAi => DetectedProvider {
                provider,
                available: has_openai,
                detail: if has_openai { "API key or custom URL ready".into() } else { "set OPENAI_API_KEY or ai.url".into() },
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
        })
        .collect()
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
    effort: Effort,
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
        }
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
        let fallback = if self.url.contains("api.openai.com") { "OPENAI_API_KEY" } else { "" };
        if let Some(key) = self.resolve_key(fallback) {
            return rq.bearer_auth(key);
        }
        rq
    }

    fn openai_base(&self) -> String {
        let base = if self.url.contains("localhost:11434") && self.resolve_key("OPENAI_API_KEY").is_some() {
            "https://api.openai.com/v1"
        } else {
            self.url.as_str()
        };
        if base.ends_with("/v1") { base.to_string() } else { format!("{base}/v1") }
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
                let bin = self.provider.cli_bin().unwrap();
                if which_bin(bin).is_none() {
                    bail!("{bin} CLI not found on PATH");
                }
                Ok(self.provider.curated_models().iter().map(|s| (*s).to_string()).collect())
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
    pub async fn chat(&self, model: &str, system: &str, user: &str, temperature: f32, mut on: impl FnMut(&str)) -> Result<String> {
        match self.provider {
            Provider::Ollama => {
                let think = matches!(self.effort, Effort::High | Effort::Max);
                let body = json!({
                    "model": model, "keep_alive": "20m", "stream": true, "think": think,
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
                let m = if model.is_empty() || model == "default" { self.provider.default_ask_model() } else { model };
                let mut body = json!({
                    "model": m,
                    "stream": true,
                    "temperature": temperature,
                    "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
                });
                let ml = m.to_ascii_lowercase();
                if ml.starts_with("o1") || ml.starts_with("o3") || ml.starts_with("o4") || ml.starts_with("gpt-5") {
                    let eff = if self.effort == Effort::Max { "high" } else { self.effort.id() };
                    body["reasoning_effort"] = eff.into();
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
                        if let Some(tok) = parse_sse_line(&String::from_utf8_lossy(&line))? {
                            out.push_str(&tok);
                            on(&tok);
                        }
                    }
                }
                Ok(out)
            }
            Provider::Anthropic => {
                let key = self.resolve_key("ANTHROPIC_API_KEY").context("Missing ANTHROPIC_API_KEY environment variable")?;
                let m = if model.is_empty() || model == "default" { self.provider.default_ask_model() } else { model };
                let mut body = json!({
                    "model": m,
                    "max_tokens": if matches!(self.effort, Effort::High | Effort::Max) { 12000 } else { 4096 },
                    "stream": true,
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
                });
                match self.effort {
                    Effort::High => body["thinking"] = json!({"type": "enabled", "budget_tokens": 4096}),
                    Effort::Max => body["thinking"] = json!({"type": "enabled", "budget_tokens": 8192}),
                    _ => body["temperature"] = temperature.into(),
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
                        if let Some(tok) = parse_anthropic_sse_line(&String::from_utf8_lossy(&line))? {
                            out.push_str(&tok);
                            on(&tok);
                        }
                    }
                }
                Ok(out)
            }
            Provider::ClaudeCli => self.cli_chat(Provider::ClaudeCli, model, system, user, on).await,
            Provider::CodexCli => self.cli_chat(Provider::CodexCli, model, system, user, on).await,
            Provider::Antigravity => self.cli_chat(Provider::Antigravity, model, system, user, on).await,
        }
    }

    async fn cli_chat(&self, kind: Provider, model: &str, system: &str, user: &str, mut on: impl FnMut(&str)) -> Result<String> {
        let bin = kind.cli_bin().context("Not a CLI provider")?;
        let use_model = (!model.is_empty() && model != "default" && !model.contains(':')).then(|| model.to_string());
        let (args, stdin_payload): (Vec<String>, String) = match kind {
            Provider::ClaudeCli => {
                let mut a = vec![
                    "-p".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                    "--verbose".into(),
                    "--include-partial-messages".into(),
                    "--no-session-persistence".into(),
                    "--tools".into(),
                    String::new(),
                    "--effort".into(),
                    self.effort.id().into(),
                    "--system-prompt".into(),
                    system.to_string(),
                ];
                if let Some(m) = use_model {
                    a.push("--model".into());
                    a.push(m);
                }
                (a, user.to_string())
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

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<CliChunk>>();
        let bin_s = bin.to_string();
        let handle = tokio::task::spawn_blocking(move || {
            let mut child = match StdCommand::new(&bin_s)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    _ = tx.send(Err(anyhow::anyhow!("Could not start `{bin_s}`: {e}")));
                    return;
                }
            };
            if let Some(mut stdin) = child.stdin.take() {
                _ = stdin.write_all(stdin_payload.as_bytes());
            }
            let stderr = child.stderr.take();
            let err_thread = std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(mut e) = stderr {
                    let _ = std::io::Read::read_to_string(&mut e, &mut s);
                }
                s
            });
            let mut streamed = false;
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    let parsed = match kind {
                        Provider::ClaudeCli => parse_claude_stream_line(&line, streamed),
                        Provider::CodexCli => parse_codex_stream_line(&line),
                        Provider::Antigravity => parse_agy_stream_line(&line, streamed),
                        _ => Ok(None),
                    };
                    match parsed {
                        Ok(Some(chunk)) => {
                            if matches!(chunk, CliChunk::Delta(_)) {
                                streamed = true;
                            }
                            if tx.send(Ok(chunk)).is_err() {
                                let _ = child.kill();
                                let _ = child.wait();
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            _ = tx.send(Err(e));
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                    }
                }
            }
            let status = child.wait();
            let stderr_txt = err_thread.join().unwrap_or_default();
            if let Ok(st) = status
                && !st.success()
            {
                let msg = stderr_txt.trim();
                let msg = if msg.is_empty() { format!("`{bin_s}` exited with {st}") } else { format!("`{bin_s}` failed: {}", msg.lines().last().unwrap_or(msg)) };
                _ = tx.send(Err(anyhow::anyhow!(msg)));
            }
        });

        let mut out = String::new();
        while let Some(item) = rx.recv().await {
            match item? {
                CliChunk::Delta(t) => {
                    out.push_str(&t);
                    on(&t);
                }
                CliChunk::Full(t) => {
                    if out.is_empty() {
                        on(&t);
                        out = t;
                    }
                }
            }
        }
        let _ = handle.await;
        if out.trim().is_empty() {
            bail!("`{bin}` returned an empty response (check that you are signed in)");
        }
        Ok(out)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CliChunk {
    Delta(String),
    Full(String),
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

/// Parses one SSE line from Anthropic's `/v1/messages` stream.
pub fn parse_anthropic_sse_line(line: &str) -> Result<Option<String>> {
    let line = line.trim();
    let Some(data) = line.strip_prefix("data:") else { return Ok(None) };
    let data = data.trim();
    if data.is_empty() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(data).unwrap_or_default();
    if v["type"].as_str() == Some("error") {
        let msg = v["error"]["message"].as_str().unwrap_or("Anthropic stream error");
        bail!("{msg}");
    }
    if v["type"].as_str() == Some("content_block_delta")
        && let Some(t) = v["delta"]["text"].as_str()
    {
        return Ok(Some(t.to_string()));
    }
    Ok(None)
}

/// Parses one JSONL line from `claude -p --output-format stream-json --verbose --include-partial-messages`.
pub fn parse_claude_stream_line(line: &str, already_streamed: bool) -> Result<Option<CliChunk>> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    match v["type"].as_str() {
        Some("stream_event") => {
            let ev = &v["event"];
            if ev["type"].as_str() == Some("content_block_delta")
                && let Some(t) = ev["delta"]["text"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Delta(t.to_string())));
            }
        }
        Some("assistant") if !already_streamed => {
            if let Some(arr) = v["message"]["content"].as_array() {
                let text: String = arr.iter().filter_map(|c| (c["type"].as_str() == Some("text")).then(|| c["text"].as_str()).flatten()).collect();
                if !text.is_empty() {
                    return Ok(Some(CliChunk::Full(text)));
                }
            }
        }
        Some("result") => {
            if v["is_error"].as_bool() == Some(true) {
                let msg = v["result"].as_str().unwrap_or("Claude CLI returned an error");
                bail!("{msg}");
            }
            if !already_streamed
                && let Some(t) = v["result"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Full(t.to_string())));
            }
        }
        _ => {}
    }
    Ok(None)
}

/// Parses one JSONL line from `codex exec --json`.
pub fn parse_codex_stream_line(line: &str) -> Result<Option<CliChunk>> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    match v["type"].as_str() {
        Some("error") | Some("turn.failed") => {
            let msg = v["message"].as_str().or_else(|| v["error"]["message"].as_str()).unwrap_or("Codex CLI failed");
            bail!("{msg}");
        }
        Some("item.completed") => {
            let item = &v["item"];
            if matches!(item["type"].as_str(), Some("agent_message" | "message"))
                && let Some(t) = item["text"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Full(t.to_string())));
            }
        }
        Some("agent_message_delta") | Some("response.output_text.delta") => {
            if let Some(t) = v["delta"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Delta(t.to_string())));
            }
        }
        _ => {}
    }
    Ok(None)
}

/// Parses one NDJSON line from `agy -p --output-format stream-json`.
pub fn parse_agy_stream_line(line: &str, already_streamed: bool) -> Result<Option<CliChunk>> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    match v["event"].as_str() {
        Some("step_update") => {
            let su = &v["step_update"];
            if su["step_type"].as_str() == Some("agent_response")
                && let Some(t) = su["text_delta"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Delta(t.to_string())));
            }
        }
        Some("result") => {
            let res = &v["result"];
            if let Some(err) = res["error"].as_str().filter(|e| !e.is_empty()) {
                bail!("{err}");
            }
            if res["status"].as_str().is_some_and(|s| s != "SUCCESS") {
                bail!("Antigravity CLI finished with status {}", res["status"].as_str().unwrap_or("ERROR"));
            }
            if !already_streamed
                && let Some(t) = res["response"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Full(t.to_string())));
            }
        }
        _ => {}
    }
    Ok(None)
}

// ---- Phase 2: AI Mini-Dashboard Blueprint Contract ---------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blueprint {
    pub name: String,
    #[serde(default = "default_range")]
    pub date_range: String,
    #[serde(default)]
    pub filters: Vec<BlueprintFilter>,
    #[serde(default)]
    pub widgets: Vec<BlueprintWidget>,
}

fn default_range() -> String {
    "14d".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlueprintFilter {
    pub name: String,
    #[serde(default = "default_filter_ty")]
    pub ty: String,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub options: Vec<String>,
}

fn default_filter_ty() -> String {
    "STRING".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlueprintWidget {
    pub title: String,
    #[serde(default = "default_widget_kind")]
    pub kind: String,
    #[serde(default = "default_width")]
    pub width: String,
    pub goal: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_widget_kind() -> String {
    "line".into()
}

fn default_width() -> String {
    "half".into()
}

fn default_enabled() -> bool {
    true
}

impl BlueprintWidget {
    pub fn kind_enum(&self) -> (WidgetKind, bool) {
        match self.kind.trim().to_ascii_lowercase().as_str() {
            "tile" | "kpi" | "metric" => (WidgetKind::Tile, false),
            "bar" | "bars" | "barchart" => (WidgetKind::Chart, true),
            "table" | "grid" | "list" => (WidgetKind::Table, false),
            _ => (WidgetKind::Chart, false),
        }
    }

    pub fn width_enum(&self) -> CardWidth {
        if self.width.eq_ignore_ascii_case("full") { CardWidth::Full } else { CardWidth::Half }
    }

    pub fn cycle_kind(&mut self) {
        self.kind = match self.kind.trim().to_ascii_lowercase().as_str() {
            "tile" | "kpi" | "metric" => "line".into(),
            "bar" | "bars" | "barchart" => "table".into(),
            "table" | "grid" | "list" => "tile".into(),
            _ => "bar".into(),
        };
    }

    pub fn toggle_width(&mut self) {
        self.width = if self.width.eq_ignore_ascii_case("full") { "half".into() } else { "full".into() };
    }
}

pub const BLUEPRINT_SYSTEM: &str = "You design compact BigQuery monitoring mini-dashboards for bqx.
Reply with ONE valid JSON object and nothing else (no markdown explanation).
Schema:
{
  \"name\": \"Short dashboard title (2-5 words)\",
  \"date_range\": \"7d\" | \"14d\" | \"30d\" | \"90d\",
  \"filters\": [
    {\"name\": \"param_name\", \"ty\": \"STRING\", \"default\": \"\", \"options\": [\"val1\", \"val2\"]}
  ],
  \"widgets\": [
    {\"title\": \"Short card title\", \"kind\": \"tile\" | \"line\" | \"bar\" | \"table\", \"width\": \"half\" | \"full\", \"goal\": \"One concise sentence describing the exact BigQuery metric/breakdown using only the given tables & columns\"}
  ]
}
Rules:
- Plan 3 to 5 high-signal widgets: typically 1-2 headline KPI tiles (half width), 1-2 trend/breakdown charts (line or bar), and 1 detail table (full width).
- Only include 0 to 2 shared filters that actually match real categorical columns in the given tables.
- Every widget goal must be answerable solely from the given tables and columns.
- Do NOT write SQL yet — only the JSON blueprint.";

/// Extracts and validates a `Blueprint` JSON object from model output (tolerating fences/prose).
pub fn parse_blueprint(raw: &str) -> Result<Blueprint> {
    let stripped = match raw.split_once("```") {
        Some((_, rest)) => {
            let inner = rest.split_once("```").map_or(rest, |x| x.0);
            inner.split_once('\n').filter(|(l, _)| l.trim().chars().all(char::is_alphanumeric)).map_or(inner, |x| x.1)
        }
        None => raw,
    };
    let start = stripped.find('{').context("AI reply did not contain a JSON blueprint")?;
    let end = stripped.rfind('}').context("AI reply JSON blueprint was truncated")?;
    let json_str = &stripped[start..=end];
    let mut bp: Blueprint = serde_json::from_str(json_str).context("Could not parse dashboard blueprint JSON")?;
    if bp.name.trim().is_empty() {
        bp.name = "AI Mini Dashboard".into();
    }
    if !["7d", "14d", "30d", "90d", "today", "ytd"].contains(&bp.date_range.as_str()) {
        bp.date_range = "14d".into();
    }
    bp.filters.retain(|f| !f.name.trim().is_empty());
    bp.filters.truncate(3);
    for f in &mut bp.filters {
        f.name = f.name.trim().trim_start_matches('@').replace(' ', "_");
        if f.ty.trim().is_empty() {
            f.ty = "STRING".into();
        }
    }
    bp.widgets.retain(|w| !w.title.trim().is_empty() && !w.goal.trim().is_empty());
    bp.widgets.truncate(6);
    for w in &mut bp.widgets {
        w.enabled = true;
    }
    if bp.widgets.is_empty() {
        bail!("Blueprint contained no widgets");
    }
    Ok(bp)
}

/// Builds the per-widget SQL prompt enforcing bqx's shared dashboard filter parameters.
pub fn widget_sql_prompt(tables_notes: &str, value_notes: &str, date_range: &str, filters: &[DashFilter], w: &BlueprintWidget) -> String {
    let kind_hint = match w.kind_enum() {
        (WidgetKind::Tile, _) => "Output 1 row with 1-2 headline numeric columns (e.g. total value, optionally a comparison/secondary column).",
        (WidgetKind::Chart, false) => "Output a time-series or ordered X column first (DATE/TIMESTAMP), a numeric metric column, and optionally 1 low-cardinality STRING series column. Order by the X column ascending.",
        (WidgetKind::Chart, true) => "Output a category or date column first, then 1-2 numeric metric columns. Limit to top 12 categories if categorical.",
        (WidgetKind::Table, _) => "Output a clean summary table (3-6 columns, LIMIT 50) ordered by the most important metric descending.",
    };
    let mut param_rules = format!(
        "Shared dashboard parameters (always bound at runtime):\n- @start_date (DATE) and @end_date (DATE), currently covering {date_range}. Filter the main date/timestamp column using `DATE(col) BETWEEN @start_date AND @end_date` when a date/timestamp column exists."
    );
    for f in filters {
        param_rules += &format!("\n- @{} ({}): optional filter. If you use it, handle empty string with `(@{} = '' OR col = @{})`.", f.name, f.ty, f.name, f.name);
    }
    format!(
        "Tables:\n{tables_notes}{value_notes}\n{param_rules}\n\nWidget: {}\nLayout requirement: {kind_hint}\n{}Request: {}",
        w.title,
        recipes(&w.goal),
        w.goal
    )
}

/// Deterministically binds chart axes from BigQuery's free dry-run output fields.
pub fn bind_widget_from_fields(fields: &[Field], kind_hint: (WidgetKind, bool)) -> (WidgetKind, Option<ChartCfg>) {
    let (kind, bars) = kind_hint;
    if kind != WidgetKind::Chart {
        return (kind, None);
    }
    let x_idx = fields
        .iter()
        .position(|f| matches!(f.ty, Ty::Date | Ty::Timestamp | Ty::Datetime))
        .or_else(|| fields.iter().position(|f| matches!(f.ty, Ty::String) && !f.repeated))
        .unwrap_or(0);
    let num_cols: Vec<usize> = fields.iter().enumerate().filter(|(i, f)| *i != x_idx && f.ty.numeric() && !f.repeated).map(|(i, _)| i).collect();
    if num_cols.is_empty() {
        return (WidgetKind::Table, None);
    }
    let split = fields
        .iter()
        .enumerate()
        .find(|(i, f)| *i != x_idx && !num_cols.contains(i) && matches!(f.ty, Ty::String) && !f.repeated)
        .map(|(_, f)| f.name.clone());
    let x = fields.get(x_idx).map(|f| f.name.clone()).unwrap_or_default();
    let y = if split.is_some() {
        vec![fields[num_cols[0]].name.clone()]
    } else {
        num_cols.iter().take(3).map(|&i| fields[i].name.clone()).collect()
    };
    let grain = if fields.get(x_idx).is_some_and(|f| matches!(f.ty, Ty::Date | Ty::Timestamp | Ty::Datetime)) {
        "day".into()
    } else {
        "auto".into()
    };
    (
        WidgetKind::Chart,
        Some(ChartCfg {
            x,
            y,
            split,
            agg: "sum".into(),
            grain,
            bars,
        }),
    )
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

    #[test]
    fn cli_and_anthropic_stream_parsers() {
        assert_eq!(
            parse_anthropic_sse_line("data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"SELECT 1\"}}").unwrap().as_deref(),
            Some("SELECT 1")
        );
        assert!(parse_anthropic_sse_line("data: {\"type\":\"error\",\"error\":{\"message\":\"bad key\"}}").is_err());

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
        assert!(parse_codex_stream_line("{\"type\":\"turn.failed\",\"error\":{\"message\":\"boom\"}}").is_err());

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
}
