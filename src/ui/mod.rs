//! Rendering. Views read `App` and paint cells directly; the only state they
//! change is scroll offsets and the click map.
mod ai_chat;
mod ai_studio;
mod chart;
mod dashboard;
mod editor;
mod explorer;
pub mod fx;
mod grid;
mod jobs;
mod logos;
mod overlay;
mod running;
mod setup;
mod table;
pub mod theme;

use crate::app::state::*;
use crate::app::App;
use crate::sql::{Kind, Token};
use crate::util::{self, width};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use theme::Theme;

pub const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];

pub fn spin() -> &'static str {
    SPIN[(util::now_ms() / 80) as usize % SPIN.len()]
}

/// Sleek animated indeterminate progress bar for AI thinking / waiting states.
pub fn pulse_bar(b: &mut Buffer, x: u16, y: u16, w: u16, t: &Theme, accent: Color, moving: bool) {
    if w < 4 || y >= b.area.bottom() {
        return;
    }
    let w_usize = w as usize;
    let bar_len = (w_usize / 4).clamp(4, 14);
    let pos = if moving {
        let cycle = w_usize + bar_len;
        ((util::now_ms() / 55) as usize % cycle.max(1)).saturating_sub(bar_len / 2)
    } else {
        0
    };
    for i in 0..w_usize {
        let hot = moving && i >= pos && i < pos + bar_len;
        let ch = if hot { "━" } else { "─" };
        let col = if hot { accent } else { t.border };
        put(b, x + i as u16, y, 1, ch, t.s(col));
    }
}

/// Renders a collapsible AI thinking disclosure row (`▸ Thinking…` / `▾ Thinking…`).
/// When collapsed, displays a single unobtrusive line with a live tail snippet;
/// when expanded, displays up to `max_lines` of wrapped italic reasoning text.
/// Returns the next available row `y` (equals `y` when no thinking has arrived yet).
#[allow(clippy::too_many_arguments)]
pub fn draw_thinking_box(
    b: &mut Buffer,
    x: u16,
    y: u16,
    w: u16,
    max_lines: u16,
    t: &Theme,
    thinking: &str,
    thought_ms: Option<u64>,
    think_since: Option<std::time::Instant>,
    done: bool,
    expanded: bool,
    key_hint: &str,
) -> u16 {
    if w < 12 || y >= b.area.bottom() {
        return y;
    }
    let clean = thinking.replace('\r', "");
    let has_text = !clean.trim().is_empty();
    if !has_text && thought_ms.is_none() {
        return y;
    }
    let secs = if let Some(ms) = thought_ms {
        ms as f64 / 1000.0
    } else {
        think_since.map_or(0.0, |s| s.elapsed().as_secs_f64())
    };
    let arrow = if expanded { "▾ " } else { "▸ " };
    let hint = if expanded {
        format!("click / {key_hint} to collapse")
    } else {
        format!("click / {key_hint} to expand")
    };
    let hint_w = width(&hint) as u16;
    let right = x + w;
    let hdr_limit = if w > hint_w + 26 {
        put_right(b, x + 22, right, y, &hint, t.s(t.faint)).saturating_sub(2)
    } else {
        right
    };

    let after_hdr = if done {
        let secs_s = format!("{secs:.1}s");
        runs(
            b,
            x,
            y,
            hdr_limit,
            &[
                (arrow, t.s(t.accent2)),
                ("✓ ", t.s(t.good)),
                ("Thought for ", t.s(t.dim)),
                (&secs_s, t.s(t.text)),
            ],
        )
    } else {
        let hdr_time = format!(" · {secs:.1}s");
        runs(
            b,
            x,
            y,
            hdr_limit,
            &[
                (arrow, t.s(t.accent2)),
                ("◈ ", t.s(t.accent2)),
                ("Thinking", t.bold(t.accent2)),
                (&hdr_time, t.s(t.dim)),
            ],
        )
    };

    if !expanded {
        // Show the latest non-empty line as a compact 1-line dim-italic preview right beside the header.
        if let Some(snippet) = clean.lines().rev().map(str::trim).find(|l| !l.is_empty())
            && after_hdr + 6 < hdr_limit
        {
            let avail = hdr_limit.saturating_sub(after_hdr + 3) as usize;
            if avail >= 8 {
                let preview = util::fit(snippet, avail);
                runs(
                    b,
                    after_hdr,
                    y,
                    hdr_limit,
                    &[
                        ("  ", Style::new()),
                        (&preview, t.s(t.faint).add_modifier(Modifier::ITALIC)),
                    ],
                );
            }
        }
        return y + 1;
    }

    let mut cy = y + 1;
    let body_w = w.saturating_sub(2) as usize;
    if has_text && body_w >= 8 && max_lines > 0 {
        let mut lines: Vec<String> = vec![];
        for raw in clean.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            lines.extend(wrap(trimmed, body_w));
        }
        let take = max_lines as usize;
        let skip = lines.len().saturating_sub(take);
        let style = t.s(t.dim).add_modifier(Modifier::ITALIC);
        for l in lines.into_iter().skip(skip) {
            if cy >= b.area.bottom() {
                break;
            }
            put(b, x, cy, 1, "│", t.s(t.border));
            put(b, x + 2, cy, body_w as u16, &l, style);
            cy += 1;
        }
    }
    cy
}

/// Single-line horizontally scrollable text field with partial selection highlight
/// and mouse click/drag hit registration.
pub fn single_field(
    b: &mut Buffer,
    r: Rect,
    t: &Theme,
    i: &crate::app::overlay::Input,
    on: bool,
    hits: &mut Vec<(Rect, Hit)>,
) -> (u16, u16) {
    use unicode_width::UnicodeWidthChar;
    let bg = if on { t.panel } else { t.raised };
    fill(b, r, bg);
    if r.width == 0 || r.height == 0 {
        return (r.x, r.y);
    }
    let before = width(&i.text[..i.cur.min(i.text.len())]);
    let skip = (before + 1).saturating_sub(r.width as usize);
    let sel = i.selection();
    let mut col = 0usize;
    let mut x = r.x;
    let right = r.right();
    for (off, ch) in i.text.char_indices() {
        let cw = ch.width().unwrap_or(0);
        if col + cw <= skip {
            col += cw;
            continue;
        }
        if x >= right {
            break;
        }
        let selected = sel.as_ref().is_some_and(|s| off >= s.start && off < s.end);
        let st = t.s(t.text).bg(if selected { t.sel } else { bg });
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        x = put(b, x, r.y, right.saturating_sub(x), s, st);
        col += cw;
    }
    if on {
        hits.push((r, Hit::TextInput(crate::app::state::TextInputGeo::Single { skip_cols: skip })));
    }
    (r.x + (before - skip.min(before)).min(r.width.saturating_sub(1) as usize) as u16, r.y)
}

/// Word-wrapped, vertically scrollable multi-line text field for AI prompt boxes.
/// Renders collapsed `[[ query1 ]]` / `[[ paste1 ]]` attachments as styled hoverable pills
/// and highlights only the active text selection range (never the whole box on hover).
pub fn multiline_field(
    b: &mut Buffer,
    r: Rect,
    t: &Theme,
    input: &crate::app::overlay::Input,
    placeholder: &str,
    active: bool,
    hits: &mut Vec<(Rect, Hit)>,
) -> (u16, u16) {
    let bg = if active { t.panel } else { t.raised };
    multiline_field_on(b, r, t, bg, input, placeholder, crate::app::state::TextInputTarget::Overlay, hits)
}

/// Like [`multiline_field`], painting onto an explicit background surface `bg`
/// (e.g. a recessed `t.bg` rounded composer card).
#[allow(clippy::too_many_arguments)]
pub fn multiline_field_on(
    b: &mut Buffer,
    r: Rect,
    t: &Theme,
    bg: Color,
    input: &crate::app::overlay::Input,
    placeholder: &str,
    target: crate::app::state::TextInputTarget,
    hits: &mut Vec<(Rect, Hit)>,
) -> (u16, u16) {
    fill(b, r, bg);
    if r.width < 4 || r.height == 0 {
        return (r.x, r.y);
    }
    let inner_w = r.width.saturating_sub(2) as usize;
    let text_rect = Rect { x: r.x + 1, y: r.y, width: inner_w as u16, height: r.height };
    if input.text.is_empty() {
        for (i, line) in wrap(placeholder, inner_w).into_iter().take(r.height as usize).enumerate() {
            put(b, r.x + 1, r.y + i as u16, inner_w as u16, &line, t.s(t.faint).bg(bg));
        }
        hits.push((
            text_rect,
            Hit::TextInput(crate::app::state::TextInputGeo::Multiline { target, wrap_w: inner_w, skip_rows: 0 }),
        ));
        return (r.x + 1, r.y);
    }
    let (lines, (crow, ccol)) = input.wrap_lines(inner_w);
    let vis = r.height as usize;
    let skip = (crow + 1).saturating_sub(vis);
    hits.push((
        text_rect,
        Hit::TextInput(crate::app::state::TextInputGeo::Multiline { target, wrap_w: inner_w, skip_rows: skip }),
    ));
    let right = r.x + 1 + inner_w as u16;
    let sel = input.selection();

    let draw_plain = |b: &mut Buffer, mut cur_x: u16, y: u16, base_byte: usize, chunk: &str| -> u16 {
        let Some(sr) = &sel else {
            return put(b, cur_x, y, right.saturating_sub(cur_x), chunk, t.s(t.text).bg(bg));
        };
        let end_byte = base_byte + chunk.len();
        if sr.end <= base_byte || sr.start >= end_byte {
            return put(b, cur_x, y, right.saturating_sub(cur_x), chunk, t.s(t.text).bg(bg));
        }
        let s0 = sr.start.max(base_byte) - base_byte;
        let s1 = sr.end.min(end_byte) - base_byte;
        if s0 > 0 {
            cur_x = put(b, cur_x, y, right.saturating_sub(cur_x), &chunk[..s0], t.s(t.text).bg(bg));
        }
        if s1 > s0 {
            cur_x = put(b, cur_x, y, right.saturating_sub(cur_x), &chunk[s0..s1], t.s(t.text).bg(t.sel));
        }
        if s1 < chunk.len() {
            cur_x = put(b, cur_x, y, right.saturating_sub(cur_x), &chunk[s1..], t.s(t.text).bg(bg));
        }
        cur_x
    };

    for (row, &(a, z)) in lines.iter().skip(skip).take(vis).enumerate() {
        let y = r.y + row as u16;
        let seg = &input.text[a..z];
        if input.pastes.is_empty() {
            draw_plain(b, r.x + 1, y, a, seg);
        } else {
            let mut cur_x = r.x + 1;
            let mut off = 0usize;
            while off < seg.len() && cur_x < right {
                // Find the earliest paste token occurring in `seg[off..]`.
                let next_pill = input
                    .pastes
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, p)| seg[off..].find(&p.token).map(|pos| (pos, idx, p)))
                    .min_by_key(|x| x.0);
                match next_pill {
                    Some((0, idx, p)) => {
                        let pw = width(&p.token) as u16;
                        let draw_w = pw.min(right.saturating_sub(cur_x));
                        let tok_a = a + off;
                        let tok_b = tok_a + p.token.len();
                        let pill_sel = sel.as_ref().is_some_and(|sr| sr.start < tok_b && sr.end > tok_a);
                        let pill_bg = if pill_sel { t.sel } else { t.raised };
                        let pill_st = if p.is_sql { t.bold(t.accent2).bg(pill_bg) } else { t.bold(t.accent).bg(pill_bg) };
                        put(b, cur_x, y, draw_w, &p.token, pill_st);
                        hits.push((Rect { x: cur_x, y, width: draw_w, height: 1 }, Hit::PasteChip(idx)));
                        cur_x += draw_w;
                        off += p.token.len();
                    }
                    Some((pos, _, _)) => {
                        let chunk = &seg[off..off + pos];
                        cur_x = draw_plain(b, cur_x, y, a + off, chunk);
                        off += pos;
                    }
                    None => {
                        let chunk = &seg[off..];
                        draw_plain(b, cur_x, y, a + off, chunk);
                        break;
                    }
                }
            }
        }
    }
    if lines.len() > vis {
        scrollbar(b, r, t, skip, lines.len());
    }
    let cy = r.y + (crow - skip).min(vis.saturating_sub(1)) as u16;
    let cx = r.x + 1 + (ccol as u16).min(inner_w.saturating_sub(1) as u16);
    (cx, cy)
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
    if r.is_empty() {
        return;
    }
    for y in r.top()..r.bottom() {
        let from = b.index_of(r.x, y);
        for c in &mut b.content[from..from + r.width as usize] {
            c.reset();
            c.set_bg(bg);
        }
    }
}

