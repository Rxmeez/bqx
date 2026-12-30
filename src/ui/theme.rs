//! Colour palettes. Views use these roles, never literal colours.
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use std::cell::Cell;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Gaps between panes.
    pub bg: Color,
    pub panel: Color,
    /// Dialogs, chips, header rows.
    pub raised: Color,
    /// Cursor line.
    pub line: Color,
    /// Subtle pointer hover surface (distinct from keyboard `sel`).
    pub hover: Color,
    pub sel: Color,
    pub border: Color,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    pub accent: Color,
    pub accent2: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
    pub kw: Color,
    pub func: Color,
    pub ty: Color,
    pub string: Color,
    pub num: Color,
    pub comment: Color,
    /// Lines and bars of a chart, always in this order. Neighbours can be told
    /// apart with any kind of colour vision (checked, so do not adjust by eye).
    pub series: [Color; 6],
    /// High-contrast foreground for filled semantic pills (`bg(good|warn|bad|accent)`).
    pub pill_fg: Color,
    /// Whether this theme uses a light canvas (`daylight`).
    pub light: bool,
}

const DARK: [u32; 6] = [0x338ced, 0xe76624, 0x00a888, 0xd28e05, 0xe24d8b, 0x0aac23];
const LIGHT: [u32; 6] = [0x1d63b8, 0xc84b0c, 0x007c64, 0x9e6900, 0xb82e6a, 0x0b7a1e];

pub const NAMES: &[&str] = &["auto", "midnight", "mocha", "tokyo", "ember", "forest", "daylight"];

thread_local! {
    /// Whether the terminal has a light background, once known. Only the UI
    /// thread makes themes.
    static BACKGROUND: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Parses an OSC 11 background-color reply (`\x1b]11;rgb:RRRR/GGGG/BBBB\x07` or ST)
/// and returns `Some(true)` for a light terminal background (`luminance > 0.5`),
/// `Some(false)` for dark, or `None` if malformed.
pub fn parse_osc11_light(resp: &str) -> Option<bool> {
    let rgb = resp.split_once("rgb:").or_else(|| resp.split_once("rgba:"))?.1;
    let mut parts = rgb.split('/');
    let parse_chan = |raw: &str| -> Option<f64> {
        let hex: String = raw.chars().take_while(|c| c.is_ascii_hexdigit()).take(4).collect();
        if hex.is_empty() {
            return None;
        }
        let max = ((1u32 << (hex.len() * 4)) - 1) as f64;
        let val = u32::from_str_radix(&hex, 16).ok()? as f64;
        Some(val / max)
    };
    let r = parse_chan(parts.next()?)?;
    let g = parse_chan(parts.next()?)?;
    let b = parse_chan(parts.next()?)?;
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Some(lum > 0.5)
}

/// Background colour (0 to 15) that some terminals put in the environment.
fn colorfgbg() -> Option<u8> {
    std::env::var("COLORFGBG").ok()?.rsplit(';').next()?.trim().parse().ok()
}

/// Asks the terminal for its background colour (OSC 11). Raw mode has to be on.
/// The answer arrives between the keys, where `Answer` finds it.
/// False when there is nothing to ask.
pub fn ask_background() -> bool {
    use std::io::{IsTerminal, Write};
    if colorfgbg().is_some() || std::env::var("TERM").is_ok_and(|t| t == "dumb") || !std::io::stdin().is_terminal() {
        return false;
    }
    let mut out = std::io::stdout();
    out.is_terminal() && out.write_all(b"\x1b]11;?\x1b\\").and_then(|()| out.flush()).is_ok()
}

/// Finds the answer to `ask_background` among the key events. crossterm does not
/// know such answers and reports them as typed text that starts with `Alt+]`.
#[derive(Default)]
pub struct Answer {
    held: Vec<Event>,
    text: String,
}

impl Answer {
    /// Whether events are kept back because they may belong to an answer.
    pub fn holds(&self) -> bool {
        !self.held.is_empty()
    }

    /// Takes the next event; what turns out to be no answer goes to `pass`.
    pub fn take(&mut self, e: Event, pass: &mut Vec<Event>) -> Option<bool> {
        let key = match &e {
            Event::Key(KeyEvent { code: KeyCode::Char(c), modifiers, .. }) => Some((*c, *modifiers - KeyModifiers::SHIFT)),
            _ => None,
        };
        self.held.push(e);
        match key {
            Some((']', KeyModifiers::ALT)) if self.held.len() == 1 => return None,
            // The answer ends with BEL or `ESC \`.
            Some(('g', KeyModifiers::CONTROL) | ('\\', KeyModifiers::ALT)) if self.text.starts_with("11;") => {
                if let Some(light) = parse_osc11_light(&self.text) {
                    self.release();
                    return Some(light);
                }
            }
            Some((c, KeyModifiers::NONE)) if self.held.len() > 1 && self.text.len() < 40 && (c.is_ascii_hexdigit() || ";:/rg".contains(c)) => {
                self.text.push(c);
                return None;
            }
            _ => {}
        }
        pass.append(&mut self.release());
        None
    }

    /// Gives up on an answer: these were keys after all.
    pub fn release(&mut self) -> Vec<Event> {
        self.text.clear();
        std::mem::take(&mut self.held)
    }
}

/// What the terminal said about its background, for `auto`.
pub fn set_background(light: bool) {
    BACKGROUND.set(Some(light));
}

/// Light or dark by what the terminal says of itself: `COLORFGBG`, else its
/// answer to `ask_background`. Dark until something is known.
pub fn detect_auto() -> &'static str {
    let light = colorfgbg().map(|bg| bg == 7 || bg == 15).or(BACKGROUND.get());
    if light == Some(true) { "daylight" } else { "midnight" }
}

