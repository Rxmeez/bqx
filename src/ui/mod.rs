//! Rendering. Views read `App` and paint cells directly; the only state they
//! change is scroll offsets and the click map.
mod editor;
mod explorer;
mod grid;
mod jobs;
mod overlay;
mod table;
pub mod theme;

use crate::app::state::*;
use crate::app::App;
use crate::sql::{Kind, Token};
use crate::util::{self, width};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use theme::Theme;

pub const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spin() -> &'static str {
    SPIN[(util::now_ms() / 80) as usize % SPIN.len()]
}

/// Writes text clipped to `max` columns and returns the next free column.
pub fn put(b: &mut Buffer, x: u16, y: u16, max: u16, s: &str, st: Style) -> u16 {
    if y >= b.area.bottom() || x >= b.area.right() || max == 0 {
        return x;
    }
    b.set_stringn(x, y, s, max as usize, st).0
}

/// A row of styled runs, clipped at `right`.
pub fn runs(b: &mut Buffer, mut x: u16, y: u16, right: u16, parts: &[(&str, Style)]) -> u16 {
    for (s, st) in parts {
        if x >= right {
            break;
        }
        x = put(b, x, y, right - x, s, *st);
    }
    x
}

/// Writes text ending at `right`; returns the column where it starts.
pub fn put_right(b: &mut Buffer, left: u16, right: u16, y: u16, s: &str, st: Style) -> u16 {
    let w = (width(s) as u16).min(right.saturating_sub(left));
    put(b, right - w, y, w, s, st);
    right - w
}

pub fn fill(b: &mut Buffer, r: Rect, bg: Color) {
    let r = r.intersection(b.area);
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            b[(x, y)].reset();
            b[(x, y)].set_bg(bg);
        }
    }
}

pub fn tint(b: &mut Buffer, r: Rect, bg: Color) {
    let r = r.intersection(b.area);
    b.set_style(r, Style::new().bg(bg));
}

/// Pane heading: an accent bar when focused, then the title.
pub fn title(b: &mut Buffer, r: Rect, t: &Theme, name: &str, focused: bool) -> u16 {
    let (bar, st) = if focused { ("▌", t.bold(t.text)) } else { (" ", t.s(t.dim)) };
    put(b, r.x, r.y, 1, bar, t.s(t.accent));
    put(b, r.x + 1, r.y, r.width.saturating_sub(2), name, st) + 2
}

pub fn scrollbar(b: &mut Buffer, r: Rect, t: &Theme, top: usize, len: usize) {
    let h = r.height as usize;
    if len <= h || h == 0 {
        return;
    }
    let size = (h * h / len).max(1);
    let at = top * (h - size) / (len - h).max(1);
    for i in 0..size {
        put(b, r.right() - 1, r.y + (at + i).min(h - 1) as u16, 1, "▐", t.s(t.border));
    }
}

pub fn token_style(t: &Theme, k: Kind) -> Style {
    match k {
        Kind::Keyword => t.bold(t.kw),
        Kind::Function => t.s(t.func),
        Kind::Type => t.s(t.ty),
        Kind::Str => t.s(t.string),
        Kind::Number => t.s(t.num),
        Kind::Comment => t.s(t.comment).add_modifier(Modifier::ITALIC),
        Kind::Param | Kind::Template => t.s(t.warn),
        Kind::Quoted => t.s(t.accent2),
        Kind::Op => t.s(t.accent),
        Kind::Punct => t.s(t.dim),
        Kind::Ident => t.s(t.text),
    }
}

/// Paints highlighted SQL starting at line `top`; returns the line count.
pub fn sql_block(b: &mut Buffer, r: Rect, t: &Theme, sql: &str, top: usize) -> usize {
    let toks = crate::sql::lex(sql);
    let mut off = 0;
    let mut n = 0;
    for line in sql.split('\n') {
        if n >= top && n - top < r.height as usize {
            sql_line(b, r.x, r.y + (n - top) as u16, r.width, t, sql, &toks, off, off + line.len(), 0);
        }
        off += line.len() + 1;
        n += 1;
    }
    n
}