pub fn tint(b: &mut Buffer, r: Rect, bg: Color) {
    let r = r.intersection(b.area);
    b.set_style(r, Style::new().bg(bg));
}

/// Pane heading: an accent bar when focused, then the title.
pub fn title(b: &mut Buffer, r: Rect, t: &Theme, name: &str, focused: bool) -> u16 {
    title_colored(b, r, t, name, focused, t.accent)
}

/// Pane heading with a custom focused accent bar colour (e.g. Vim mode).
pub fn title_colored(b: &mut Buffer, r: Rect, t: &Theme, name: &str, focused: bool, bar_color: Color) -> u16 {
    let (bar, bc, st) = if focused {
        ("▌", bar_color, t.bold(t.text))
    } else {
        ("▎", t.border, t.s(t.dim))
    };
    put(b, r.x, r.y, 1, bar, t.s(bc));
    put(b, r.x + 2, r.y, r.width.saturating_sub(3), name, st) + 2
}

pub fn scrollbar(b: &mut Buffer, r: Rect, t: &Theme, top: usize, len: usize) {
    let h = r.height as usize;
    if len <= h || h == 0 {
        return;
    }
    let rx = r.right() - 1;
    for i in 0..h {
        put(b, rx, r.y + i as u16, 1, "│", t.s(t.border));
    }
    let size = (h * h / len).max(1);
    let at = top * (h - size) / (len - h).max(1);
    for i in 0..size {
        put(b, rx, r.y + (at + i).min(h - 1) as u16, 1, "▐", t.s(t.dim));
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
    if a >= z || w == 0 {
        return;
    }
    let slice = &sql[a..z];
    let mut i = toks.partition_point(|k| k.end <= a);
    // Fast path: 99.9% of SQL lines are pure ASCII, so batch contiguous token/gap
    // runs into one `put()` call instead of per-character grapheme segmentation.
    if slice.is_ascii() {
        let vis_a = a + skip.min(z - a);
        let vis_z = (vis_a + w as usize).min(z);
        if vis_a >= vis_z {
            return;
        }
        while i < toks.len() && toks[i].end <= vis_a {
            i += 1;
        }
        let mut p = vis_a;
        let plain = t.s(t.text);
        while p < vis_z {
            let (end, st) = match toks.get(i) {
                Some(k) if k.start <= p => {
                    let e = k.end.min(vis_z);
                    if k.end <= vis_z {
                        i += 1;
                    }
                    (e, token_style(t, k.kind))
                }
                Some(k) => (k.start.min(vis_z), plain),
                None => (vis_z, plain),
            };
            if end > p {
                let cx = (p - vis_a) as u16;
                put(b, x + cx, y, (end - p) as u16, &sql[p..end], st);
                p = end;
            }
        }
        return;
    }
    use unicode_segmentation::UnicodeSegmentation;
    let mut col = 0usize;
    for (o, g) in slice.grapheme_indices(true) {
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
    // Rows may still be arriving while the dialog asks about them.
    let have = app.grid().map(|g| g.loaded());
    if let (Some(n), Some(crate::app::overlay::Overlay::Scope(o))) = (have, &mut app.overlay) {
        o.loaded = n;
    }
    let area = f.area();
    app.layout.area = area;
    app.pointer.hits.clear();
    app.frame_no += 1;
    let b = f.buffer_mut();
    fill(b, area, app.theme.bg);
    if area.width < 40 || area.height < 10 {
        put(b, area.x, area.y, area.width, "bqx needs at least 40×10", app.theme.s(app.theme.warn));
        return;
    }
    let body = Rect { y: area.y + 1, height: area.height - 2, ..area };
    let mut main = body;
    // Pinned and with room for it the explorer is a sidebar; otherwise it
    // floats over the page for as long as it has the focus.
    let docked = app.layout.show_explorer && area.width >= 100 && !app.layout.zoom;
    if docked {
        let w = app.layout.explorer_w.unwrap_or((area.width / 5).clamp(28, 44)).min(area.width / 2);
        explorer::draw(b, Rect { width: w, ..body }, app, true);
        app.pointer.hits.push((Rect { x: body.x + w, width: 1, ..body }, Hit::ExplorerEdge));
        main = Rect { x: body.x + w + 1, width: body.width.saturating_sub(w + 1), ..body };
    }
    let mut caret = None;
    if main.width > 0 {
        match app.tab().kind {
            TabKind::Query(_) => caret = query(b, main, app),
            TabKind::Table(_) => table::draw(b, main, app),
            TabKind::Jobs(_) => jobs::draw(b, main, app),
            TabKind::File(_) | TabKind::Catalog(_) => {
                fill(b, main, app.theme.panel);
                let name = if matches!(app.tab().kind, TabKind::File(_)) { "FILE" } else { "TABLES" };
                app.pointer.hits.push((main, Hit::ResultsPane));
                grid::draw(b, main, app, name, true);
            }
            TabKind::Dashboard(_) => dashboard::draw(b, main, app),
        }
    }
    if app.focus == Focus::Explorer && !docked {
        overlay::shade(b, &app.theme);
        caret = None;
        explorer::float(b, body, app);
    }
    top_bar(b, Rect { height: 1, ..area }, app);
    status_bar(b, Rect { y: area.bottom() - 1, height: 1, ..area }, app);
    let mut free = area;
    if let Some(p) = app.prefix.clone() {
        if let Some(rest) = p.strip_prefix(' ') {
            // Messages stay clear of the menu.
            free.height = 2 + key_guide(b, Rect { height: area.height - 1, ..area }, app, rest);
        } else if p == "^w" || p == "^x" {
            chord_guide(b, Rect { height: area.height - 1, ..area }, app, &p);
        }
    }
    if app.overlay.is_some() {
        caret = overlay::draw(b, area, app);
    }
    let modal_full = matches!(
        app.overlay,
        Some(
            crate::app::overlay::Overlay::Help { .. }
                | crate::app::overlay::Overlay::WidgetStudio(_)
                | crate::app::overlay::Overlay::AiDash(_)
                | crate::app::overlay::Overlay::AiSetup(_)
                | crate::app::overlay::Overlay::Setup(_)
                | crate::app::overlay::Overlay::ScriptJobs(_)
                | crate::app::overlay::Overlay::Settings(_)
                | crate::app::overlay::Overlay::Cell(_)
                | crate::app::overlay::Overlay::Facet(_)
        )
    );
    let dup_editor_err = !(app.layout.zoom && app.focus == Focus::Results)
        && app.toast.as_ref().is_some_and(|m| {
            m.tone == Tone::Bad
                && matches!(
                    &app.tabs[app.active].kind,
                    TabKind::Query(q) if matches!(&q.dry, Dry::Err(e, _) if e.trim() == m.text.trim())
                )
        });
    if !modal_full && !dup_editor_err && (app.tutorial.is_none() || app.overlay.is_some()) {
        toast(b, free, app);
    }
    if app.tutorial.is_some() && app.overlay.is_none() {
        tutorial_card(b, area, app);
    }
    hover(b, app);
    if let Some(p) = caret.filter(|_| app.prefix.is_none()) {
        f.set_cursor_position(p);
    }
}

/// Lights up whatever a click would act on.
fn hover(b: &mut Buffer, app: &App) {
    let Some((x, y)) = app.pointer.hover else { return };
    let Some((raw_r, h)) = app.pointer.hits.iter().rev().find(|(r, _)| r.contains((x, y).into())) else { return };
    let r = raw_r.intersection(b.area);
    if r.is_empty() {
        return;
    }
    let t = &app.theme;
    match h {
        Hit::EditorPane
        | Hit::ResultsPane
        | Hit::ExplorerPane
        | Hit::Card
        | Hit::GridCell(..)
        | Hit::Bar(_)
        | Hit::DashWidget(_)
        | Hit::Point(_)
        | Hit::AiChatInput
        | Hit::AiTranscript { .. }
        | Hit::TextInput(..) => {}
        Hit::Splitter | Hit::ExplorerEdge | Hit::HeadEdge(_) => {
            for y in r.top()..r.bottom() {
                for x in r.left()..r.right() {
                    b[(x, y)].set_symbol(if *h == Hit::Splitter { "━" } else { "┃" }).set_fg(t.accent);
                }
            }
            if *h == Hit::Splitter && r.width >= 20 {
                let lbl = " ⋯ drag ⋯ ";
                let lw = width(lbl) as u16;
                let lx = r.x + (r.width.saturating_sub(lw)) / 2;
                put(b, lx, r.y, lw, lbl, t.bold(t.bg).bg(t.accent));
            }
        }
        Hit::PasteChip(idx) => {
            // Highlight the hovered `[[ query1 ]]` pill.
            for y in r.top()..r.bottom() {
                for x in r.left()..r.right() {
                    let c = &mut b[(x, y)];
                    c.set_fg(t.bg).set_bg(t.accent2);
                    c.modifier.insert(Modifier::BOLD);
                }
            }
            if let Some(att) = app.active_paste_attachment(*idx) {
                draw_paste_preview(b, r, t, att);
            }
        }
        _ => {
            for y in r.top()..r.bottom() {
                for x in r.left()..r.right() {
                    let c = &mut b[(x, y)];
                    if c.bg == t.panel || c.bg == t.raised || c.bg == t.bg || c.bg == t.line {
                        c.set_bg(t.hover);
                    } else {
                        c.modifier.insert(Modifier::UNDERLINED);
                    }
                }
            }
        }
    }
}

/// Renders a floating formatted SQL / text preview popover anchored beside a
/// hovered `[[ query1 ]]` / `[[ paste1 ]]` placeholder pill.
fn draw_paste_preview(b: &mut Buffer, chip: Rect, t: &Theme, att: &crate::app::overlay::PasteAttachment) {
    let area = b.area;
    let w = area.width.saturating_sub(6).clamp(50, 92);
    let inner_w = w.saturating_sub(4) as usize;
    let formatted = if att.is_sql {
        crate::sql::readable(&att.content, inner_w).into_owned()
    } else {
        att.content.clone()
    };
    let all_lines: Vec<String> = if att.is_sql {
        formatted.lines().map(String::from).collect()
    } else {
        formatted.lines().flat_map(|l| wrap(l, inner_w)).collect()
    };
    let max_body = (area.height / 2).clamp(5, 13) as usize;
    let body_h = all_lines.len().clamp(1, max_body) as u16;
    let hidden = all_lines.len().saturating_sub(max_body);
    let card_h = body_h + 6 + u16::from(hidden > 0);
    // Prefer placing right below the pill; flip above if not enough room below.
    let space_below = area.bottom().saturating_sub(chip.bottom() + 2);
    let py = if space_below >= card_h {
        chip.bottom() + 1
    } else if chip.y > card_h {
        chip.y - card_h - 1
    } else {
        area.bottom().saturating_sub(card_h + 1).max(area.y + 1)
    };
    let px = chip.x.min(area.right().saturating_sub(w + 1)).max(area.x + 1);
    let pr = Rect { x: px, y: py, width: w.min(area.right().saturating_sub(px)), height: card_h.min(area.bottom().saturating_sub(py)) };
    if pr.width < 20 || pr.height < 6 {
        return;
    }
    fill(b, pr, t.raised);
    for x in pr.x..pr.right() {
        put(b, x, pr.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    let kind_lbl = if att.is_sql { "Formatted SQL" } else { "Pasted text" };
    let hdr = format!("{}  ·  {}", att.token, kind_lbl);
    put(b, pr.x + 2, pr.y + 1, pr.width.saturating_sub(4), &hdr, t.bold(t.accent2));
    let n_lines = all_lines.len();
    let meta = format!("{n_lines} line{} · {}", if n_lines == 1 { "" } else { "s" }, util::bytes(att.content.len() as u64));
    put_right(b, pr.x + 24, pr.right().saturating_sub(2), pr.y + 1, &meta, t.s(t.dim));

    let body_r = Rect { x: pr.x + 2, y: pr.y + 3, width: pr.width.saturating_sub(4), height: body_h.min(pr.height.saturating_sub(5)) };
    if att.is_sql {
        sql_block(b, body_r, t, &formatted, 0);
    } else {
        for (i, line) in all_lines.iter().take(body_r.height as usize).enumerate() {
            put(b, body_r.x, body_r.y + i as u16, body_r.width, line, t.s(t.text));
        }
    }
    if hidden > 0 && body_r.bottom() + 1 < pr.bottom() {
        put(b, pr.x + 2, body_r.bottom(), pr.width.saturating_sub(4), &format!("… +{hidden} more line{}", if hidden == 1 { "" } else { "s" }), t.s(t.faint));
    }
    let fy = pr.bottom().saturating_sub(2);
    if fy > body_r.y {
        put(b, pr.x + 2, fy, pr.width.saturating_sub(4), "Click chip to copy formatted text · Backspace removes chip", t.s(t.dim));
    }
}

/// The keys that can follow Space, grouped like a menu. Returns its top row.
fn key_guide(b: &mut Buffer, area: Rect, app: &mut App, typed: &str) -> u16 {
    use crate::app::action::{LEADERS, SPECS};
    let t = app.theme;
    let mut v: Vec<(char, String, bool)> = vec![];
    for s in SPECS.iter().filter(|s| !s.leader.is_empty() && s.leader.starts_with(typed)) {
        let rest = &s.leader[typed.len()..];
        let c = rest.chars().next().unwrap_or(' ');
        if rest.chars().count() == 1 {
            // The heading says AI already.
            v.push((c, if typed == "a" { s.name.trim_start_matches("AI: ") } else { s.name }.into(), false));
        } else if !v.iter().any(|x| x.0 == c) {
            let n = LEADERS.iter().find(|l| l.0 == c).map_or("", |l| l.1);
            v.push((c, format!("{n} …"), true));
        }
    }
    let group = |x: &(char, String, bool)| LEADERS.iter().position(|l| x.2 && l.0 == x.0).unwrap_or(LEADERS.len());
    v.sort_by_key(|x| (group(x), x.0.to_ascii_lowercase()));
    let inner_w = area.width.saturating_sub(4);
    let cols = (inner_w / 42).clamp(1, 4) as usize;
    let rows = v.len().div_ceil(cols).max(1);
    let key_str = |c: char| if c == ' ' { "Space".to_string() } else { c.to_string() };
    // Size each column proportionally to its actual content so narrow group columns
    // don't leave a blank chasm while wider action descriptions get clipped.
    let mut col_key_w = vec![1usize; cols];
    let mut col_need = vec![0usize; cols];
    for (i, (c, n, _)) in v.iter().enumerate() {
        let ci = i / rows;
        let kw = width(&key_str(*c));
        col_key_w[ci] = col_key_w[ci].max(kw);
        col_need[ci] = col_need[ci].max(kw + 2 + width(n) + 3);
    }
    let total_need: usize = col_need.iter().sum();
    let avail = inner_w as usize;
    let mut col_w = vec![0u16; cols];
    if total_need <= avail {
        let extra = (avail - total_need) / cols;
        for ci in 0..cols {
            col_w[ci] = (col_need[ci] + extra.min(10)) as u16;
        }
    } else {
        for ci in 0..cols {
            let share = (col_need[ci] * avail / total_need.max(1)).max(16);
            col_w[ci] = share as u16;
        }
        let sum: u16 = col_w.iter().sum();
        if sum > inner_w {
            let mut over = sum - inner_w;
            for cw in col_w.iter_mut().rev() {
                let cut = over.min(cw.saturating_sub(14));
                *cw -= cut;
                over -= cut;
            }
        }
    }
    let mut col_x = vec![area.x + 2; cols];
    for ci in 1..cols {
        col_x[ci] = col_x[ci - 1] + col_w[ci - 1];
    }
    let h = rows as u16 + 3;
    let r = Rect { x: area.x, y: area.bottom().saturating_sub(h), width: area.width, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.raised));
    }
    let name = LEADERS.iter().find(|l| typed.starts_with(l.0)).map_or("", |l| l.1);
    runs(b, r.x + 2, r.y + 1, r.right(), &[("Space ", t.bold(t.accent)), (typed, t.bold(t.accent)), (if name.is_empty() { "" } else { "  " }, t.s(t.dim)), (name, t.s(t.dim))]);
    put_right(b, r.x + 30, r.right() - 2, r.y + 1, "Esc cancels", t.s(t.faint));
    for (i, (c, n, group)) in v.iter().enumerate() {
        let ci = i / rows;
        let ri = i % rows;
        let cx = col_x[ci];
        let cy = r.y + 2 + ri as u16;
        let cw = col_w[ci];
        let k = key_str(*c);
        let kw = col_key_w[ci];
        let pad = " ".repeat(kw.saturating_sub(width(&k)) + 2);
        let desc_room = (cw as usize).saturating_sub(kw + 4).max(4);
        let desc = util::fit(n, desc_room);
        runs(b, cx, cy, (cx + cw).min(r.right().saturating_sub(1)), &[(&k, t.bold(if *group { t.accent2 } else { t.accent })), (&pad, Style::new()), (&desc, t.s(if *group { t.accent2 } else { t.text }))]);
        app.pointer.hits.push((Rect { x: cx, y: cy, width: cw.saturating_sub(2), height: 1 }, Hit::Leader(*c)));
    }
    r.y
}

/// Helix-style compact bottom-right Which-Key card for `Ctrl+W` and `Ctrl+X` chords.
fn chord_guide(b: &mut Buffer, area: Rect, app: &App, prefix: &str) {
    let t = app.theme;
    let items: &[(&str, &str)] = match prefix {
        "^w" => &[
            ("h / j / k / l", "move focus across panes"),
            ("w", "cycle focus"),
            ("z", "zoom active pane"),
            ("c", "close tab"),
            ("v / s", "toggle explorer / split"),
        ],
        "^x" => &[("Ctrl+E", "open query in $EDITOR")],
        _ => return,
    };
    let w = 40u16.min(area.width.saturating_sub(2));
    let h = (items.len() as u16 + 3).min(area.height.saturating_sub(2));
    let r = Rect { x: area.right().saturating_sub(w + 1), y: area.bottom().saturating_sub(h), width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    let hdr = if prefix == "^w" { "Ctrl+W  window" } else { "Ctrl+X  editor" };
    put(b, r.x + 2, r.y + 1, w.saturating_sub(14), hdr, t.bold(t.accent2));
    put_right(b, r.x + 16, r.right() - 2, r.y + 1, "Esc", t.s(t.faint));
    for (i, (k, desc)) in items.iter().enumerate() {
        let cy = r.y + 2 + i as u16;
        if cy >= r.bottom() {
            break;
        }
        runs(b, r.x + 2, cy, r.right() - 1, &[(*k, t.bold(t.accent)), ("  ", Style::new()), (*desc, t.s(t.text))]);
    }
}

fn query(b: &mut Buffer, r: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme;
    let (mut top, mut bottom) = (r, Rect::default());
    let has = app.q().is_some_and(|q| !matches!(q.state, RunState::Idle) || q.bottom == BottomView::Ai);
    if app.layout.zoom && app.focus == Focus::Results {
        (top, bottom) = (Rect::default(), r);
    } else if !app.layout.zoom {
        // Until something has run, the editor gets most of the room.
        let share = if has || app.layout.split_set { app.layout.split } else { 60 };
        let mut h = r.height * share / 100;
        if has && !app.layout.split_set {
            // Short queries hand their unused lines to the results.
            let lines = app.q().map_or(0, |q| q.ed.height(200)) as u16;
            h = h.min((lines + 4).max(8));
        }
        let h = h.max(4).min(r.height.saturating_sub(4));
        top.height = h;
        bottom = Rect { y: r.y + h, height: r.height - h, ..r };
    }
    let mut caret = None;
    if top.height > 0 {
        // On-demand Schema sidebar (off by default; toggle via `Schema` pill or Action::Columns).
        if top.width >= 100 && top.height >= 6 && app.layout.show_columns {
            let side = app.scope_tables();
            let w = 38;
            top.width -= w;
            columns(b, Rect { x: top.right(), width: w, ..top }, app, &side);
        }
        caret = editor::draw(b, top, app);
    }
    if bottom.height > 0 {
        if top.height > 0 && bottom.y < b.area.bottom() {
            // A thin seam separates the panes and is the drag handle.
            for x in bottom.x..bottom.right().min(b.area.right()) {
                b[(x, bottom.y)].set_symbol("▔").set_fg(t.bg).set_bg(t.panel);
            }
        }
        fill(b, bottom, t.panel);
        if top.height > 0 && bottom.y < b.area.bottom() {
            for x in bottom.x..bottom.right().min(b.area.right()) {
                b[(x, bottom.y)].set_symbol("▀").set_fg(t.bg).set_bg(t.panel);
            }
            app.pointer.hits.push((Rect { height: 1, ..bottom }, Hit::Splitter));
            bottom.y += 1;
            bottom.height -= 1;
        }
        app.pointer.hits.push((bottom, Hit::ResultsPane));
        if let Some(c) = grid::results(b, bottom, app) {
            caret = Some(c);
        }
    }
    // The popup may extend over the results pane, so it is painted last.
    if top.height > 0 {
        editor::popup(b, r, app);
    }
    caret
}

/// Compact type label for the Schema sidebar so names & markers stay uncluttered.
fn short_type(ty: &str) -> String {
    match ty.to_ascii_lowercase().as_str() {
        "string" => "str".into(),
        "int64" => "int".into(),
        "float64" => "flt".into(),
        "numeric" | "bignumeric" => "num".into(),
        "timestamp" => "ts".into(),
        "datetime" => "dt".into(),
        "geography" => "geo".into(),
        "struct" | "record" => "rec".into(),
        s if s.starts_with("array<") => "arr".into(),
        other => other.to_string(),
    }
}

/// On-demand Schema sidebar: aligned header, collapsible tinted table strips,
/// shared join-key (`↔`), in-query (`●`), partition (`◷`) & cluster (`◈`) markers,
/// and 1-click column insertion.
fn columns(b: &mut Buffer, r: Rect, app: &mut App, tables: &[crate::bq::types::TableRef]) {
    let t = app.theme;
    fill(b, r, t.panel);
    for y in r.y..r.bottom() {
        put(b, r.x, y, 1, "│", t.s(t.border));
    }
    if r.width < 14 || r.height < 3 {
        return;
    }
    let (x, right) = (r.x + 2, r.right() - 1);
    let mut hits = vec![];

    // Row 0: Aligned panel header (`SCHEMA (N)       click to insert  ×`)
    let mut hx = put(b, x, r.y, right.saturating_sub(x), "SCHEMA", t.bold(t.text));
    if !tables.is_empty() {
        hx = put(b, hx, r.y, right.saturating_sub(hx), &format!(" ({})", tables.len()), t.s(t.accent2));
    }
    let close_x = right.saturating_sub(3);
    if close_x > hx + 1 {
        put(b, close_x, r.y, 3, " × ", t.s(t.dim));
        hits.push((Rect { x: close_x, y: r.y, width: 3, height: 1 }, Hit::Do(crate::app::Action::Columns)));
        if !tables.is_empty() && close_x > hx + 17 {
            put_right(b, hx + 2, close_x.saturating_sub(1), r.y, "click to insert", t.s(t.faint));
        }
    }

    if tables.is_empty() {
        if r.height >= 4 {
            let msg = "Reference a table in FROM or JOIN to inspect its columns here.";
            for (i, l) in wrap(msg, r.width.saturating_sub(4) as usize).into_iter().take(3).enumerate() {
                put(b, x, r.y + 2 + i as u16, r.width.saturating_sub(3), &l, t.s(t.faint));
            }
        }
        app.pointer.hits.extend(hits);
        return;
    }

    let tab_id = app.tabs[app.active].id;
    let ver = app.q().map_or(0, |q| q.ed.version);
    if app.layout.cols_used.0 != tab_id || app.layout.cols_used.1 != ver {
        let used = app.q().map_or_else(Default::default, |q| {
            let word = |k: &&crate::sql::Token| !matches!(k.kind, crate::sql::Kind::Punct | crate::sql::Kind::Op | crate::sql::Kind::Comment);
            q.ed.toks().iter().filter(word).map(|k| util::word_key(k.text(q.ed.text()).trim_matches('`'))).collect()
        });
        app.layout.cols_used = (tab_id, ver, used);
    }
    let used = &app.layout.cols_used.2;

    // Detect columns shared across 2+ tables in the query (`↔` join-key hint!).
    let mut col_tables: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    if tables.len() >= 2 {
        for tr in tables {
            let Some(info) = app.cat.infos.get(&app.cat.concrete(tr)) else { continue };
            let mut uniq = std::collections::HashSet::new();
            for f in &info.fields {
                if uniq.insert(f.name.to_ascii_lowercase()) {
                    *col_tables.entry(f.name.to_ascii_lowercase()).or_insert(0) += 1;
                }
            }
        }
    }

    // Reserve 1 blank breathing row below the SCHEMA header.
    let body_top = r.y + 2;
    let avail_h = r.bottom().saturating_sub(body_top);
    if avail_h == 0 {
        app.pointer.hits.extend(hits);
        return;
    }

    // Allocate vertical height fairly across tables: collapsed tables take 1 row (+ gap),
    // expanded tables share remaining rows with short tables donating spare height.
    let collapsed: Vec<bool> = tables.iter().map(|tr| app.layout.collapsed_tables.contains(&tr.full())).collect();
    let gaps = tables.len().saturating_sub(1) as u16;
    let mut heights = vec![1u16; tables.len()];
    let mut left_h = avail_h.saturating_sub(gaps);
    for (i, &is_col) in collapsed.iter().enumerate() {
        if is_col {
            heights[i] = 1;
            left_h = left_h.saturating_sub(1);
        }
    }
    let mut exp_order: Vec<usize> = (0..tables.len()).filter(|&i| !collapsed[i]).collect();
    let need = |tr: &crate::bq::types::TableRef| app.cat.infos.get(&app.cat.concrete(tr)).map_or(2, |i| i.fields.len() as u16 + 1);
    exp_order.sort_by_key(|&i| need(&tables[i]));
    for (k, &i) in exp_order.iter().enumerate() {
        let share = left_h / (exp_order.len() - k) as u16;
        let h = need(&tables[i]).min(share.max(1));
        heights[i] = h;
        left_h = left_h.saturating_sub(h);
    }

    let mut y = body_top;
    for (n, tr) in tables.iter().enumerate() {
        if y >= r.bottom() {
            break;
        }
        if n > 0 {
            y += 1; // 1-row breathing gap between tables
            if y >= r.bottom() {
                break;
            }
        }
        let end = (y + heights[n]).min(r.bottom());
        let is_col = collapsed[n];
        let info = app.cat.infos.get(&app.cat.concrete(tr));

        // Tinted collapsible table header strip (`▾ fct_customer_daily   411 KB`)
        let hdr_r = Rect { x: r.x + 1, y, width: r.width.saturating_sub(1), height: 1 };
        fill(b, hdr_r, t.raised);
        let arrow = if is_col { "▸ " } else { "▾ " };
        let meta = match info {
            Some(i) if is_col => format!("{} cols · {}", i.fields.len(), if i.previewable() { util::bytes(i.bytes) } else { "view".into() }),
            Some(i) => if i.previewable() { util::bytes(i.bytes) } else { "view".into() },
            None => "loading…".into(),
        };
        let mx = put_right(b, x + 6, right, y, &meta, t.s(t.dim).bg(t.raised));
        let tx = put(b, x, y, 2, arrow, t.s(t.accent2).bg(t.raised));
        put(b, tx, y, mx.saturating_sub(tx + 1), &util::fit(&tr.table, mx.saturating_sub(tx + 1) as usize), t.bold(t.accent).bg(t.raised));
        hits.push((hdr_r, Hit::SchemaTable(tr.full())));
        y += 1;

        if is_col {
            continue;
        }
        let Some(i) = info else { continue };

        // Sort columns: in-query (`●`) first, then shared join keys (`↔`), then table order.
        let mut ordered: Vec<&crate::bq::types::Field> = Vec::with_capacity(i.fields.len());
        let mut in_q = Vec::new();
        let mut shared = Vec::new();
        let mut rest = Vec::new();
        for f in &i.fields {
            let fl = f.name.to_ascii_lowercase();
            if used.contains(&util::word_key(&f.name)) {
                in_q.push(f);
            } else if col_tables.get(&fl).copied().unwrap_or(0) >= 2 {
                shared.push(f);
            } else {
                rest.push(f);
            }
        }
        ordered.extend(in_q);
        ordered.extend(shared);
        ordered.extend(rest);

        let total = ordered.len();
        for (k, f) in ordered.iter().enumerate() {
            if y >= end {
                break;
            }
            if y + 1 == end && k + 1 < total {
                put(b, x + 2, y, right.saturating_sub(x + 2), &format!("+{} more", total - k), t.s(t.faint));
                break;
            }
            let fl = f.name.to_ascii_lowercase();
            let is_used = used.contains(&util::word_key(&f.name));
            let is_join = col_tables.get(&fl).copied().unwrap_or(0) >= 2;
            let is_part = i.partition.as_ref().is_some_and(|p| p.0 == f.name);
            let is_clust = i.clustering.iter().any(|c| c == &f.name);

            let (mark, mst) = if is_used {
                ("●", t.s(t.accent2))
            } else if is_join {
                ("↔", t.s(t.good))
            } else {
                (" ", t.s(t.faint))
            };
            put(b, x, y, 1, mark, mst);

            let ty = short_type(&f.type_label());
            let nx = put_right(b, x + 6, right, y, &util::fit(&ty, 10), t.s(t.ty));
            let name_st = if is_used {
                t.bold(t.text)
            } else if is_join || is_part || is_clust {
                t.s(t.text)
            } else {
                t.s(t.dim)
            };
            let badge_room = u16::from(is_part || is_clust) * 2;
            let max_nw = nx.saturating_sub(x + 2 + badge_room + 1);
            let e = put(b, x + 2, y, max_nw, &util::fit(&f.name, max_nw as usize), name_st);
            if is_part {
                put(b, e + 1, y, 1, "◷", t.s(t.warn));
            } else if is_clust {
                put(b, e + 1, y, 1, "◈", t.s(t.accent2));
            }
            hits.push((Rect { x: r.x + 1, y, width: r.width.saturating_sub(1), height: 1 }, Hit::Insert(tr.clone(), f.name.clone())));
            y += 1;
        }
        y = end;
    }
    app.pointer.hits.extend(hits);
}

fn top_bar(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme;
    let hover = app.pointer.hover;
    let is_hov = |rx: u16, rw: u16| hover.is_some_and(|(hx, hy)| hy == r.y && hx >= rx && hx < rx + rw);

    let mut x = runs(
        b,
        r.x + 1,
        r.y,
        r.right(),
        &[("▰", t.s(t.accent2)), ("▰ ", t.s(t.accent)), ("bqx", t.bold(t.text)), (" ", Style::new())],
    );

    // Compact left icon buttons (`≡` Explore, `⊞` Dashboards) keep mouse entry points
    // 1 click away (hover coach reveals labels & shortcuts) while reclaiming ~21 cols for tabs.
    let on_exp = app.focus == Focus::Explorer;
    let ex_w = 3u16;
    let ex_st = if on_exp {
        t.bold(t.bg).bg(t.accent)
    } else if is_hov(x, ex_w) {
        t.s(t.accent).bg(t.sel)
    } else {
        t.s(t.accent).bg(t.raised)
    };
    let bx = x;
    x = put(b, x, r.y, ex_w, " ≡ ", ex_st);
    app.pointer.hits.push((Rect { x: bx, width: ex_w, ..r }, Hit::Do(crate::app::action::Action::FocusExplorer)));

    if r.width >= 60 {
        x += 1;
        let on_board = matches!(app.tabs[app.active].kind, TabKind::Dashboard(_));
        let dw = 3u16;
        let db_st = if on_board {
            t.bold(t.bg).bg(t.accent2)
        } else if is_hov(x, dw) {
            t.s(t.accent2).bg(t.sel)
        } else {
            t.s(t.dim).bg(t.raised)
        };
        let dx = x;
        x = put(b, x, r.y, dw, " ⊞ ", db_st);
        app.pointer.hits.push((Rect { x: dx, width: dw, ..r }, Hit::Do(crate::app::action::Action::Dashboards)));
    }
    if app.active == 0 {
        x += 2;
    } else {
        x = put(b, x, r.y, 3, " │ ", t.s(t.border));
    }

    // Right-aligned context pills: quiet elevated Project badge so `▶ Run` below stands
    // alone as the primary CTA; turns high-contrast amber only when no project is set.
    let (pw, px) = if app.project.is_empty() {
        let lbl = " ◆ choose project ";
        let pw = width(lbl) as u16;
        let px = r.right().saturating_sub(pw + 1);
        put(b, px, r.y, pw, lbl, t.bold(t.bg).bg(t.warn));
        (pw, px)
    } else {
        let name = util::fit(&app.project, 26);
        let lbl = format!(" ◆ {name} ▾ ");
        let pw = width(&lbl) as u16;
        let px = r.right().saturating_sub(pw + 1);
        let pbg = if is_hov(px, pw) { t.sel } else { t.raised };
        runs(
            b,
            px,
            r.y,
            px + pw,
            &[(" ◆ ", t.s(t.accent).bg(pbg)), (name.as_str(), t.s(t.text).bg(pbg)), (" ▾ ", t.s(t.faint).bg(pbg))],
        );
        (pw, px)
    };
    app.pointer.hits.push((Rect { x: px, width: pw, ..r }, Hit::Project));

    // Zero-clutter workspace pill + k9s-style `RO` safety posture pill beside project badge.
    let mut right = px.saturating_sub(1);
    if app.cfg.read_only_guard && r.width >= 68 {
        let ro_lbl = " RO ";
        let rw = width(ro_lbl) as u16;
        if right > x + rw + 10 {
            let rx = right.saturating_sub(rw);
            let rbg = if is_hov(rx, rw) { t.hover } else { t.raised };
            put(b, rx, r.y, rw, ro_lbl, t.bold(t.good).bg(rbg));
            app.pointer.hits.push((Rect { x: rx, width: rw, ..r }, Hit::Do(crate::app::action::Action::Config)));
            right = rx.saturating_sub(1);
        }
    }
    if (app.workspace != "default" || app.workspace_count > 1) && r.width >= 76 {
        let ws = util::fit(&app.workspace, 14);
        let ws_lbl = format!(" ◈ {ws} ▾ ");
        let ww = width(&ws_lbl) as u16;
        if right > x + ww + 12 {
            let wx = right.saturating_sub(ww);
            let wbg = if is_hov(wx, ww) { t.sel } else { t.raised };
            runs(
                b,
                wx,
                r.y,
                wx + ww,
                &[(" ◈ ", t.s(t.accent2).bg(wbg)), (ws.as_str(), t.s(t.accent2).bg(wbg)), (" ▾ ", t.s(t.faint).bg(wbg))],
            );
            app.pointer.hits.push((Rect { x: wx, width: ww, ..r }, Hit::Do(crate::app::action::Action::Workspaces)));
            right = wx.saturating_sub(1);
        }
    }

    // Active tab leading accent colour reflects Vim mode when editing, or teal on dashboards.
    let active_accent = match &app.tabs[app.active].kind {
        TabKind::Dashboard(_) => t.accent2,
        TabKind::Query(q) if app.focus == Focus::Editor && app.overlay.is_none() && q.ed.vim.on => t.vim_mode(q.ed.vim.mode),
        _ => t.accent,
    };

    struct TabMeta {
        num: String,
        mark: &'static str,
        mark_color: Option<Color>,
        title: String,
        body_w: u16,
    }
    let metas: Vec<TabMeta> = app
        .tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| {
            let (mark, mark_color) = match &tab.kind {
                TabKind::Query(q) => {
                    let dirty = q.file_path.is_some() && q.saved_version.is_some_and(|v| v != q.ed.version);
                    match q.state {
                        RunState::Running { .. } => (spin(), Some(t.warn)),
                        RunState::Failed(_) => ("●", Some(t.bad)),
                        _ if dirty => ("●", Some(t.warn)),
                        RunState::Done => ("●", Some(t.good)),
                        RunState::Idle => ("", None),
                    }
                }
                TabKind::Dashboard(_) => ("⊞", Some(t.accent2)),
                TabKind::Table(_) | TabKind::Catalog(_) => ("▦", Some(t.dim)),
                TabKind::Jobs(_) => ("◷", Some(t.dim)),
                TabKind::File(_) => ("▤", Some(t.dim)),
            };
            let num = (i + 1).to_string();
            let title = util::fit(&tab.title, 22);
            let mark_w = if mark.is_empty() { 0 } else { width(mark) + 1 };
            // `▎` / ` ` + num + ` ` + [mark + ` `] + title + ` `
            let body_w = (1 + num.len() + 1 + mark_w + width(&title) + 1) as u16;
            TabMeta { num, mark, mark_color, title, body_w }
        })
        .collect();

    // Drop tabs from the left until the active tab fits cleanly.
    let mut first = 0;
    while first < app.active
        && x as usize + metas[first..=app.active].iter().map(|m| m.body_w as usize + 3).sum::<usize>() > right as usize
    {
        first += 1;
    }
    if first > 0 {
        x = put(b, x, r.y, 2, "‹ ", t.s(t.dim));
    }

    for (i, m) in metas.iter().enumerate().skip(first) {
        let is_act = i == app.active;
        let close_w: u16 = 2;
        if x + m.body_w > right {
            put(b, x.min(right), r.y, 1, "›", t.s(t.dim));
            break;
        }
        let hovered = is_hov(x, m.body_w + close_w);
        let shut = (is_act || hovered) && x + m.body_w + close_w <= right;
        let bg = if is_act { t.panel } else if hovered { t.line } else { t.bg };
        let mut cx = x;
        if is_act {
            cx = put(b, cx, r.y, 1, "▎", t.s(active_accent).bg(bg));
        } else {
            cx = put(b, cx, r.y, 1, " ", Style::new().bg(bg));
        }
        cx = put(b, cx, r.y, m.num.len() as u16 + 1, &format!("{} ", m.num), t.s(t.faint).bg(bg));
        if !m.mark.is_empty() {
            let mc = m.mark_color.unwrap_or(t.dim);
            cx = put(b, cx, r.y, width(m.mark) as u16 + 1, &format!("{} ", m.mark), t.s(mc).bg(bg));
        }
        let title_st = if is_act {
            t.bold(t.text).bg(bg)
        } else if hovered {
            t.s(t.text).bg(bg)
        } else {
            t.s(t.dim).bg(bg)
        };
        let rem = (x + m.body_w).saturating_sub(cx);
        put(b, cx, r.y, rem, &format!("{} ", m.title), title_st);
        app.pointer.hits.push((Rect { x, width: m.body_w, ..r }, Hit::Tab(i)));

        let mut next_x = x + m.body_w;
        if shut {
            let x_hov = is_hov(next_x, close_w);
            let x_st = t.s(if x_hov { t.bad } else { t.faint }).bg(bg);
            put(b, next_x, r.y, close_w, "× ", x_st);
            app.pointer.hits.push((Rect { x: next_x, width: close_w, ..r }, Hit::CloseTab(i)));
            next_x += close_w;
        }

        // Quiet hairline separator between inactive tabs; skip directly adjacent to active tab.
        let next_is_active = i + 1 == app.active;
        let has_more = i + 1 < metas.len();
        if !is_act && !next_is_active && has_more && next_x + 1 < right {
            put(b, next_x, r.y, 1, "│", t.s(t.border));
            next_x += 1;
        }
        x = next_x;
    }

    if x + 3 < right {
        let plus_st = if is_hov(x, 3) { t.s(t.text).bg(t.line) } else { t.s(t.faint) };
        put(b, x, r.y, 3, " + ", plus_st);
        app.pointer.hits.push((Rect { x, width: 3, ..r }, Hit::NewTab));
    }
}

fn status_bar(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme;
    // Full-width anchored surface separates app telemetry cleanly from editor/grid content.
    fill(b, r, t.line);
    let hover = app.pointer.hover;
    let is_hov = |rx: u16, rw: u16| hover.is_some_and(|(hx, hy)| hy == r.y && hx >= rx && hx < rx + rw);

    let mut x = r.x;
    let editing = app.focus == Focus::Editor;
    if let Some(q) = app.q()
        && editing
    {
        let vim_on = q.ed.vim.on;
        let mc = t.vim_mode(q.ed.vim.mode);
        if vim_on {
            let m = format!(" {} ", q.ed.vim.label());
            let mw = width(&m) as u16;
            x = put(b, x, r.y, mw, &m, t.bold(t.bg).bg(mc));
        }
        // Cursor line:col (or Visual selection count) sits flush next to the mode badge.
        let (pos, pos_st) = match q.ed.selection() {
            Some(_) if q.ed.in_block() => (format!(" {} lines ", q.ed.block_area().map_or(0, |a| a.0.count())), t.bold(mc).bg(t.raised)),
            Some(s) => (format!(" {} sel ", s.len()), t.bold(mc).bg(t.raised)),
            None => (format!(" {}:{} ", q.ed.line_of(q.ed.cur) + 1, q.ed.col_of(q.ed.cur) + 1), t.s(t.text).bg(t.raised)),
        };
        let pw = width(&pos) as u16;
        if x + pw < r.right() {
            x = put(b, x, r.y, pw, &pos, pos_st);
        }
        x += 1;
    } else {
        // Consistent flush-left context badge + position telemetry in every non-editor pane.
        let (badge, bcol, meta, ty_tag): (&str, Color, String, Option<String>) = match (app.focus, &app.tabs[app.active].kind) {
            (Focus::Explorer, _) => (" EXPLORER ", t.accent, format!(" {} items ", app.explorer.nodes.len()), None),
            (_, TabKind::Dashboard(d)) => {
                let n = d.def.widgets.len();
                (" BOARD ", t.accent2, format!(" {n}w · {} ", d.def.date_range), None)
            }
            (_, TabKind::Jobs(j)) => (" JOBS ", t.accent, format!(" {} jobs ", j.jobs.len()), None),
            (_, TabKind::Table(tb)) if tb.page != TablePage::Preview || tb.grid.is_none() => {
                let pg = match tb.page {
                    TablePage::Schema => "Schema",
                    TablePage::Preview => "Preview",
                    TablePage::Details => "Details",
                    TablePage::Lineage => "Lineage",
                };
                (" TABLE ", t.accent2, format!(" {pg} "), None)
            }
            (_, TabKind::Query(q)) if q.bottom == BottomView::Ai => {
                let n = q.ai_thread.turns.len();
                let mode = if q.ai_thread.typing { "typing" } else { "browse" };
                let meta = if n > 0 { format!(" {n} turn{} · {mode} ", if n == 1 { "" } else { "s" }) } else { format!(" {mode} ") };
                (" AI CHAT ", t.accent2, meta, None)
            }
            (_, TabKind::Query(q)) if q.bottom == BottomView::Plan => (" PLAN ", t.accent, String::new(), None),
            _ => {
                if let Some(g) = app.grid() {
                    let s = g.top();
                    let vis_cols = s.visible();
                    let rows_n = s.rows.len();
                    let cur_r = if rows_n == 0 { 0 } else { (s.row + 1).min(rows_n) };
                    let cur_c = if vis_cols.is_empty() { 0 } else { (s.col + 1).min(vis_cols.len()) };
                    let ty = s.src().and_then(|src| s.frame.fields.get(src)).map(|f| f.type_label());
                    let m = if s.chart.is_some() {
                        format!(" {} pts ", util::count(s.frame.len as u64))
                    } else {
                        format!(" {}/{} · c{}/{} ", util::count(cur_r as u64), util::count(rows_n as u64), cur_c, vis_cols.len())
                    };
                    (" RESULTS ", t.accent, m, ty)
                } else {
                    (" RESULTS ", t.accent, String::new(), None)
                }
            }
        };
        let bw = width(badge) as u16;
        if x + bw < r.right() {
            x = put(b, x, r.y, bw, badge, t.bold(t.bg).bg(bcol));
        }
        if !meta.is_empty() {
            let mw = width(&meta) as u16;
            if x + mw < r.right() {
                x = put(b, x, r.y, mw, &meta, t.s(t.text).bg(t.raised));
            }
        }
        if let Some(ty) = ty_tag
            && r.width >= 108
        {
            let tl = format!("{} ", ty.to_lowercase());
            let tw = width(&tl) as u16;
            if x + tw + 24 < r.right() {
                x = put(b, x, r.y, tw, &tl, t.s(t.ty).bg(t.raised));
            }
        }
        x += 1;
    }
    if let Some((c, _)) = &app.macros.recording {
        let lbl = format!(" ● rec {c} ");
        let lw = width(&lbl) as u16;
        x = put(b, x, r.y, lw, &lbl, t.bold(t.bg).bg(t.bad)) + 1;
    }

    // Right-aligned clickable telemetry segments (lualine style).
    let mut right = r.right();

    // 1. Daily spend pill (click opens Jobs & spend history).
    {
        let spend = util::cost(app.spend_today.max(0) as u64, app.cfg.usd_per_tib);
        let (usd_s, tail_s, usd_c) = if app.spend_today > 0 {
            (util::usd(spend), format!(" · {} ", util::bytes(app.spend_today as u64)), t.cost(spend))
        } else {
            ("$0".into(), " today ".into(), t.dim)
        };
        let sw = (1 + width(&usd_s) + width(&tail_s)) as u16;
        if right >= x + sw + 4 {
            let sx = right - sw;
            let sbg = if is_hov(sx, sw) { t.sel } else { t.raised };
            let usd_st = if app.spend_today > 0 { t.bold(usd_c).bg(sbg) } else { t.s(usd_c).bg(sbg) };
            runs(b, sx, r.y, right, &[(" ", Style::new().bg(sbg)), (usd_s.as_str(), usd_st), (tail_s.as_str(), t.s(t.faint).bg(sbg))]);
            app.pointer.hits.push((Rect { x: sx, y: r.y, width: sw, height: 1 }, Hit::Do(crate::app::action::Action::Jobs)));
            right = sx;
        }
    }

    // 2. AI provider pill (click opens AI Connection Studio).
    {
        let prov = app.ai.client.provider();
        let (icon, ic, badge, bc) = if !app.cfg.ai.enabled {
            ("⊘", t.faint, "No AI", t.faint)
        } else if app.ai.work.is_some() {
            (spin(), t.warn, prov.badge(), t.warn)
        } else if app.ai.ask_ready || app.ai.ready {
            (prov.icon(), t.accent2, prov.badge(), t.text)
        } else {
            (prov.icon(), t.dim, prov.badge(), t.dim)
        };
        let left = app.cfg.ai.enabled.then_some(prov).and_then(|p| usage_left(app, p, &t));
        let (left, lc) = left.map_or((String::new(), t.dim), |(l, c)| (format!("{l} left "), c));
        let aw = (width(icon) + width(badge) + width(&left) + 3) as u16;
        if right >= x + aw + 4 {
            let ax = right - aw;
            let abg = if is_hov(ax, aw) { t.sel } else { t.panel };
            runs(
                b,
                ax,
                r.y,
                right,
                &[(" ", Style::new().bg(abg)), (icon, t.s(ic).bg(abg)), (" ", Style::new().bg(abg)), (badge, t.s(bc).bg(abg)), (" ", Style::new().bg(abg)), (left.as_str(), t.s(lc).bg(abg))],
            );
            app.pointer.hits.push((Rect { x: ax, y: r.y, width: aw, height: 1 }, Hit::AiBadge));
            right = ax;
        }
    }

    // 3. Mouse Select alert pill — progressive disclosure: hidden in default App mode,
    // high-contrast amber when terminal text-selection mode (`Alt+M`) is active.
    if !app.cfg.mouse {
        let mlbl = " ▪ Mouse: Select (Alt+M) ";
        let mw = width(mlbl) as u16;
        if right >= x + mw + 2 {
            let mx = right - mw;
            put(b, mx, r.y, mw, mlbl, t.bold(t.bg).bg(t.warn));
            app.pointer.hits.push((Rect { x: mx, y: r.y, width: mw, height: 1 }, Hit::Do(crate::app::action::Action::ToggleMouse)));
            right = mx;
        }
    }

    // 4. Exporting progress (only while active).
    if let Some((a, z)) = app.exporting {
        let lbl = format!(" {} exporting {}/{} ", spin(), util::short_count(a), util::short_count(z));
        let ew = width(&lbl) as u16;
        if right >= x + ew + 2 {
            right -= ew;
            put(b, right, r.y, ew, &lbl, t.bold(t.warn).bg(t.line));
        }
    }

    right = right.saturating_sub(1);
    if let Some((tip, key)) = hover_tip(app) {
        let mut cx = put(b, x, r.y, right.saturating_sub(x), &tip, t.s(t.text).bg(t.line));
        if !key.is_empty() && cx + 3 < right {
            cx = put(b, cx, r.y, right.saturating_sub(cx), "  ", Style::new().bg(t.line));
            put(b, cx, r.y, right.saturating_sub(cx), &key, t.bold(t.accent).bg(t.line));
        }
        return;
    }
    for (k, v) in hints(app) {
        let w = (width(k) + width(v) + 3) as u16;
        if x + w > right {
            break;
        }
        if let Some((c, m)) = key_of(k) {
            app.pointer.hits.push((Rect { x: x.saturating_sub(1), width: w, ..r }, Hit::Press(c, m)));
        }
        x = runs(
            b,
            x,
            r.y,
            right,
            &[(k, t.s(t.accent).bg(t.line)), (" ", Style::new().bg(t.line)), (v, t.s(t.dim).bg(t.line)), ("  ", Style::new().bg(t.line))],
        );
    }
}

/// Reads a label such as `Ctrl+R`, `Enter` or `s/S` back into a key press.
pub fn key_of(l: &str) -> Option<(KeyCode, KeyModifiers)> {
    let (m, k) = match l.split_once('+').filter(|x| !x.1.is_empty()) {
        Some(("Ctrl", k)) => (KeyModifiers::CONTROL, k),
        Some(("Alt", k)) => (KeyModifiers::ALT, k),
        _ => (KeyModifiers::NONE, l),
    };
    let c = match k {
        "Enter" => KeyCode::Enter,
        "Esc" => KeyCode::Esc,
        "Tab" => KeyCode::Tab,
        "Space" => KeyCode::Char(' '),
        "Home" => KeyCode::Home,
        "↑" => KeyCode::Up,
        "↓" => KeyCode::Down,
        "←" => KeyCode::Left,
        "→" => KeyCode::Right,
        _ if k.len() > 1 && k.starts_with('F') => KeyCode::F(k[1..].parse().ok()?),
        _ => {
            let c = k.chars().next()?;
            KeyCode::Char(if m == KeyModifiers::CONTROL { c.to_ascii_lowercase() } else { c })
        }
    };
    Some((c, m))
}

/// Keys of the chat that do something at this moment.
fn chat_hints(app: &App, q: &crate::app::state::QueryTab) -> Vec<(&'static str, &'static str)> {
    let th = &q.ai_thread;
    let work = app.ai.work.as_ref().filter(|w| w.tab == app.tabs[app.active].id);
    let asks = work.is_some_and(|w| w.ask.is_some());
    let mut v = vec![];
    if asks && (!th.typing || th.input.text.is_empty()) {
        v.extend([("y", "yes"), ("n", "no")]);
    }
    if th.typing {
        if !asks {
            v.push(("Enter", if work.is_some() { "add to the question" } else { "send" }));
        }
        if work.is_some_and(|w| w.acts.iter().any(|a| a.sql.is_some())) {
            v.push(("↑", "open its queries"));
        } else if !th.turns.is_empty() {
            v.push(("↑", "answers"));
        }
        v.push(("Shift+Enter", "newline"));
    } else if th.act.is_some() {
        v.extend([("Enter", "open the query"), ("j/k", "move"), ("i", "type")]);
    } else {
        v.extend([("i", "type"), ("j/k", "move")]);
        if let Some(t) = th.on_turn().and_then(|i| th.turns.get(i)) {
            let has = [(!t.steps.is_empty(), "s", "steps"), (t.steps.iter().any(|a| a.sql.is_some()), "o", if t.found().count() > 1 { "choose a result" } else { "open its rows" }), (t.sql.is_some(), "d", if t.prev_sql.is_some() { "diff" } else { "SQL" }), (t.sql.is_some() && !t.applied, "a", "apply"), (t.prev_sql.is_some(), "u", "revert"), (t.prev_sql.is_some() && !t.bad, "v", "verify"), (t.thought.is_some(), "t", "thought")];
            v.extend(has.into_iter().filter(|x| x.0).map(|x| (x.1, x.2)));
        }
    }
    match work {
        Some(_) => v.push(("Esc", "stop the AI")),
        None if th.typing && !th.turns.is_empty() => v.push(("Alt+Z", if app.layout.zoom { "split" } else { "full" })),
        None => v.push(("Esc", if app.layout.zoom { "split" } else { "editor" })),
    }
    v
}

/// The handful of keys most useful right now.
fn hints(app: &mut App) -> Vec<(&'static str, &'static str)> {
    if app.explorer.filtering && app.focus == Focus::Explorer {
        return vec![("Enter", "open"), ("↓", "choose"), ("Tab", "keep the list"), ("Esc", "cancel")];
    }
    let depth = app.grid().map_or(0, |g| if g.inside() { 2 } else { 1 });
    let undo = app.grid().is_some_and(|g| g.can_undo());
    let diff = app.grid().is_some_and(|g| g.top().diff.is_some());
    let chart = app.grid().is_some_and(|g| g.top().chart.is_some());
    let again = app.q().is_some_and(|q| !q.past.is_empty());
    let rows = app.grid().is_some_and(|g| matches!(g.top().kind, crate::grid::sheet::Kind::Data));
    match (app.focus, &app.tabs[app.active].kind) {
        (Focus::Explorer, _) => vec![("Enter", "open"), ("/", "filter"), ("s", "query"), ("p", "preview"), ("Ctrl+K", "commands"), ("Esc", "close")],
        (Focus::Editor, TabKind::Query(q)) if q.ed.in_block() => {
            vec![("I", "insert before"), ("A", "append after"), ("c", "change"), ("d", "delete"), ("r", "replace"), ("Esc", "leave")]
        }
        (Focus::Editor, TabKind::Query(q)) if q.ed.vim.visual() => {
            vec![("Ctrl+Enter", "run selection"), ("d", "delete"), ("y", "copy"), ("=", "format"), ("Esc", "leave")]
        }
        (Focus::Editor, TabKind::Query(q)) if !q.ed.vim.typing() => {
            vec![("i", "insert"), ("Ctrl+Enter", "run"), ("Ctrl+R", "history"), ("Ctrl+K", "commands"), ("Space", "menu"), ("?", "help")]
        }
        (Focus::Editor, _) => vec![("Ctrl+Enter", "run"), ("Ctrl+R", "history"), ("Ctrl+E", "explore"), ("Ctrl+K", "commands"), ("Esc", "results"), ("F1", "help")],
        (_, TabKind::Query(q)) if q.bottom == BottomView::Ai => chat_hints(app, q),
        (_, TabKind::Query(q)) if q.bottom == BottomView::Plan => {
            vec![("j/k", "scroll"), ("O", "optimize with AI"), ("p", "results"), ("Esc", "results")]
        }
        (_, TabKind::Jobs(_)) => vec![("Enter", "open query"), ("/", "search"), ("f", "status"), ("x", "cancel"), ("Ctrl+K", "commands"), ("?", "help")],
        (_, TabKind::Dashboard(d)) if d.zoomed.is_none() => vec![("r", "refresh all"), ("+", "add widget"), ("e", "edit studio"), ("f", "filters"), ("Enter", "zoom"), ("?", "help")],
        (_, TabKind::Table(x)) if x.page != TablePage::Preview || x.grid.is_none() => vec![("Tab", "next page"), ("s", "query"), ("/", "filter"), ("q", "close"), ("?", "help")],
        (_, TabKind::Catalog(_)) if depth == 1 => vec![("Enter", "open table"), ("f", "filter"), ("/", "search"), ("e", "export"), ("Ctrl+K", "commands"), ("?", "help")],
        _ if chart => vec![("h/l", "point"), ("Enter", "rows behind it"), ("m", "measure"), ("s", "split"), ("e", "export"), ("q", "back")],
        _ if diff && depth == 1 => vec![("C", "switch sides"), ("n/N", "next change"), ("v", "both sides"), ("f", "filter"), ("e", "export"), ("?", "help")],
        _ if diff => vec![("C", "switch sides"), ("n/N", "next change"), ("d", "all rows"), ("e", "export"), ("q", "back")],
        _ if depth > 1 && rows && undo => vec![("u", "undo"), ("q", "back"), ("f", "filter"), ("t", "chart"), ("e", "export"), ("?", "help")],
        _ if depth == 1 && undo => vec![("u", "undo"), ("f", "filter"), ("t", "chart"), ("e", "export"), ("Space", "menu"), ("?", "help")],
        _ if depth > 1 && rows => vec![("q", "back"), ("f", "filter"), ("t", "chart"), ("e", "export"), ("Ctrl+K", "commands"), ("?", "help")],
        _ if depth > 1 => vec![("Enter", "drill in"), ("q", "back"), ("f", "filter"), ("e", "export"), ("?", "help")],
        _ if depth == 1 && again => vec![("C", "compare with last"), ("f", "filter"), ("t", "chart"), ("e", "export"), ("Ctrl+K", "commands"), ("?", "help")],
        _ if depth == 1 => vec![("f", "filter"), ("t", "chart"), ("e", "export"), ("Ctrl+K", "commands"), ("Space", "menu"), ("?", "help")],
        _ => vec![("Esc", "editor"), ("p", "plan"), ("Ctrl+K", "commands"), ("?", "help")],
    }
}

/// Subtle 1-line shortcut coach shown in the status bar while hovering any interactive element.
fn hover_tip(app: &App) -> Option<(String, String)> {
    if app.overlay.is_some() {
        return None;
    }
    let (hx, hy) = app.pointer.hover?;
    // Ignore hover on the status bar itself so footer hints don't flicker when clicked.
    if hy + 1 >= app.layout.area.bottom() {
        return None;
    }
    let (_, hit) = app.pointer.hits.iter().rev().find(|(r, _)| r.contains((hx, hy).into()))?;
    match hit {
        Hit::Do(a) => {
            let sp = crate::app::action::SPECS.iter().find(|s| s.action == *a)?;
            let k = match (sp.key, sp.leader) {
                (k, "") => k.to_string(),
                ("", l) => format!("Space {l}"),
                (k, l) => format!("{k}  ·  Space {l}"),
            };
            Some((sp.name.into(), k))
        }
        Hit::PaneKey(Focus::Results, 'f') => Some(("Filter current column".into(), "f".into())),
        Hit::PaneKey(Focus::Explorer, '/') => Some(("Filter projects, datasets, and tables".into(), "/".into())),
        Hit::PaneMenu(_) => Some(("Open context menu for this pane".into(), "Right-click  ·  Space m".into())),
        Hit::ZoomPane(_) => Some(("Toggle fullscreen / split screen".into(), "Alt+Z  ·  z  ·  Esc".into())),
        Hit::PaneHeader(_) => Some(("Double-click to toggle fullscreen".into(), "Alt+Z  ·  Esc".into())),
        Hit::TutPrev => Some(("Previous walkthrough step".into(), "Alt+←".into())),
        Hit::TutNext => Some(("Next walkthrough step (or Finish)".into(), "Alt+→".into())),
        Hit::TutSkip => Some(("Dismiss walkthrough and turn it off in config.toml".into(), String::new())),
        Hit::AiBadge => Some(("Configure AI provider, model, effort, or turn No AI on".into(), "Space a p".into())),
        Hit::BottomTab(BottomView::Results) => Some(("Switch bottom pane to Results".into(), "Click  ·  Esc from AI/Plan".into())),
        Hit::BottomTab(BottomView::Ai) => Some(("Switch bottom pane to Multi-Turn AI Chat".into(), "Ctrl+L".into())),
        Hit::BottomTab(BottomView::Plan) => Some(("Switch bottom pane to Query Execution Plan".into(), "p".into())),
        Hit::AiThreadClear => Some(("Clear thread and start a fresh AI conversation".into(), "n".into())),
        Hit::AiData => Some((if app.cfg.ai.read_results { "The AI runs SELECTs and reads their rows. Click to turn it off" } else { "The AI sees schemas, never rows of results. Click to let it look" }.into(), "Space a r".into())),
        Hit::AiAct(..) => Some(("Open this query and its result in a tab".into(), "Enter".into())),
        Hit::AiTurnFound(_) => Some(("Open the rows the AI got. After several queries: choose one".into(), "o".into())),
        Hit::AiTurnSteps(_) => Some(("Show or hide what the AI did".into(), "s".into())),
        Hit::AiAutoApply => Some(("Toggle auto-applying validated SQL vs preview-first".into(), String::new())),
        Hit::AiTurnThought(_) => Some(("Expand or collapse this turn's AI thinking trace".into(), "t".into())),
        Hit::AiTurnSql(_) => Some(("Expand or collapse SQL diff preview".into(), "d".into())),
        Hit::AiTurnApply(_) => Some(("Apply this turn's SQL into the editor".into(), "a".into())),
        Hit::AiTurnRevert(_) => Some(("Revert editor to the SQL before this turn".into(), "u".into())),
        Hit::AiTurnVerify(_) => Some(("Run before & after SQL in parallel to verify refactor".into(), "v".into())),
        Hit::AiSetupProvider(_) => Some(("Select AI provider (or No AI)".into(), "↑ / ↓".into())),
        Hit::AiSetupModel(_) => Some(("Pick model for this provider".into(), "← / →  ·  / custom".into())),
        Hit::AiSetupEffort(_) => Some(("Set reasoning effort level".into(), "1-4  ·  e".into())),
        Hit::AiSetupGhost => Some(("Toggle local inline ghost text autocomplete".into(), "g".into())),
        Hit::GridHead(_) => Some(("Click to sort · Right-click for column menu · Drag edge to resize".into(), "s / S".into())),
        Hit::Project => Some(("Switch Google Cloud billing project".into(), "Ctrl+P".into())),
        Hit::Tab(_) => Some(("Click to switch · Middle-click to close · Right-click for tab menu".into(), "Ctrl+G".into())),
        Hit::CloseTab(_) => Some(("Close tab".into(), ":q / F10".into())),
        Hit::NewTab => Some(("Open a new query tab".into(), "Ctrl+T".into())),
        Hit::Filter(_) => Some(("Click to remove this filter".into(), "u".into())),
        Hit::DashRefresh => Some(("Refresh all dashboard widgets now".into(), "r".into())),
        Hit::DashDate => Some(("Change shared date range filter".into(), "f".into())),
        Hit::DashFilter(_) => Some(("Edit shared @param filter".into(), "f".into())),
        Hit::DashAddFilter => Some(("Add a new shared @param filter".into(), "f".into())),
        Hit::DashCardAct(_, act) => {
            let (tip, key) = match act {
                DashCardAct::MoveLeft => ("Move widget earlier in dashboard", "H"),
                DashCardAct::MoveRight => ("Move widget later in dashboard", "L"),
                DashCardAct::Refresh => ("Refresh only this widget", "R"),
                DashCardAct::Edit => ("Edit widget SQL & chart in Studio", "e"),
                DashCardAct::Zoom => ("Zoom / inspect widget full screen", "Enter"),
            };
            Some((tip.into(), key.into()))
        }
        Hit::QueryParam(p) => Some((format!("Set value for @{p} parameter"), "Space q P".into())),
        Hit::CopyText(_) => Some(("Click to copy to clipboard".into(), "y".into())),
        Hit::JumpToOffset(_) => Some(("Click to jump cursor to error location".into(), String::new())),
        Hit::Toast => Some(("Click to dismiss message".into(), String::new())),
        _ => None,
    }
}

/// Floating, non-blocking walkthrough coach card anchored in the bottom-right
/// corner so the user can interact with the live sandbox while reading.
fn tutorial_card(b: &mut Buffer, area: Rect, app: &mut App) {
    use crate::app::tutorial::{STEP_INFO, STEPS};
    let Some(tut) = &app.tutorial else { return };
    let step = tut.step.min(STEPS - 1);
    let tried = tut.tried[step];
    let info = &STEP_INFO[step];
    let t = app.theme;

    let target_w = if area.width < 120 { (area.width / 2).clamp(42, 52) } else { 64 };
    let w = target_w.min(area.width.saturating_sub(4));
    if w < 32 || area.height < 12 {
        return;
    }
    let inner_w = (w - 4) as usize;
    let body_lines = wrap(info.body, inner_w);
    let try_lines = if tried {
        vec!["✓ Nice! You tried it".to_string()]
    } else {
        wrap(info.try_hint, inner_w)
    };
    let h = (7 + body_lines.len() + try_lines.len()).min(area.height.saturating_sub(4) as usize) as u16;
    let r = Rect {
        x: area.right().saturating_sub(w + 2),
        y: area.bottom().saturating_sub(h + 2),
        width: w,
        height: h,
    };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    // Row 1: Walkthrough badge + progress dots + Skip button.
    let (x, right) = (r.x + 2, r.right() - 2);
    let skip_lbl = " Skip × ";
    let sx = put_right(b, x, right, r.y + 1, skip_lbl, t.s(t.dim).bg(t.panel));
    app.pointer.hits.push((Rect { x: sx, y: r.y + 1, width: width(skip_lbl) as u16, height: 1 }, Hit::TutSkip));

    let dots: String = (0..STEPS).map(|i| if i <= step { "● " } else { "○ " }).collect();
    let head_x = runs(
        b,
        x,
        r.y + 1,
        sx.saturating_sub(1),
        &[
            ("✦ Walkthrough ", t.bold(t.accent2)),
            (&format!("{}/{STEPS}  ", step + 1), t.s(t.dim)),
            (dots.trim_end(), t.s(t.accent)),
        ],
    );
    let _ = head_x;

    // Step title + body.
    let mut y = r.y + 3;
    put(b, x, y, right.saturating_sub(x), &util::fit(info.title, inner_w), t.bold(t.text));
    y += 1;
    for l in &body_lines {
        if y + 2 >= r.bottom() {
            break;
        }
        put(b, x, y, right.saturating_sub(x), l, t.s(t.dim));
        y += 1;
    }

    // Try-it status line.
    if y + 3 <= r.bottom() {
        let tst = if tried { t.bold(t.good) } else { t.s(t.accent) };
        for l in &try_lines {
            if y + 2 >= r.bottom() {
                break;
            }
            put(b, x, y, right.saturating_sub(x), l, tst);
            y += 1;
        }
    }

    // Bottom navigation buttons (with 1-row bottom card padding matching all other modals).
    let by = r.bottom() - 2;
    let mut bx = x;
    if step > 0 {
        let prev = " ← Back ";
        let pw = width(prev) as u16;
        put(b, bx, by, pw, prev, t.s(t.text).bg(t.panel));
        app.pointer.hits.push((Rect { x: bx, y: by, width: pw, height: 1 }, Hit::TutPrev));
        bx += pw + 1;
    }
    let last = step + 1 == STEPS;
    let next = if last { " ✓ Finish " } else { " Next → " };
    let nw = width(next) as u16;
    let nst = if last { t.bold(t.bg).bg(t.good) } else { t.bold(t.bg).bg(t.accent) };
    put(b, bx, by, nw, next, nst);
    app.pointer.hits.push((Rect { x: bx, y: by, width: nw, height: 1 }, Hit::TutNext));
    bx += nw + 2;
    if bx + 10 < right {
        put_right(b, bx, right, by, "Alt+← / Alt+→", t.s(t.faint));
    }
}

fn toast(b: &mut Buffer, area: Rect, app: &mut App) {
    let Some(m) = &app.toast else { return };
    let t = app.theme;
    let (icon, c) = match m.tone {
        Tone::Info => ("●", t.accent),
        Tone::Good => ("✓", t.good),
        Tone::Warn => ("!", t.warn),
        Tone::Bad => ("✗", t.bad),
    };
    let max = (area.width as usize).saturating_sub(10).min(88);
    let lines = wrap(&m.text, max);
    let w = lines.iter().map(|l| width(l)).max().unwrap_or(0) as u16 + 8;
    let h = lines.len().min(5) as u16;
    // Anchor bottom-right cleanly above the status bar & Results footer so toasts
    // never cover SQL lines, column headers, or dashboard filter bars.
    let pad = if area.height >= 12 { 3 } else { 2 };
    let y = area.bottom().saturating_sub(h + pad);
    let r = Rect { x: area.right().saturating_sub(w + 2), y, width: w, height: h };
    fill(b, r, t.raised);
    for (i, l) in lines.iter().take(5).enumerate() {
        put(b, r.x, r.y + i as u16, 1, "▌", t.s(c));
        if i == 0 {
            put(b, r.x + 2, r.y, 1, icon, t.s(c));
        }
        put(b, r.x + 4, r.y + i as u16, w.saturating_sub(7), l, t.s(t.text));
    }
    put(b, r.right().saturating_sub(2), r.y, 1, "×", t.s(t.faint));
    app.pointer.hits.push((r, Hit::Toast));
}

/// Word wrap that also breaks words longer than a line.
pub fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = vec![];
    for para in s.split('\n') {
        // No letter is wider than it has bytes.
        if para.len() <= w {
            out.push(para.trim_end().to_string());
            continue;
        }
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

/// What is left of the limit of a provider that ends first, and how bad that is.
pub fn usage_left(app: &App, p: crate::ai::Provider, t: &Theme) -> Option<(String, Color)> {
    let l = app.ai.limits.of(p)?.tightest()?;
    Some((l.percent(), left_color(l.left(), t)))
}

pub fn left_color(left: f64, t: &Theme) -> Color {
    match left {
        l if l > 0.25 => t.dim,
        l if l > crate::app::ai_usage::LOW => t.warn,
        _ => t.bad,
    }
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
