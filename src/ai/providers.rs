//! AI provider metadata, local CLI detection, reasoning effort, and SSE/NDJSON stream parsers.
use super::Ai;
use anyhow::{Result, bail};
use serde_json::Value;
use std::process::{Command as StdCommand, Output, Stdio};
use std::time::{Duration, Instant};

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

    /// Interactive terminal sign-in command for subscription CLI providers.
    pub fn login_cmd(self) -> Option<&'static [&'static str]> {
        match self {
            Self::ClaudeCli => Some(&["claude", "auth", "login"]),
            Self::CodexCli => Some(&["codex", "login"]),
            Self::Antigravity => Some(&["agy", "login"]),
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
            Self::Anthropic => "claude-sonnet-5-6",
            Self::OpenAi => "gpt-4.1",
        }
    }

    pub fn curated_models(self) -> &'static [&'static str] {
        match self {
            Self::Ollama => &["qwen2.5-coder:7b", "qwen2.5-coder:14b", "qwen2.5-coder:32b"],
            Self::ClaudeCli => &["sonnet", "opus", "haiku"],
            Self::CodexCli => &["default", "gpt-5.4", "gpt-5.3-codex", "o4-mini"],
            Self::Antigravity => &["default", "gemini-4-neon", "gemini-4-helium", "gemini-4-carbon", "gemini-4-hydrogen"],
            Self::Anthropic => &["claude-sonnet-5-6", "claude-opus-5-6", "claude-haiku-5-5"],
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderStatus {
    /// Installed / reachable AND authenticated.
    Ready,
    /// CLI is installed on PATH, but the user is not signed in yet.
    NeedsLogin,
    /// Binary not installed, server not running, or API key missing.
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct DetectedProvider {
    pub provider: Provider,
    pub status: ProviderStatus,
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

/// What a program says, or nothing when it takes so long that something is wrong.
fn ask_cli(prog: &str, args: &[&str]) -> std::io::Result<Option<Output>> {
    let mut child = StdCommand::new(prog).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let until = Instant::now() + Duration::from_secs(10);
    while child.try_wait()?.is_none() {
        if Instant::now() > until {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    child.wait_with_output().map(Some)
}

/// Truthful auth status probe for CLI providers (`agy`, `claude`, `codex`).
/// Runs with `stdin(Stdio::null())` so it can never block waiting for input.
pub fn cli_auth_status(provider: Provider) -> (ProviderStatus, String) {
    let Some(bin) = provider.cli_bin() else {
        return (ProviderStatus::Unavailable, "Not a CLI provider".into());
    };
    if which_bin(bin).is_none() {
        let hint = if provider == Provider::Antigravity {
            "agy CLI not installed (antigravity.google)".into()
        } else {
            format!("{bin} CLI not installed")
        };
        return (ProviderStatus::Unavailable, hint);
    }
    let (status, login) = match provider {
        Provider::Antigravity => (["login", "--status"], "agy login"),
        Provider::ClaudeCli => (["auth", "status"], "claude auth login"),
        _ => (["login", "status"], "codex login"),
    };
    let o = match ask_cli(bin, &status) {
        Ok(Some(o)) => o,
        Ok(None) => return (ProviderStatus::Unavailable, format!("`{bin} {}` gave no answer", status.join(" "))),
        Err(_) => return (ProviderStatus::NeedsLogin, format!("Not signed in yet · run `{login}`")),
    };
    let (ok, out, err) = (o.status.success(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    match provider {
        Provider::Antigravity => parse_agy_auth_output(ok, &out, &err),
        Provider::ClaudeCli => parse_claude_auth_output(ok, &out),
        _ => parse_codex_auth_output(ok, &out, &err),
    }
}

pub(crate) fn parse_agy_auth_output(ok: bool, stdout: &str, stderr: &str) -> (ProviderStatus, String) {
    let txt = format!("{stdout} {stderr}").to_ascii_lowercase();
    if ok && !txt.contains("not signed in") && !txt.contains("not logged in") {
        (ProviderStatus::Ready, "agy CLI signed in · Google account ready".into())
    } else {
        (ProviderStatus::NeedsLogin, "Not signed in yet · run `agy login`".into())
    }
}

pub(crate) fn parse_claude_auth_output(ok: bool, stdout: &str) -> (ProviderStatus, String) {
    if !ok {
        return (ProviderStatus::NeedsLogin, "Not signed in yet · run `claude auth login`".into());
    }
    if let Ok(v) = serde_json::from_str::<Value>(stdout) {
        if v["loggedIn"].as_bool() == Some(true) {
            let plan = v["subscriptionType"].as_str().or_else(|| v["planTier"].as_str()).unwrap_or("");
            let detail = if plan.is_empty() {
                "claude CLI signed in · ready".into()
            } else {
                format!("claude CLI signed in · {plan}")
            };
            return (ProviderStatus::Ready, detail);
        }
        return (ProviderStatus::NeedsLogin, "Not signed in yet · run `claude auth login`".into());
    }
    if stdout.to_ascii_lowercase().contains("not logged in") {
        (ProviderStatus::NeedsLogin, "Not signed in yet · run `claude auth login`".into())
    } else {
        (ProviderStatus::Ready, "claude CLI signed in · ready".into())
    }
}

pub(crate) fn parse_codex_auth_output(ok: bool, stdout: &str, stderr: &str) -> (ProviderStatus, String) {
    let txt = format!("{stdout} {stderr}").to_ascii_lowercase();
    if ok && !txt.contains("not logged in") && !txt.contains("not signed in") {
        (ProviderStatus::Ready, "codex CLI signed in · ChatGPT ready".into())
    } else {
        (ProviderStatus::NeedsLogin, "Not signed in yet · run `codex login`".into())
    }
}

/// Probes all AI providers concurrently (local Ollama, CLI login status, API keys).
pub async fn detect_providers(url: &str, api_key_env: &str) -> Vec<DetectedProvider> {
    let url_s = url.to_string();
    let ollama_fut = async { Ai::configured(&url_s, "ollama", "", "medium").models().await.ok() };
    let claude_fut = tokio::task::spawn_blocking(|| cli_auth_status(Provider::ClaudeCli));
    let codex_fut = tokio::task::spawn_blocking(|| cli_auth_status(Provider::CodexCli));
    let agy_fut = tokio::task::spawn_blocking(|| cli_auth_status(Provider::Antigravity));
    let (ollama_models, claude_res, codex_res, agy_res) = tokio::join!(ollama_fut, claude_fut, codex_fut, agy_fut);

    let claude_st = claude_res.unwrap_or((ProviderStatus::Unavailable, "check failed".into()));
    let codex_st = codex_res.unwrap_or((ProviderStatus::Unavailable, "check failed".into()));
    let agy_st = agy_res.unwrap_or((ProviderStatus::Unavailable, "check failed".into()));

    let has_env = |name: &str| !name.is_empty() && std::env::var(name).is_ok_and(|v| !v.trim().is_empty());
    let has_anthropic = has_env(if api_key_env.is_empty() { "ANTHROPIC_API_KEY" } else { api_key_env }) || has_env("ANTHROPIC_API_KEY");
    let has_openai = has_env(if api_key_env.is_empty() { "OPENAI_API_KEY" } else { api_key_env }) || has_env("OPENAI_API_KEY") || (!url.contains("11434") && !url.is_empty());

    ALL_PROVIDERS
        .into_iter()
        .map(|provider| match provider {
            Provider::Ollama => match &ollama_models {
                Some(m) if !m.is_empty() => DetectedProvider {
                    provider,
                    status: ProviderStatus::Ready,
                    detail: format!("local · {} model{}", m.len(), if m.len() == 1 { "" } else { "s" }),
                    models: m.clone(),
                },
                Some(_) => DetectedProvider {
                    provider,
                    status: ProviderStatus::Unavailable,
                    detail: "running, no models pulled (`ollama pull qwen2.5-coder:7b`)".into(),
                    models: vec![],
                },
                None => DetectedProvider {
                    provider,
                    status: ProviderStatus::Unavailable,
                    detail: "not running on localhost:11434".into(),
                    models: vec![],
                },
            },
            Provider::ClaudeCli => DetectedProvider {
                provider,
                status: claude_st.0,
                detail: claude_st.1.clone(),
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
            Provider::CodexCli => DetectedProvider {
                provider,
                status: codex_st.0,
                detail: codex_st.1.clone(),
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
            Provider::Antigravity => DetectedProvider {
                provider,
                status: agy_st.0,
                detail: agy_st.1.clone(),
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
            Provider::Anthropic => DetectedProvider {
                provider,
                status: if has_anthropic { ProviderStatus::Ready } else { ProviderStatus::Unavailable },
                detail: if has_anthropic { "ANTHROPIC_API_KEY set".into() } else { "set ANTHROPIC_API_KEY".into() },
                models: provider.curated_models().iter().map(|s| (*s).into()).collect(),
            },
            Provider::OpenAi => DetectedProvider {
                provider,
                status: if has_openai { ProviderStatus::Ready } else { ProviderStatus::Unavailable },
                detail: if has_openai { "API key or custom URL configured".into() } else { "set OPENAI_API_KEY or ai.url".into() },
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

#[derive(Debug, PartialEq, Eq)]
pub enum CliChunk {
    Delta(String),
    Thinking(String),
    Full(String),
}

/// Parses one Server-Sent Event line from an OpenAI-compatible `/v1/chat/completions` stream.
/// Extracts both answer tokens (`delta.content`) and reasoning tokens (`delta.reasoning_content` / `delta.reasoning`).
pub fn parse_sse_line(line: &str) -> Result<Option<CliChunk>> {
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
    let delta = &v["choices"][0]["delta"];
    if let Some(t) = delta["content"].as_str()
        && !t.is_empty()
    {
        return Ok(Some(CliChunk::Delta(t.to_string())));
    }
    if let Some(th) = delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str())
        && !th.is_empty()
    {
        return Ok(Some(CliChunk::Thinking(th.to_string())));
    }
    Ok(None)
}

/// Parses one SSE line from Anthropic's `/v1/messages` stream (both `text_delta` and `thinking_delta`).
pub fn parse_anthropic_sse_line(line: &str) -> Result<Option<CliChunk>> {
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
    match v["delta"]["stop_reason"].as_str() {
        Some("refusal") => bail!("Claude declined to answer this. Say it in other words, or try another model"),
        Some("max_tokens") => bail!("The answer was cut off because it became too long. Ask for less at once"),
        _ => {}
    }
    if v["type"].as_str() == Some("content_block_delta") {
        let d = &v["delta"];
        if d["type"].as_str() == Some("thinking_delta")
            && let Some(th) = d["thinking"].as_str()
            && !th.is_empty()
        {
            return Ok(Some(CliChunk::Thinking(th.to_string())));
        }
        if let Some(t) = d["text"].as_str()
            && !t.is_empty()
        {
            return Ok(Some(CliChunk::Delta(t.to_string())));
        }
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
            if ev["type"].as_str() == Some("content_block_delta") {
                let d = &ev["delta"];
                if d["type"].as_str() == Some("thinking_delta")
                    && let Some(th) = d["thinking"].as_str()
                    && !th.is_empty()
                {
                    return Ok(Some(CliChunk::Thinking(th.to_string())));
                }
                if let Some(t) = d["text"].as_str()
                    && !t.is_empty()
                {
                    return Ok(Some(CliChunk::Delta(t.to_string())));
                }
            }
        }
        Some("assistant") if !already_streamed => {
            if let Some(arr) = v["message"]["content"].as_array() {
                let text: String = arr.iter().filter_map(|c| (c["type"].as_str() == Some("text")).then(|| c["text"].as_str()).flatten()).collect();
                if !text.is_empty() {
                    return Ok(Some(CliChunk::Full(text)));
                }
                let think: String = arr.iter().filter_map(|c| (c["type"].as_str() == Some("thinking")).then(|| c["thinking"].as_str()).flatten()).collect();
                if !think.is_empty() {
                    return Ok(Some(CliChunk::Thinking(think)));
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
            match item["type"].as_str() {
                Some("agent_message" | "message") => {
                    if let Some(t) = item["text"].as_str()
                        && !t.is_empty()
                    {
                        return Ok(Some(CliChunk::Full(t.to_string())));
                    }
                }
                Some("reasoning") => {
                    if let Some(t) = item["text"]
                        .as_str()
                        .or_else(|| item["summary"].as_array().and_then(|a| a.first()).and_then(|x| x["text"].as_str()))
                        && !t.is_empty()
                    {
                        return Ok(Some(CliChunk::Thinking(t.to_string())));
                    }
                }
                _ => {}
            }
        }
        Some("agent_message_delta") | Some("response.output_text.delta") => {
            if let Some(t) = v["delta"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Delta(t.to_string())));
            }
        }
        Some("reasoning_delta") | Some("response.reasoning_summary_text.delta") | Some("response.reasoning_text.delta") => {
            if let Some(t) = v["delta"].as_str()
                && !t.is_empty()
            {
                return Ok(Some(CliChunk::Thinking(t.to_string())));
            }
        }
        _ => {}
    }
    Ok(None)
}

/// Parses one NDJSON line from `agy --input-format stream-json --output-format stream-json`.
pub fn parse_agy_stream_line(line: &str, already_streamed: bool) -> Result<Option<CliChunk>> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    match v["event"].as_str() {
        Some("step_update") => {
            let su = &v["step_update"];
            let stype = su["step_type"].as_str().unwrap_or("");
            if matches!(stype, "thinking" | "thought" | "reasoning") {
                if let Some(th) = su["thought_delta"]
                    .as_str()
                    .or_else(|| su["text_delta"].as_str())
                    .or_else(|| su["text"].as_str())
                    && !th.is_empty()
                {
                    return Ok(Some(CliChunk::Thinking(th.to_string())));
                }
            } else if let Some(th) = su["thought_delta"].as_str()
                && !th.is_empty()
            {
                return Ok(Some(CliChunk::Thinking(th.to_string())));
            } else if stype == "agent_response"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn asks_a_program() {
        let o = ask_cli("sh", &["-c", "echo in; echo no >&2; exit 3"]).unwrap().unwrap();
        assert_eq!((o.status.code(), &o.stdout[..], &o.stderr[..]), (Some(3), &b"in\n"[..], &b"no\n"[..]));
        assert!(ask_cli("bqx-no-such-program", &[]).is_err());
    }

    #[test]
    fn parses_cli_auth_outputs_truthfully() {
        assert_eq!(parse_agy_auth_output(true, "Signed in", "").0, ProviderStatus::Ready);
        assert_eq!(parse_agy_auth_output(false, "", "Error: not signed in").0, ProviderStatus::NeedsLogin);
        assert_eq!(parse_agy_auth_output(true, "Not signed in", "").0, ProviderStatus::NeedsLogin);

        let (st, det) = parse_claude_auth_output(true, r#"{"loggedIn":true,"subscriptionType":"pro"}"#);
        assert_eq!(st, ProviderStatus::Ready);
        assert!(det.contains("pro"), "{det}");
        assert_eq!(parse_claude_auth_output(true, r#"{"loggedIn":false}"#).0, ProviderStatus::NeedsLogin);
        assert_eq!(parse_claude_auth_output(false, "").0, ProviderStatus::NeedsLogin);
        assert_eq!(parse_claude_auth_output(true, "Not logged in").0, ProviderStatus::NeedsLogin);

        assert_eq!(parse_codex_auth_output(true, "Logged in using ChatGPT", "").0, ProviderStatus::Ready);
        assert_eq!(parse_codex_auth_output(true, "Not logged in", "").0, ProviderStatus::NeedsLogin);
        assert_eq!(parse_codex_auth_output(false, "", "error").0, ProviderStatus::NeedsLogin);
    }
}
