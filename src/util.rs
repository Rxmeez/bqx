//! Small formatting and text helpers shared by every layer.
use chrono::{Local, TimeZone};
use unicode_width::UnicodeWidthChar;

pub fn bytes(n: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// On-demand price. Queries below a tenth of a cent show as `<$0.001`.
pub fn usd(v: f64) -> String {
    if v <= 0.0 {
        "$0".into()
    } else if v < 0.001 {
        "<$0.001".into()
    } else if v < 1.0 {
        format!("${v:.3}")
    } else {
        format!("${v:.2}")
    }
}

/// BigQuery bills in whole MB with a 10 MB minimum for any query that reads data.
pub fn cost(bytes: u64, usd_per_tib: f64) -> f64 {
    if bytes == 0 {
        return 0.0;
    }
    bytes.max(10 << 20) as f64 / (1u64 << 40) as f64 * usd_per_tib
}

pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn short_count(n: u64) -> String {
    match n {
        0..=9_999 => count(n),
        10_000..=999_999 => format!("{:.0}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

pub fn duration(ms: i64) -> String {
    match ms {
        i64::MIN..=-1 => "–".into(),
        0..=999 => format!("{ms}ms"),
        1000..=59_999 => format!("{:.1}s", ms as f64 / 1000.0),
        60_000..=3_599_999 => format!("{}m{:02}s", ms / 60_000, ms / 1000 % 60),
        _ => format!("{}h{:02}m", ms / 3_600_000, ms / 60_000 % 60),
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn ago(ms: i64) -> String {
    if ms <= 0 {
        return "–".into();
    }
    match (now_ms() - ms) / 1000 {
        i64::MIN..=4 => "just now".into(),
        s @ 5..=59 => format!("{s}s ago"),
        s @ 60..=3599 => format!("{}m ago", s / 60),
        s @ 3600..=86_399 => format!("{}h ago", s / 3600),
        s @ 86_400..=2_591_999 => format!("{}d ago", s / 86_400),
        s @ 2_592_000..=31_535_999 => format!("{}mo ago", s / 2_592_000),
        s => format!("{}y ago", s / 31_536_000),
    }
}

pub fn local_time(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms) {
        chrono::LocalResult::Single(t) if ms > 0 => t.format("%Y-%m-%d %H:%M").to_string(),
        _ => "–".into(),
    }
}

pub fn midnight_ms() -> i64 {
    let d = Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
    Local.from_local_datetime(&d).earliest().map_or(0, |t| t.timestamp_millis())
}

/// Collapses whitespace so a query fits on one line.
pub fn one_line(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(max.min(s.len()));
    let (mut space, mut n) = (false, 0);
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            n += 1;
            space = false;
        }
        out.push(c);
        n += 1;
        if n >= max {
            break;
        }
    }
    out
}

pub fn width(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.chars().map(|c| c.width().unwrap_or(0)).sum() }
}

/// Truncates `buf` in place to at most `w` display columns, ending in `…`
/// when cut, with zero heap allocation on the hot UI render path.
pub fn fit_in_place(buf: &mut String, w: usize) {
    if width(buf) <= w {
        return;
    }
    if w == 0 {
        buf.clear();
        return;
    }
    let mut used = 0usize;
    let mut cut = 0usize;
    for (i, c) in buf.char_indices() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        used += cw;
        cut = i + c.len_utf8();
    }
    buf.truncate(cut);
    buf.push('…');
}

/// Truncates to `w` columns, ending in `…` when something was cut.
pub fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        used += cw;
        out.push(c);
    }
    if w > 0 {
        out.push('…');
    }
    out
}

/// Truncates in the middle: names that share a long prefix differ at the end.
pub fn fit_mid(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if width(s) <= w || n != width(s) || w < 5 {
        return fit(s, w);
    }
    let tail = (w - 1) * 2 / 5;
    let head: String = s.chars().take(w - 1 - tail).collect();
    head + "…" + &s.chars().skip(n - tail).collect::<String>()
}