/// Paints bytes `a..z` of one line, skipping the first `skip` columns.
#[allow(clippy::too_many_arguments)]
pub fn sql_line(b: &mut Buffer, x: u16, y: u16, w: u16, t: &Theme, sql: &str, toks: &[Token], a: usize, z: usize, skip: usize) {
    use unicode_segmentation::UnicodeSegmentation;
    let mut i = toks.partition_point(|k| k.end <= a);
    let mut col = 0usize;
    for (o, g) in sql[a..z].grapheme_indices(true) {
        let p = a + o;
        while i < toks.len() && toks[i].end <= p {
            i += 1;
        }
        let st = match toks.get(i) {
            Some(k) if k.start <= p => token_style(t, k.kind),
            _ => t.s(t.text),
        };
        let gw = width(g);
        if col >= skip {
            let cx = col - skip;
            if cx + gw > w as usize {
                break;
            }
            put(b, x + cx as u16, y, gw.max(1) as u16, g, st);
        }
        col += gw;
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.area = area;
    app.hits.clear();
    app.frame_no += 1;
    let b = f.buffer_mut();
    fill(b, area, app.theme.bg);
    if area.width < 40 || area.height < 10 {
        put(b, area.x, area.y, area.width, "bqx needs at least 40×10", app.theme.s(app.theme.warn));
        return;
    }
    top_bar(b, Rect { height: 1, ..area }, app);
    let body = Rect { y: area.y + 1, height: area.height - 2, ..area };
    let mut main = body;
    if app.show_explorer && !(app.zoom && app.focus != Focus::Explorer) && area.width >= 70 {
        let w = if app.zoom { body.width } else { (area.width / 4).clamp(26, 44) };
        explorer::draw(b, Rect { width: w, ..body }, app);
        main = Rect { x: body.x + w + 1, width: body.width.saturating_sub(w + 1), ..body };
    }
    let mut caret = None;
    if main.width > 0 {
        match app.tab().kind {
            TabKind::Query(_) => caret = query(b, main, app),
            TabKind::Table(_) => table::draw(b, main, app),
            TabKind::Jobs(_) => jobs::draw(b, main, app),
            TabKind::File(_) => {
                fill(b, main, app.theme.panel);
                app.hits.push((main, Hit::ResultsPane));
                grid::draw(b, main, app, "FILE", true);
            }
        }
    }
    status_bar(b, Rect { y: area.bottom() - 1, height: 1, ..area }, app);
    if app.overlay.is_some() {
        caret = overlay::draw(b, area, app);
    }
    toast(b, area, app);
    if let Some(p) = caret {
        f.set_cursor_position(p);
    }
}

fn query(b: &mut Buffer, r: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme.clone();
    let (mut top, mut bottom) = (r, Rect::default());
    let has = app.q().is_some_and(|q| !matches!(q.state, RunState::Idle));
    if app.zoom && app.focus == Focus::Results {
        (top, bottom) = (Rect::default(), r);
    } else if !app.zoom {
        // Until something has run, the editor gets most of the room.
        let share = if has { app.split } else { 72 };
        let mut h = r.height * share / 100;
        if has {
            // Short queries hand their unused lines to the results.
            let lines = app.q().map_or(0, |q| q.ed.line_count()).min(500) as u16;
            h = h.min((lines + 4).max(8));
        }
        let h = h.clamp(4, r.height.saturating_sub(4));
        top.height = h;
        bottom = Rect { y: r.y + h, height: r.height - h, ..r };
    }
    let mut caret = None;
    if top.height > 0 {
        caret = editor::draw(b, top, app);
    }
    if bottom.height > 0 {
        if top.height > 0 {
            // A thin seam separates the panes and is the drag handle.
            for x in bottom.x..bottom.right() {
                b[(x, bottom.y)].set_symbol("▔").set_fg(t.bg).set_bg(t.panel);
            }
        }
        fill(b, bottom, t.panel);
        if top.height > 0 {
            for x in bottom.x..bottom.right() {
                b[(x, bottom.y)].set_symbol("▀").set_fg(t.bg).set_bg(t.panel);
            }
            app.hits.push((Rect { height: 1, ..bottom }, Hit::Splitter));
            bottom.y += 1;
            bottom.height -= 1;
        }
        app.hits.push((bottom, Hit::ResultsPane));
        grid::results(b, bottom, app);
    }
    // The popup may extend over the results pane, so it is painted last.
    if top.height > 0 {
        editor::popup(b, r, app);
    }
    caret
}

fn top_bar(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme.clone();
    let mut x = runs(b, r.x + 1, r.y, r.right(), &[("▰", t.s(t.accent2)), ("▰ ", t.s(t.accent)), ("bqx", t.bold(t.text)), ("  ", Style::new())]);
    let proj = format!(" ◆ {} ", if app.project.is_empty() { "choose a project" } else { &app.project });
    let pw = width(&proj) as u16;
    let px = r.right().saturating_sub(pw + 1);
    put(b, px, r.y, pw, &proj, t.bold(t.bg).bg(t.accent));
    app.hits.push((Rect { x: px, width: pw, ..r }, Hit::Project));

    let right = px.saturating_sub(1);
    let label = |i: usize, tab: &Tab| {
        let mark = match &tab.kind {
            TabKind::Query(q) => match q.state {
                RunState::Running { .. } => spin(),
                RunState::Failed(_) => "✗",
                RunState::Done => "✓",
                RunState::Idle => "",
            },
            TabKind::Table(_) => "▦",
            TabKind::Jobs(_) => "◷",
            TabKind::File(_) => "▤",
        };
        let sp = if mark.is_empty() { "" } else { " " };
        format!(" {} {mark}{sp}{} ", i + 1, util::fit(&tab.title, 22))
    };
    let labels: Vec<String> = app.tabs.iter().enumerate().map(|(i, tab)| label(i, tab)).collect();
    // Drop tabs from the left until the active one fits.
    let mut first = 0;
    while first < app.active && x as usize + labels[first..=app.active].iter().map(|l| width(l) + 1).sum::<usize>() > right as usize {
        first += 1;
    }
    if first > 0 {
        x = put(b, x, r.y, 2, "‹ ", t.s(t.dim));
    }
    for (i, l) in labels.iter().enumerate().skip(first) {
        let w = width(l) as u16;
        if x + w > right {
            put(b, x.min(right), r.y, 1, "›", t.s(t.dim));
            break;
        }
        let st = if i == app.active { t.bold(t.text).bg(t.panel) } else { t.s(t.dim) };
        put(b, x, r.y, w, l, st);
        if let (TabKind::Query(q), true) = (&app.tabs[i].kind, i == app.active) {
            let c = match q.state {
                RunState::Done => Some(t.good),
                RunState::Failed(_) => Some(t.bad),
                RunState::Running { .. } => Some(t.warn),
                RunState::Idle => None,
            };
            if let Some(c) = c {
                b[(x + 2 + (i + 1).to_string().len() as u16, r.y)].set_fg(c);
            }
        }
        app.hits.push((Rect { x, width: w, ..r }, Hit::Tab(i)));
        x += w + 1;
    }
    if x + 3 < right {
        put(b, x, r.y, 3, " + ", t.s(t.faint));
        app.hits.push((Rect { x, width: 3, ..r }, Hit::NewTab));
    }
}

fn status_bar(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme.clone();
    let mut x = r.x + 1;
    if let Some(q) = app.q()
        && q.ed.vim.on
    {
        let m = format!(" {} ", q.ed.vim.label());
        x = put(b, x, r.y, 10, &m, t.bold(t.bg).bg(t.accent2)) + 1;
    }
    let mut right = r.right() - 1;
    let spend = util::cost(app.spend_today.max(0) as u64, app.cfg.usd_per_tib);
    let s = if app.spend_today > 0 { format!("today {} · {}", util::bytes(app.spend_today as u64), util::usd(spend)) } else { "today $0".into() };
    right = put_right(b, x, right, r.y, &s, t.s(t.dim)).saturating_sub(2);
    if app.ai_ready {
        let (m, c) = if app.ai_busy.is_some() { (format!("{} AI", spin()), t.warn) } else { ("✦ AI".into(), if app.cfg.ai.enabled { t.accent2 } else { t.faint }) };
        right = put_right(b, x, right, r.y, &m, t.s(c)).saturating_sub(2);
    }
    if let Some((a, z)) = app.exporting {
        right = put_right(b, x, right, r.y, &format!("{} exporting {}/{}", spin(), util::short_count(a), util::short_count(z)), t.s(t.warn)).saturating_sub(2);
    }
    for (k, v) in hints(app) {
        let w = (width(k) + width(v) + 3) as u16;
        if x + w > right {
            break;
        }
        x = runs(b, x, r.y, right, &[(k, t.s(t.accent)), (" ", Style::new()), (v, t.s(t.dim)), ("  ", Style::new())]);
    }
}

/// The handful of keys most useful right now.
fn hints(app: &mut App) -> Vec<(&'static str, &'static str)> {
    if app.explorer.filtering && app.focus == Focus::Explorer {
        return vec![("Enter", "keep"), ("Esc", "clear")];
    }
    let depth = app.grid().map_or(0, |g| g.sheets.len());
    match (app.focus, &app.tabs[app.active].kind) {
        (Focus::Explorer, _) => vec![("Enter", "open"), ("/", "filter"), ("s", "select"), ("p", "preview"), ("t", "insert name"), ("u", "use project"), ("Ctrl+O", "find table"), ("?", "keys")],
        (Focus::Editor, _) => vec![("Ctrl+Enter", "run"), ("Ctrl+R", "history"), ("Ctrl+O", "tables"), ("Ctrl+P", "project"), ("Ctrl+K", "commands"), ("Ctrl+L", "ask AI"), ("Esc", "results"), ("F1", "keys")],
        (_, TabKind::Jobs(_)) => vec![("Enter", "open query"), ("m", "mine/everyone"), ("f", "status"), ("/", "search"), ("x", "cancel"), ("y", "copy"), ("J/K", "scroll detail"), ("?", "keys")],
        (_, TabKind::Table(x)) if x.page != TablePage::Preview || x.grid.is_none() => vec![("Tab", "next page"), ("s", "select"), ("/", "filter"), ("y", "copy name"), ("q", "close"), ("?", "keys")],
        _ if depth > 1 => vec![("Enter", "drill in"), ("q", "back"), ("s/S", "sort"), ("f", "filter"), ("e", "export"), ("?", "keys")],
        _ if depth == 1 => vec![("s/S", "sort"), ("f", "filter"), ("F", "frequency"), ("A", "group"), ("D", "describe"), ("i", "profile"), ("e", "export"), ("p", "plan"), ("z", "zoom"), ("?", "keys")],
        _ => vec![("Esc", "editor"), ("p", "plan"), ("?", "keys")],
    }
}

fn toast(b: &mut Buffer, area: Rect, app: &App) {
    let Some(m) = &app.toast else { return };
    let t = &app.theme;
    let (icon, c) = match m.tone {
        Tone::Info => ("●", t.accent),
        Tone::Good => ("✓", t.good),
        Tone::Bad => ("✗", t.bad),
    };
    let max = (area.width as usize).saturating_sub(8).min(90);
    let lines = wrap(&m.text, max);
    let w = lines.iter().map(|l| width(l)).max().unwrap_or(0) as u16 + 6;
    let h = lines.len().min(5) as u16;
    let r = Rect { x: area.right().saturating_sub(w + 2), y: area.bottom().saturating_sub(h + 2), width: w, height: h };
    fill(b, r, t.raised);
    for (i, l) in lines.iter().take(5).enumerate() {
        put(b, r.x, r.y + i as u16, 1, "▌", t.s(c));
        if i == 0 {
            put(b, r.x + 2, r.y, 1, icon, t.s(c));
        }
        put(b, r.x + 4, r.y + i as u16, w - 5, l, t.s(t.text));
    }
}

/// Word wrap that also breaks words longer than a line.
pub fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = vec![];
    for para in s.split('\n') {
        let mut cur = String::new();
        let mut cw = 0;
        for word in para.split_inclusive(' ') {
            let ww = width(word.trim_end());
            if cw + ww > w && cw > 0 {
                out.push(std::mem::take(&mut cur).trim_end().to_string());
                cw = 0;
            }
            for ch in word.chars() {
                let c = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if cw + c > w && ch != ' ' {
                    out.push(std::mem::take(&mut cur));
                    cw = 0;
                }
                cur.push(ch);
                cw += c;
            }
        }
        out.push(cur.trim_end().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_long_tokens() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("a\n\nb", 5), ["a", "", "b"]);
    }
}