const fn c(h: u32) -> Color {
    Color::Rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}

const fn t(s: [u32; 6], x: [u32; 3], a: [u32; 2], g: [u32; 3], y: [u32; 6]) -> Theme {
    Theme {
        bg: c(s[0]),
        panel: c(s[1]),
        raised: c(s[2]),
        line: c(s[3]),
        hover: c(s[3]),
        sel: c(s[4]),
        border: c(s[5]),
        text: c(x[0]),
        dim: c(x[1]),
        faint: c(x[2]),
        accent: c(a[0]),
        accent2: c(a[1]),
        good: c(g[0]),
        warn: c(g[1]),
        bad: c(g[2]),
        kw: c(y[0]),
        func: c(y[1]),
        ty: c(y[2]),
        string: c(y[3]),
        num: c(y[4]),
        comment: c(y[5]),
        series: [c(DARK[0]), c(DARK[1]), c(DARK[2]), c(DARK[3]), c(DARK[4]), c(DARK[5])],
        pill_fg: c(s[0]),
        light: false,
    }
}

impl Theme {
    pub fn named(n: &str) -> Self {
        let mut th = Self::full(n);
        if !truecolor() {
            th.each(|c| *c = to_256(*c));
            // Keep `raised`, `line`, and `hover` distinguishable on 256-color ramps.
            if th.raised == th.line {
                th.line = if th.light { Color::Indexed(254) } else { Color::Indexed(235) };
            }
            if th.hover == th.sel || th.hover == th.panel {
                th.hover = if th.light { Color::Indexed(253) } else { Color::Indexed(236) };
            }
        }
        th
    }

    /// Whether colours between two others can be shown.
    pub fn blends(&self) -> bool {
        matches!(self.bg, Color::Rgb(..))
    }

    pub fn is_light(&self) -> bool {
        self.light
    }

    /// Adapts a literal RGB color (e.g. brand logos) to 256-color when needed.
    pub fn adapt(&self, col: Color) -> Color {
        if self.blends() { col } else { to_256(col) }
    }

