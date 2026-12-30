//! What is left of the limits of a subscription. Each CLI says so itself, for
//! nothing: no request goes to a model, and bqx never touches its credentials.
use super::Provider;
use chrono::{DateTime, Datelike, Duration as Days, Local, NaiveDate, NaiveTime, TimeZone};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Below this nothing is left: a request would be refused.
const NOTHING: f64 = 0.005;

#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// `5 hours`, `Week` or `Month`.
    pub name: String,
    /// The part that is left, from 0 to 1, when the CLI was asked.
    left: f64,
    /// When all of it comes back, in milliseconds since 1970.
    resets: Option<i64>,
}

impl Limit {
    pub fn new(name: &str, left: f64, resets: Option<i64>) -> Self {
        Self { name: name.into(), left: left.clamp(0.0, 1.0), resets }
    }

    /// What is left now. Once the limit was reset it is whole again.
    pub fn left(&self) -> f64 {
        if self.resets.is_some_and(|r| r <= now()) { 1.0 } else { self.left }
    }

    pub fn percent(&self) -> String {
        format!("{:.0}%", self.left() * 100.0)
    }

    /// `23:01`, `Sun 23:01` or `29 Jan`.
    pub fn resets(&self) -> Option<String> {
        let at = Local.timestamp_millis_opt(self.resets.filter(|r| *r > now())?).single()?;
        let today = Local::now().date_naive();
        Some(match (at.date_naive() - today).num_days() {
            0 => at.format("%H:%M").to_string(),
            1..=6 => at.format("%a %H:%M").to_string(),
            _ => at.format("%-d %b").to_string(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub limits: Vec<Limit>,
    /// A free plan: a large part of it is still little.
    pub free: bool,
    /// Credits pay for what goes beyond the limits.
    pub credits: bool,
}

impl Usage {
    /// The limit that ends first.
    pub fn tightest(&self) -> Option<&Limit> {
        self.limits.iter().min_by(|a, b| a.left().total_cmp(&b.left()))
    }

    pub fn left(&self) -> f64 {
        self.tightest().map_or(1.0, Limit::left)
    }

    pub fn is_out(&self) -> bool {
        !self.credits && self.left() <= NOTHING
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Asks the CLI of a provider. `None` for one without limits, such as an API
/// key, and for one that does not answer.
pub async fn usage(p: Provider, model: &str) -> Option<Usage> {
    let ask = async {
        match p {
            Provider::ClaudeCli => {
                let args = ["-p", "/usage", "--output-format", "json", "--no-session-persistence", "--strict-mcp-config", "--tools", "", "--setting-sources", ""];
                let v: Value = serde_json::from_slice(&said("claude", &args).await?).ok()?;
                claude(v["result"].as_str()?, model)
            }
            Provider::CodexCli => codex(&codex_limits().await?),
            Provider::Antigravity => agy(&serde_json::from_slice(&said("agy", &["usage", "--json"]).await?).ok()?, model),
            _ => None,
        }
    };
    tokio::time::timeout(Duration::from_secs(20), ask).await.ok().flatten().filter(|u| !u.limits.is_empty())
}

async fn said(bin: &str, args: &[&str]) -> Option<Vec<u8>> {
    let o = Command::new(bin).args(args).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).output().await.ok()?;
    o.status.success().then_some(o.stdout)
}

/// Codex tells its limits through the protocol its editor extensions use.
async fn codex_limits() -> Option<Value> {
    let mut child = Command::new("codex").arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn().ok()?;
    let mut to = child.stdin.take()?;
    let hello = json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "bqx", "title": "bqx", "version": env!("CARGO_PKG_VERSION")}}});
    let asks = format!("{hello}\n{}\n{}\n", json!({"method": "initialized"}), json!({"id": 2, "method": "account/rateLimits/read"}));
    to.write_all(asks.as_bytes()).await.ok()?;
    let mut lines = BufReader::new(child.stdout.take()?).lines();
    while let Some(l) = lines.next_line().await.ok()? {
        if let Ok(mut v) = serde_json::from_str::<Value>(&l)
            && v["id"] == 2
        {
            return Some(v["result"].take());
        }
    }
    None
}

fn codex(v: &Value) -> Option<Usage> {
    let r = &v["rateLimits"];
    let limit = |l: &Value| {
        let name = match l["windowDurationMins"].as_i64()? {
            10_080 => "Week".into(),
            40_000..=45_000 => "Month".into(),
            m if m % 1440 == 0 => format!("{} days", m / 1440),
            m => format!("{} hours", m / 60),
        };
        Some(Limit::new(&name, 1.0 - l["usedPercent"].as_f64()? / 100.0, l["resetsAt"].as_i64().map(|s| s * 1000)))
    };
    Some(Usage {
        limits: [&r["primary"], &r["secondary"]].into_iter().filter_map(limit).collect(),
        free: r["planType"] == "free",
        credits: r["credits"]["hasCredits"] == true || r["credits"]["unlimited"] == true,
    })
}

/// Antigravity has one pair of limits for Gemini and one for all other models.
fn agy(v: &Value, model: &str) -> Option<Usage> {
    let other = ["claude", "gpt"].iter().any(|m| model.to_lowercase().contains(m));
    let groups = v["command"]["data"]["groups"].as_array()?;
    let g = groups.iter().find(|g| g["name"].as_str().is_some_and(|n| n.starts_with("Gemini") != other))?;
    let limits = g["buckets"].as_array()?.iter().filter_map(|b| {
        let name = match b["window"].as_str()? {
            "weekly" => "Week",
            "5h" => "5 hours",
            w => w,
        };
        let resets = b["reset_time"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp_millis());
        Some(Limit::new(name, b["remaining_fraction"].as_f64()?, resets))
    });
    let mut limits: Vec<_> = limits.collect();
    limits.sort_by_key(|l| l.name == "Week");
    Some(Usage { limits, ..Usage::default() })
}

/// `Current week (all models): 17% used · day 1 of 7 · resets Jan 6, 2027 at 4am (Europe/London)`
fn claude(text: &str, model: &str) -> Option<Usage> {
    let limits = text.lines().filter_map(|l| {
        let (what, rest) = l.strip_prefix("Current ")?.split_once(": ")?;
        let name = match what.split_once(" (") {
            None if what == "session" => "5 hours",
            Some(("week", which)) if which.starts_with("all") => "Week",
            // The limit of one model matters to those who use it.
            Some(("week", which)) if model.contains(&which.split([' ', ')']).next()?.to_lowercase()) => "Week",
            _ => return None,
        };
        let used: f64 = rest.split_once("% used")?.0.trim().parse().ok()?;
        let resets = rest.split_once("resets ").and_then(|r| moment(r.1.split(" (").next()?, Local::now()));
        Some(Limit::new(name, 1.0 - used / 100.0, resets))
    });
    Some(Usage { limits: limits.collect(), ..Usage::default() })
}

/// `Jan 6, 2027 at 4am`, `Dec 31 at 1:30am` or `11pm`: the next such moment.
fn moment(s: &str, now: DateTime<Local>) -> Option<i64> {
    let (day, time) = s.split_once(" at ").map_or((None, s), |(d, t)| (Some(d), t));
    let time = if time.contains(':') { time.to_string() } else { format!("{}:00{}", time.get(..time.len().checked_sub(2)?)?, time.get(time.len() - 2..)?) };
    let time = NaiveTime::parse_from_str(&time, "%I:%M%p").ok()?;
    let today = now.date_naive();
    let day = match day {
        Some(d) if d.contains(',') => NaiveDate::parse_from_str(d, "%b %d, %Y").ok()?,
        Some(d) => {
            let of = |y: i32| NaiveDate::parse_from_str(&format!("{d}, {y}"), "%b %d, %Y").ok();
            of(today.year()).filter(|d| *d >= today - Days::days(1)).or_else(|| of(today.year() + 1))?
        }
        None if time > now.time() => today,
        None => today + Days::days(1),
    };
    Local.from_local_datetime(&day.and_time(time)).earliest().map(|t| t.timestamp_millis())
}

/// Whether a CLI refused because a limit was reached.
pub fn is_limit_error(e: &str) -> bool {
    let e = e.to_lowercase();
    ["usage limit", "session limit", "weekly limit", "rate limit", "limit reached", "hit your", "quota", "exhausted", "429"].iter().any(|w| e.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Local> {
        Local.from_local_datetime(&s.parse().unwrap()).earliest().unwrap()
    }

    #[test]
    fn reads_what_each_cli_says() {
        let text = "You are using your subscription\n\nCurrent session: 2% used · 9m of 5h · resets Dec 31 at 1:30am (Europe/London)\nCurrent week (all models): 17% used · day 1 of 7 · resets Jan 6, 2099 at 4am (Europe/London)\nCurrent week (Opus): 95% used · resets Jan 6, 2099 at 4am (Europe/London)\n\nLast 24h · 700 requests\n  81%  Start fresh";
        let u = claude(text, "sonnet").unwrap();
        assert_eq!(u.limits.iter().map(|l| (l.name.as_str(), l.left)).collect::<Vec<_>>(), [("5 hours", 0.98), ("Week", 0.83)]);
        assert_eq!(u.limits[1].resets, Some(at("2099-01-06T04:00:00").timestamp_millis()));
        assert_eq!(claude(text, "opus").unwrap().tightest().unwrap().percent(), "5%");
        assert!(claude("You are using an API key", "sonnet").unwrap().limits.is_empty());

        let v = json!({"rateLimits": {"primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 4_000_000_000i64}, "secondary": {"usedPercent": 6, "windowDurationMins": 10080, "resetsAt": 4_000_000_000i64}, "credits": {"hasCredits": false}, "planType": "free"}});
        let u = codex(&v).unwrap();
        assert!(u.free && u.is_out() && u.tightest().unwrap().name == "5 hours" && u.limits[1].percent() == "94%");
        let mut paid = v.clone();
        paid["rateLimits"]["credits"]["hasCredits"] = true.into();
        assert!(!codex(&paid).unwrap().is_out(), "credits pay for more");

        let b = |w: &str, left: f64| json!({"window": w, "remaining_fraction": left, "reset_time": "2099-01-03T23:01:33Z"});
        let v = json!({"command": {"data": {"groups": [
            {"name": "Gemini Models", "buckets": [b("weekly", 0.006), b("5h", 0.19)]},
            {"name": "Claude and GPT models", "buckets": [b("weekly", 0.5), {"window": "5h", "remaining_fraction": 1}]}]}}});
        let u = agy(&v, "default").unwrap();
        assert_eq!((u.limits[0].name.as_str(), u.tightest().unwrap().percent().as_str(), u.is_out()), ("5 hours", "1%", false));
        assert_eq!(agy(&v, "claude-sonnet").unwrap().left(), 0.5);
    }

    #[test]
    fn a_limit_is_whole_again_after_its_reset() {
        let l = |resets| Usage { limits: vec![Limit::new("Week", 0.0, resets)], ..Usage::default() };
        assert!(l(None).is_out() && l(Some(now() + 60_000)).is_out() && !l(Some(now() - 1)).is_out());
        assert_eq!(l(Some(now() - 1)).limits[0].resets(), None);
    }

    #[test]
    fn times_without_a_year_or_day_are_the_next_ones() {
        let now = at("2026-12-30T20:39:00");
        for (s, want) in [("Dec 31 at 1:30am", "2026-12-31T01:30:00"), ("Jan 6 at 4am", "2027-01-06T04:00:00"), ("11pm", "2026-12-30T23:00:00"), ("1:30am", "2026-12-31T01:30:00")] {
            assert_eq!(moment(s, now), Some(at(want).timestamp_millis()), "{s}");
        }
        assert_eq!(moment("soon", now), None);
        assert_eq!(moment("é", now), None);
    }

    /// cargo test live_usage -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "asks the installed CLIs, free"]
    async fn live_usage() {
        for p in [Provider::ClaudeCli, Provider::CodexCli, Provider::Antigravity] {
            println!("{p:?} {:?}", usage(p, "default").await);
        }
    }
}