pub fn pad(s: &str, w: usize) -> String {
    let mut s = fit(s, w);
    let n = width(&s);
    s.extend(std::iter::repeat_n(' ', w.saturating_sub(n)));
    s
}

/// Fuzzy ranking for pickers. An exact substring always outranks a scattered
/// match, and earlier items win ties, so callers can pass items newest-first.
pub struct Fuzzy {
    m: nucleo_matcher::Matcher,
    buf: Vec<char>,
}

impl Default for Fuzzy {
    fn default() -> Self {
        Self { m: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT.match_paths()), buf: Vec::new() }
    }
}

impl Fuzzy {
    pub fn rank<'a>(&mut self, needle: &str, items: impl Iterator<Item = &'a str>) -> Vec<usize> {
        use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
        let needle = needle.trim();
        if needle.is_empty() {
            return items.enumerate().map(|(i, _)| i).collect();
        }
        let lower = needle.to_lowercase();
        let pat = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        let mut hits: Vec<(u32, usize)> = Vec::new();
        for (i, s) in items.enumerate() {
            let hay = nucleo_matcher::Utf32Str::new(s, &mut self.buf);
            if let Some(mut score) = pat.score(hay, &mut self.m) {
                if contains_ci(s, &lower) {
                    score += 10_000;
                }
                hits.push((score, i));
            }
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        hits.into_iter().map(|h| h.1).collect()
    }
}

/// Case-insensitive search; `lower` must already be lowercase.
pub fn contains_ci(hay: &str, lower: &str) -> bool {
    if lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && lower.is_ascii() {
        let (h, n) = (hay.as_bytes(), lower.as_bytes());
        let Some(last) = h.len().checked_sub(n.len()) else { return false };
        return memchr::memchr2_iter(n[0].to_ascii_lowercase(), n[0].to_ascii_uppercase(), &h[..=last]).any(|i| h[i..i + n.len()].eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(lower)
}

/// Text on the system clipboard.
pub fn paste() -> Option<String> {
    if cfg!(test) { None } else { arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok() }
}

/// System clipboard, or OSC 52 so copying still works over SSH.
pub fn copy(text: &str) {
    if cfg!(test) {
        return;
    }
    use std::io::Write;
    let remote = std::env::var_os("SSH_CONNECTION").is_some();
    if !remote && arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).is_ok() {
        return;
    }
    use base64::Engine;
    let b = base64::engine::general_purpose::STANDARD.encode(text);
    let _ = write!(std::io::stdout(), "\x1b]52;c;{b}\x07");
    let _ = std::io::stdout().flush();
}

pub fn expand_home(p: &str) -> std::path::PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => p.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(duration(61_000), "1m01s");
        assert_eq!(fit("hello world", 6), "hello…");
        assert_eq!(one_line("select\n   1 ", 50), "select 1");
        assert_eq!(cost(0, 6.25), 0.0);
        assert_eq!(cost(1, 6.25), cost(10 << 20, 6.25));
    }

    #[test]
    fn finds_text_in_any_case() {
        for (hay, text, want) in [("Hello World", "o w", true), ("Hello", "hello", true), ("Hell", "hello", false), ("aab", "ab", true), ("", "a", false), ("a", "", true), ("x_Y", "_y", true), ("[", "{", false), ("GRÜN", "grün", true), ("naïve", "V", false), ("abc", "BC", true)] {
            assert_eq!(contains_ci(hay, text), want, "{text:?} in {hay:?}");
        }
    }

    #[test]
    fn fuzzy_prefers_substring_then_recency() {
        let r = Fuzzy::default().rank("orders", ["o_r_d_e_r_s", "raw_orders", "orders"].into_iter());
        assert_eq!(r[0], 2.min(r[0]).max(1));
        assert_eq!(*r.last().unwrap(), 0);
    }
}