    /// The theme in true colour, whatever the terminal can show.
    pub fn full(n: &str) -> Self {
        let resolved = if n == "auto" { detect_auto() } else { n };
        let mut th = match resolved {
            "mocha" => t(
                [0x11111b, 0x1e1e2e, 0x2a2b3d, 0x262637, 0x45475a, 0x313244],
                [0xcdd6f4, 0x9399b2, 0x585b70],
                [0xcba6f7, 0x89b4fa],
                [0xa6e3a1, 0xf9e2af, 0xf38ba8],
                [0xcba6f7, 0x89b4fa, 0xf9e2af, 0xa6e3a1, 0xfab387, 0x6c7086],
            ),
            "tokyo" => t(
                [0x13141c, 0x1a1b26, 0x24283b, 0x1f2233, 0x364a82, 0x2f334d],
                [0xc0caf5, 0x8089b3, 0x4a5178],
                [0x7aa2f7, 0xbb9af7],
                [0x9ece6a, 0xe0af68, 0xf7768e],
                [0xbb9af7, 0x7aa2f7, 0x2ac3de, 0x9ece6a, 0xff9e64, 0x565f89],
            ),
            "ember" => t(
                [0x14110f, 0x1d1917, 0x2b2522, 0x252019, 0x54402f, 0x382f2a],
                [0xebdbc7, 0xa89984, 0x665c54],
                [0xfe8019, 0xfabd2f],
                [0xb8bb26, 0xfabd2f, 0xfb4934],
                [0xfb6a4a, 0x8ec07c, 0xfabd2f, 0xb8bb26, 0xd3869b, 0x7c6f64],
            ),
            "forest" => t(
                [0x0c1210, 0x131b18, 0x1e2925, 0x192320, 0x2c4a3f, 0x26332e],
                [0xd3e0d8, 0x8aa197, 0x4d6259],
                [0x5fd7a7, 0x7fc8f8],
                [0x8ddb8c, 0xe5c76b, 0xf07178],
                [0x5fd7a7, 0x7fc8f8, 0xe5c76b, 0xb5d99c, 0xf2a272, 0x5e756b],
            ),
            "daylight" => {
                let mut d = t(
                    [0xe6e8ee, 0xfafbfc, 0xeceef4, 0xf1f3f8, 0xcfe0ff, 0xd8dce6],
                    [0x24292f, 0x525b68, 0x6c7584],
                    [0x3b5bdb, 0x7048e8],
                    [0x2b8a3e, 0xb35c00, 0xd6293e],
                    [0x7048e8, 0x1864ab, 0x0b7285, 0x2b8a3e, 0xc2410c, 0x636d7c],
                );
                d.hover = c(0xe4eaf7);
                d.pill_fg = c(0xffffff);
                d.light = true;
                d
            }
            _ => {
                let mut m = t(
                    [0x0a0c12, 0x11141d, 0x1b2030, 0x171b27, 0x2a3a63, 0x252b3d],
                    [0xd6dcec, 0x8a94ad, 0x67728f],
                    [0x7c9cff, 0x5eead4],
                    [0x6ee7a8, 0xfbbf6b, 0xff7a90],
                    [0xa78bfa, 0x67b7ff, 0x5eead4, 0x8fdca0, 0xffab70, 0x6c7899],
                );
                m.hover = c(0x212942);
                m
            }
        };
        if !th.light && th.hover == th.line {
            th.hover = super::fx::mix(th.line, th.sel, 0.45);
        }
        if resolved == "daylight" {
            th.series = LIGHT.map(c);
        }
        th
    }

    fn each(&mut self, f: impl Fn(&mut Color)) {
        for c in [
            &mut self.bg, &mut self.panel, &mut self.raised, &mut self.line, &mut self.hover, &mut self.sel, &mut self.border, &mut self.text, &mut self.dim,
            &mut self.faint, &mut self.accent, &mut self.accent2, &mut self.good, &mut self.warn, &mut self.bad, &mut self.kw, &mut self.func, &mut self.ty,
            &mut self.string, &mut self.num, &mut self.comment, &mut self.pill_fg,
        ] {
            f(c);
        }
        self.series.iter_mut().for_each(f);
    }

    pub fn s(&self, fg: Color) -> Style {
        Style::new().fg(fg)
    }
    pub fn bold(&self, fg: Color) -> Style {
        Style::new().fg(fg).add_modifier(Modifier::BOLD)
    }

    /// Green, amber or red by how much a query would cost.
    pub fn cost(&self, usd: f64) -> Color {
        if usd < 0.05 {
            self.good
        } else if usd < 0.5 {
            self.warn
        } else {
            self.bad
        }
    }

    /// Distinct accent colour for each Vim mode so Normal, Insert, and Visual
    /// can be told apart at a glance across all themes.
    pub fn vim_mode(&self, mode: crate::editor::vim::Mode) -> Color {
        use crate::editor::vim::Mode;
        match mode {
            Mode::Normal => self.accent,
            Mode::Insert => self.good,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => self.warn,
        }
    }
}

fn truecolor() -> bool {
    std::env::var("COLORTERM").is_ok_and(|v| v.contains("truecolor") || v.contains("24bit"))
        || std::env::var("TERM").is_ok_and(|t| t.contains("kitty") || t.contains("ghostty") || t.contains("direct"))
        || std::env::var("TERM_PROGRAM")
            .is_ok_and(|p| matches!(p.as_str(), "WezTerm" | "iTerm.app" | "vscode" | "WarpTerminal" | "Hyper" | "ghostty"))
}

/// Nearest entry in the 6×6×6 cube or the grey ramp.
fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    const L: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| (0..6).min_by_key(|&i| (L[i] - i32::from(v)).abs()).unwrap();
    let (x, y, z) = (near(r), near(g), near(b));
    let d = |x: i32, y: i32, z: i32| (x - i32::from(r)).pow(2) + (y - i32::from(g)).pow(2) + (z - i32::from(b)).pow(2);
    let cube = d(L[x], L[y], L[z]);
    let avg = (i32::from(r) + i32::from(g) + i32::from(b)) / 3;
    let gi = ((avg - 8).max(0) / 10).min(23);
    let gv = 8 + gi * 10;
    if d(gv, gv, gv) < cube { Color::Indexed(232 + gi as u8) } else { Color::Indexed((16 + 36 * x + 6 * y + z) as u8) }
}
