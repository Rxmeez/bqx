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
    if width(s) <= w || w < 5 || s.chars().any(|c| c.width() != Some(1)) {
        return fit(s, w);
    }
    let n = s.chars().count();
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
}

impl Default for Fuzzy {
    fn default() -> Self {
        Self { m: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT.match_paths()) }
    }
}

impl Fuzzy {
    /// Positions of the texts `0..n` that match, best first.
    pub fn rank<'a>(&mut self, needle: &str, n: usize, text: impl Fn(usize) -> &'a str + Sync) -> Vec<usize> {
        use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
        let needle = needle.trim();
        if needle.is_empty() {
            return (0..n).collect();
        }
        let plain = Needle::new(needle);
        let pat = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        // Sorts like `(Reverse(score), position)`, but as one number.
        let hits = |m: &mut nucleo_matcher::Matcher, range: std::ops::Range<usize>| {
            let mut buf = Vec::new();
            let mut v: Vec<u64> = range
                .filter_map(|i| {
                    let s = text(i);
                    let score = pat.score(nucleo_matcher::Utf32Str::new(s, &mut buf), m)?;
                    let score = if plain.is_in(s) { score + 10_000 } else { score };
                    Some(u64::from(!score) << 32 | i as u64)
                })
                .collect();
            v.sort_unstable();
            v
        };
        // A big catalog is searched with every key, so all cores share the work.
        const SHARE: usize = 5_000;
        let threads = std::thread::available_parallelism().map_or(1, usize::from).min(8).min(n / SHARE + 1);
        let mut all = if threads == 1 {
            hits(&mut self.m, 0..n)
        } else {
            let part = n.div_ceil(threads);
            std::thread::scope(|s| {
                let hits = &hits;
                let work: Vec<_> = (0..threads).map(|t| s.spawn(move || hits(&mut Self::default().m, t * part..n.min((t + 1) * part)))).collect();
                work.into_iter().flat_map(|w| w.join().unwrap()).collect()
            })
        };
        // Merges the sorted parts.
        all.sort();
        all.into_iter().map(|h| (h & u64::from(u32::MAX)) as usize).collect()
    }
}

/// How rare an ASCII letter is in names, text and SQL, both cases alike. The
/// rarest one of a needle is what `memchr` looks for.
const RARE: [u8; 256] = {
    let mut r = [16u8; 256];
    let common = b" etaosrnicdl_mup.fhgybwvkxjqz";
    let mut i = 0;
    while i < common.len() {
        r[common[i] as usize] = i as u8;
        r[common[i].to_ascii_uppercase() as usize] = i as u8;
        i += 1;
    }
    r
};

/// Text to look for in many places, upper and lower case alike.
#[derive(Clone, Debug)]
pub struct Needle {
    lower: String,
    /// The rarest letter and where it stands, unless the needle has letters
    /// beyond ASCII.
    rare: Option<(usize, u8)>,
}

impl Needle {
    pub fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        let rare = rarest(&lower);
        Self { lower, rare }
    }

    pub fn lower(&self) -> &str {
        &self.lower
    }

    #[inline]
    pub fn is_in(&self, hay: &str) -> bool {
        match self.rare {
            Some(rare) => seek(hay.as_bytes(), self.lower.as_bytes(), rare).is_some(),
            None => self.lower.is_empty() || hay.to_lowercase().contains(&self.lower),
        }
    }
}

fn rarest(lower: &str) -> Option<(usize, u8)> {
    lower.is_ascii().then(|| lower.bytes().enumerate().max_by_key(|x| RARE[x.1 as usize])).flatten()
}

/// Where `n` begins in `h`, whatever the case; `c` is the letter at `at` in it.
#[inline]
fn seek(h: &[u8], n: &[u8], (at, c): (usize, u8)) -> Option<usize> {
    let last = h.len().checked_sub(n.len())?;
    let (part, fits) = (&h[at..=last + at], |i: &usize| h[*i..i + n.len()].eq_ignore_ascii_case(n));
    let (low, up) = (c.to_ascii_lowercase(), c.to_ascii_uppercase());
    // Digits, spaces and underscores have one form, which is quicker to find.
    if up == low { memchr::memchr_iter(c, part).find(fits) } else { memchr::memchr2_iter(low, up, part).find(fits) }
}

/// Where `word` first appears, whatever the case of ASCII letters.
pub fn find_ci(hay: &str, word: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), word.as_bytes());
    match n.iter().enumerate().max_by_key(|x| RARE[x.1.to_ascii_lowercase() as usize]) {
        Some((at, &c)) => seek(h, n, (at, c)),
        None => Some(0),
    }
}

/// A number for a word that is the same in upper and lower case.
pub fn word_key(s: &str) -> u64 {
    s.bytes().fold(s.len() as u64, |h, b| (h.rotate_left(5) ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x517c_c1b7_2722_0a95))
}

/// Case-insensitive search; `lower` must already be lowercase. To look into
/// many texts, build a `Needle` once.
pub fn contains_ci(hay: &str, lower: &str) -> bool {
    match rarest(lower) {
        Some(rare) => seek(hay.as_bytes(), lower.as_bytes(), rare).is_some(),
        None => lower.is_empty() || hay.to_lowercase().contains(lower),
    }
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
    fn fuzzy_prefers_substring_then_recency() {
        let v = ["o_r_d_e_r_s", "raw_orders", "orders"];
        let r = Fuzzy::default().rank("orders", v.len(), |i| v[i]);
        assert_eq!(r[0], 2.min(r[0]).max(1));
        assert_eq!(*r.last().unwrap(), 0);
    }

    #[test]
    fn fuzzy_ranks_many_like_few() {
        let v: Vec<String> = (0..30_000).map(|i| format!("{}_{}", ["orders", "o_r_d_e_r_s", "customers", "raw.Orders"][i % 4], i * 7919 % 1000)).collect();
        let mut f = Fuzzy::default();
        for needle in ["ord", "orders 7", "zzz", ""] {
            let all = f.rank(needle, v.len(), |i| &v[i]);
            // Parts small enough for one thread, put together by hand.
            let pat = nucleo_matcher::pattern::Pattern::parse(needle, nucleo_matcher::pattern::CaseMatching::Ignore, nucleo_matcher::pattern::Normalization::Smart);
            let mut buf = vec![];
            let mut want: Vec<(u32, usize)> = (0..v.len()).filter_map(|i| Some((pat.score(nucleo_matcher::Utf32Str::new(&v[i], &mut buf), &mut f.m)? + if v[i].to_lowercase().contains(needle) { 10_000 } else { 0 }, i))).collect();
            want.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            assert_eq!(all, want.into_iter().map(|x| x.1).collect::<Vec<_>>(), "{needle}");
        }
    }

    #[test]
    fn contains_ignores_case() {
        for (hay, lower, want) in [("Raw_ORDERS", "orders", true), ("orders", "raw_orders", false), ("", "", true), ("x", "", true), ("", "x", false), ("xxxY", "xy", true), ("día ORDERS €", "orders", true), ("DÍA", "día", true), ("€", "e", false), ("a.B-7", "b-7", true), ("abc", "BC", true), ("Hello World", "o w", true), ("Hell", "hello", false), ("aab", "ab", true), ("x_Y", "_y", true), ("[", "{", false), ("GRÜN", "grün", true)] {
            assert_eq!(contains_ci(hay, lower), want, "{lower:?} in {hay:?}");
        }
    }
}
