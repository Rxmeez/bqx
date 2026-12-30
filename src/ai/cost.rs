//! What an answer cost: tokens as each provider reports them, and dollars at
//! the price of the Claude API. The Claude CLI says that price itself, also on
//! a subscription, where nothing is billed by the answer.
use super::Provider;
use crate::util;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spent {
    /// Everything the model read, from its cache or not.
    pub read: u64,
    pub written: u64,
    pub usd: f64,
    /// Some of it has no price we know, so `usd` is not all.
    pub unpriced: bool,
}

impl Spent {
    pub fn add(&mut self, o: Self) {
        self.read += o.read;
        self.written += o.written;
        self.usd += o.usd;
        self.unpriced |= o.unpriced;
    }

    pub fn is_empty(&self) -> bool {
        self.read + self.written == 0
    }

    /// `18k tokens · $0.021`, without dollars where there is no price.
    pub fn label(&self) -> String {
        let tokens = format!("{} tokens", util::short_count(self.read + self.written));
        if self.usd > 0.0 { format!("{tokens} · {}", self.price()) } else { tokens }
    }

    /// The dollars, marked when they are not all.
    pub fn price(&self) -> String {
        format!("{}{}", util::usd(self.usd), if self.unpriced { "+" } else { "" })
    }
}

/// Dollars for a million tokens read, written, and read from the cache.
/// Writing to the cache costs a quarter more than reading.
const PRICES: &[(&str, f64, f64, f64)] = &[
    ("claude-fable-5-2", 8.0, 40.0, 0.2),
    ("claude-fable-5-1", 10.0, 50.0, 0.25),
    ("claude-fable-5", 10.0, 50.0, 1.0),
    ("claude-opus-5-6", 4.0, 20.0, 0.2),
    ("claude-opus-5-5", 4.0, 20.0, 0.2),
    ("claude-opus-5", 5.0, 25.0, 0.5),
    ("claude-opus-4-8", 5.0, 25.0, 0.5),
    ("claude-opus-4-7", 5.0, 25.0, 0.5),
    ("claude-opus-4-6", 5.0, 25.0, 0.5),
    ("claude-sonnet-5-6", 2.0, 10.0, 0.1),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.1),
    ("claude-sonnet-5", 2.0, 10.0, 0.2),
    ("claude-sonnet-4-6", 3.0, 15.0, 0.3),
    ("claude-haiku-5-5", 0.1, 0.5, 0.01),
    ("claude-haiku-4-5", 1.0, 5.0, 0.1),
];

fn price(model: &str) -> Option<(f64, f64, f64)> {
    PRICES.iter().find(|p| p.0 == model).map(|p| (p.1, p.2, p.3))
}

/// What a line of a provider's answer says about its cost.
pub fn read(p: Provider, model: &str, line: &str) -> Option<Spent> {
    // Most lines are a piece of text; reading each of them twice is a waste.
    if !line.contains("usage\"") && !line.contains("eval_count\"") {
        return None;
    }
    let v: Value = serde_json::from_str(line.trim().trim_start_matches("data:")).ok()?;
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let cache = |u: &Value| (n(&u["cache_read_input_tokens"]), n(&u["cache_creation_input_tokens"]));
    let s = match p {
        Provider::Ollama => Spent { read: n(&v["prompt_eval_count"]), written: n(&v["eval_count"]), ..Default::default() },
        Provider::ClaudeCli if v["type"] == "result" => {
            let (u, usd) = (&v["usage"], v["total_cost_usd"].as_f64());
            let (hit, new) = cache(u);
            Spent { read: n(&u["input_tokens"]) + hit + new, written: n(&u["output_tokens"]), usd: usd.unwrap_or(0.0), unpriced: usd.is_none() }
        }
        Provider::CodexCli if v["type"] == "turn.completed" => {
            Spent { read: n(&v["usage"]["input_tokens"]), written: n(&v["usage"]["output_tokens"]), unpriced: true, ..Default::default() }
        }
        // The first message counts what was read, the last one what was written.
        Provider::Anthropic if v["type"] == "message_start" => {
            let u = &v["message"]["usage"];
            let ((hit, new), plain) = (cache(u), n(&u["input_tokens"]));
            let read = plain + hit + new;
            // The one model that costs more when a prompt is long.
            let long = if model == "claude-haiku-5-5" && read > 100_000 { 5.0 } else { 1.0 };
            let usd = price(model).map(|(r, _, c)| (plain as f64 * r + new as f64 * r * 1.25 + hit as f64 * c) * long / 1e6);
            Spent { read, written: 0, usd: usd.unwrap_or(0.0), unpriced: usd.is_none() }
        }
        Provider::Anthropic if v["type"] == "message_delta" => {
            let written = n(&v["usage"]["output_tokens"]);
            Spent { read: 0, written, usd: price(model).map_or(0.0, |p| written as f64 * p.1 / 1e6), unpriced: price(model).is_none() }
        }
        Provider::OpenAi if v["usage"].is_object() => {
            Spent { read: n(&v["usage"]["prompt_tokens"]), written: n(&v["usage"]["completion_tokens"]), unpriced: true, ..Default::default() }
        }
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_each_provider_says_about_its_cost() {
        let claude = r#"{"type":"result","total_cost_usd":0.0032,"usage":{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":900,"output_tokens":50}}"#;
        let s = read(Provider::ClaudeCli, "haiku", claude).unwrap();
        assert_eq!(s, Spent { read: 1002, written: 50, usd: 0.0032, unpriced: false });
        assert_eq!(s.label(), "1,052 tokens · $0.003");
        // Without a price there must be none on screen, least of all $0.
        let s = read(Provider::CodexCli, "", r#"{"type":"turn.completed","usage":{"input_tokens":11861,"cached_input_tokens":9088,"output_tokens":5}}"#).unwrap();
        assert!(s.unpriced && !s.label().contains('$'), "{}", s.label());
        assert!(read(Provider::ClaudeCli, "haiku", r#"{"type":"assistant","message":{"usage":{"input_tokens":2}}}"#).is_none(), "counted once, at the end");
    }

    #[test]
    fn the_api_is_priced_by_its_list() {
        let mut s = read(Provider::Anthropic, "claude-opus-5-6", r#"data: {"type":"message_start","message":{"usage":{"input_tokens":1000,"cache_read_input_tokens":10000,"cache_creation_input_tokens":2000,"output_tokens":1}}}"#).unwrap();
        s.add(read(Provider::Anthropic, "claude-opus-5-6", r#"data: {"type":"message_delta","usage":{"output_tokens":500}}"#).unwrap());
        assert!((s.usd - (1000.0 * 4.0 + 2000.0 * 5.0 + 10000.0 * 0.2 + 500.0 * 20.0) / 1e6).abs() < 1e-9, "{s:?}");
        let s = read(Provider::Anthropic, "claude-next", r#"data: {"type":"message_delta","usage":{"output_tokens":500}}"#).unwrap();
        assert!(s.unpriced && s.usd == 0.0);
    }
}
