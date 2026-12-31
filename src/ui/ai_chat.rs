//! Switchable bottom-pane Multi-Turn AI Chat renderer (`RESULTS | ✦ AI | PLAN`).
//! Keeps SQL Editor 100% full-width above, supports both Q&A and iterative SQL
//! editing with per-turn collapsible thinking, inline SQL/diff preview, cost
//! delta badges, 1-click Apply/Verify/Revert, and an auto-expanding prompt box
//! with `[[ query1 ]]` paste chip hover previews.
use super::*;
use crate::app::ai_data::Allow;
use crate::app::ai_chat::{AiTurn, compute_sql_diff, format_cost_delta};
use crate::app::notes::Keep;
use crate::app::state::*;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

/// Renders the unified switchable bottom-pane header tab strip (`RESULTS | ✦ AI | PLAN`)
/// on row `r.y` and returns the x coordinate immediately after the tabs so callers can
/// paint view-specific telemetry, filters, or action pills to the right.
pub fn bottom_tabs(b: &mut Buffer, r: Rect, app: &mut App, results_label: &str, focused: bool) -> u16 {
    let t = app.theme;
    let tab_id = app.tabs[app.active].id;
    let ai_enabled = app.cfg.ai.enabled;
    let ai_busy = app.ai.work.as_ref().is_some_and(|w| w.tab == tab_id && w.sql);
    let Some(q) = app.q() else {
        return title(b, r, &t, results_label, focused);
    };
    let active_view = q.bottom;
    let turns = q.ai_thread.turns.len();
    let has_job = q.job.is_some();
    let hover = app.pointer.hover;
    let is_hov = |rx: u16, rw: u16| hover.is_some_and(|(hx, hy)| hy == r.y && hx >= rx && hx < rx + rw);

    let mut x = r.x;
    let right = r.right().saturating_sub(1);

    // Leading focus bar on the left edge of the bottom pane.
    let focus_col = if active_view == BottomView::Ai { t.accent2 } else { t.accent };
    if focused {
        put(b, x, r.y, 1, "▌", t.s(focus_col));
    } else {
        put(b, x, r.y, 1, "▎", t.s(t.border));
    }
    x += 1;

    let mut draw_tab = |view: BottomView, icon: &str, ic: Color, label: &str, acc: Color| {
        let on = active_view == view;
        let has_ic = !icon.is_empty();
        let tw = (2 + if has_ic { width(icon) + 1 } else { 0 } + width(label)) as u16;
        if x + tw > right {
            return;
        }
        let hov = is_hov(x, tw);
        let bg = if on {
            t.raised
        } else if hov {
            t.sel
        } else {
            t.bg
        };
        let fg = if on {
            if focused { acc } else { t.text }
        } else if hov {
            t.text
        } else {
            t.dim
        };
        let lst = if on { t.bold(fg).bg(bg) } else { t.s(fg).bg(bg) };
        let mut cx = put(b, x, r.y, 1, " ", Style::new().bg(bg));
        if has_ic {
            let ist = if on || hov { t.s(ic).bg(bg) } else { t.s(if view == BottomView::Ai && (turns > 0 || ai_busy) { ic } else { t.dim }).bg(bg) };
            cx = put(b, cx, r.y, right.saturating_sub(cx), icon, ist);
            cx = put(b, cx, r.y, 1, " ", Style::new().bg(bg));
        }
        cx = put(b, cx, r.y, right.saturating_sub(cx), label, lst);
        put(b, cx, r.y, 1, " ", Style::new().bg(bg));
        app.pointer.hits.push((Rect { x, y: r.y, width: tw, height: 1 }, Hit::BottomTab(view)));
        x += tw + 1;
    };

    // 1. RESULTS tab (shows contextual heading like `RESULTS`, `ERROR`, `RESULTS · CTE: x`).
    draw_tab(BottomView::Results, "", t.accent, results_label, t.accent);

    // 2. AI tab (always accessible when AI is enabled; shows live spinner or turn badge).
    if ai_enabled {
        let ai_lbl = if ai_busy {
            "AI".into()
        } else if turns > 0 {
            format!("AI ({turns})")
        } else {
            "AI".into()
        };
        let ai_ic = if ai_busy { spin() } else { "✦" };
        let ic_col = if ai_busy { t.warn } else { t.accent2 };
        draw_tab(BottomView::Ai, ai_ic, ic_col, &ai_lbl, t.accent2);
    }

    // 3. PLAN tab (progressive disclosure: appears once a query has a plan or when viewing Plan).
    if has_job || active_view == BottomView::Plan {
        draw_tab(BottomView::Plan, "", t.accent, "PLAN", t.accent);
    }

    x
}

/// Renders the multi-turn `✦ AI` bottom pane. Returns the terminal caret position
/// when the bottom AI pane is focused and in prompt-typing mode.
pub fn draw(b: &mut Buffer, r: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme;
    let tab_id = app.tabs[app.active].id;
    let focused = app.focus == Focus::Results && app.overlay.is_none();
    let prov = app.ai.client.provider();
    let moving = app.cfg.animations;
    let brand = super::logos::brand_color(Some(prov), &t);

    // When zoomed fullscreen, show generous diff/SQL context; in split view keep toggle chips visible.
    let zoomed = app.layout.zoom && app.focus == Focus::Results;

    // 1. Unified bottom-pane tab strip (`RESULTS | ✦ AI | PLAN`) + right-side controls.
    let x0 = bottom_tabs(b, r, app, "RESULTS", focused);
    let mut right = r.right().saturating_sub(1);
    let mut hdr_hits = vec![];
    let ai_busy = app.ai.work.as_ref().is_some_and(|w| w.tab == tab_id && w.sql);

    // While streaming, put a high-visibility clickable `Esc Cancel` button right in the header!
    if ai_busy {
        let clbl = " Esc Cancel ";
        let cw = width(clbl) as u16;
        if right > x0 + cw + 6 {
            let cx = right - cw;
            put(b, cx, r.y, cw, clbl, t.bold(t.text).bg(t.raised));
            hdr_hits.push((Rect { x: cx, y: r.y, width: cw, height: 1 }, Hit::Do(crate::app::Action::Cancel)));
            right = cx.saturating_sub(1);
        }
    }

    // Full / Split zoom pill
    let zlbl = if zoomed { " ↙ Split " } else { " ↗ Full " };
    let zw = width(zlbl) as u16;
    if right > x0 + zw + 6 {
        let zx = right - zw;
        let zst = if zoomed { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.panel) };
        put(b, zx, r.y, zw, zlbl, zst);
        hdr_hits.push((Rect { x: zx, y: r.y, width: zw, height: 1 }, Hit::ZoomPane(Focus::Results)));
        right = zx.saturating_sub(1);
    }

    let (has_turns, auto_apply, has_sql_in_editor) = {
        let q = app.q()?;
        (!q.ai_thread.turns.is_empty(), q.ai_thread.auto_apply, !q.statement_text().trim().is_empty())
    };

    // `+ New` thread button (only when turns exist and idle)
    if has_turns && !ai_busy {
        let nlbl = " + New ";
        let nw = width(nlbl) as u16;
        if right > x0 + nw + 8 {
            let nx = right - nw;
            put(b, nx, r.y, nw, nlbl, t.s(t.dim).bg(t.panel));
            hdr_hits.push((Rect { x: nx, y: r.y, width: nw, height: 1 }, Hit::AiThreadClear));
            right = nx.saturating_sub(1);
        }
    }

    // `Auto ✓` / `Preview` toggle pill (when idle)
    if !ai_busy {
        let albl = if auto_apply { " Auto ✓ " } else { " Preview " };
        let aw = width(albl) as u16;
        if right > x0 + aw + 10 {
            let ax = right - aw;
            let ast = if auto_apply { t.s(t.good).bg(t.panel) } else { t.s(t.warn).bg(t.panel) };
            put(b, ax, r.y, aw, albl, ast);
            hdr_hits.push((Rect { x: ax, y: r.y, width: aw, height: 1 }, Hit::AiAutoApply));
            right = ax.saturating_sub(1);
        }
    }

    // Whether the AI may look at rows.
    let data = app.cfg.ai.read_results;
    let dlbl = if data { " ● Data on " } else { " ○ Data off " };
    let dw = width(dlbl) as u16;
    if right > x0 + dw + 10 {
        let dx = right - dw;
        put(b, dx, r.y, dw, dlbl, t.s(if data { t.accent2 } else { t.dim }).bg(t.panel));
        hdr_hits.push((Rect { x: dx, y: r.y, width: dw, height: 1 }, Hit::AiData));
        right = dx.saturating_sub(1);
    }

    // Clickable Provider/Model badge
    let model_short = app.ai_model_label();
    let plbl = format!(" {} {} · {model_short} ", prov.icon(), prov.badge());
    let pw = width(&plbl) as u16;
    if right > x0 + pw + 4 {
        let px = right - pw;
        put(b, px, r.y, pw, &plbl, t.bold(brand).bg(t.raised));
        hdr_hits.push((Rect { x: px, y: r.y, width: pw, height: 1 }, Hit::AiBadge));
        right = px.saturating_sub(1);
    }

    // What this conversation has cost, the answer under way included.
    let mut all = app.q()?.ai_thread.spent();
    if let Some(w) = app.ai.work.as_ref().filter(|w| w.tab == tab_id) {
        all.add(w.spent());
    }
    if all.usd > 0.0 && right > x0 + 12 {
        put_right(b, x0 + 2, right, r.y, &format!("{} ", all.price()), t.s(t.dim));
    }
    app.pointer.hits.extend(hdr_hits);

    if r.height < 4 || r.width < 24 {
        return None;
    }

    // 2. Measure the floating rounded composer card docked cleanly above the status bar.
    //    Uses a 2-col horizontal inset, a rounded `╭─╮` / `╰─╯` frame on recessed `t.bg`,
    //    and a 1-row bottom breathing margin above the global status bar whenever room allows,
    //    preventing the composer's border/Send pill from colliding with the status bar below.
    let typing = app.q().is_some_and(|q| q.ai_thread.typing);
    let send_lbl = " Send ↵ ";
    let send_w = width(send_lbl) as u16;
    let framed = r.height >= 8 && r.width >= 36;
    // Give the rounded composer card a full 1-row breathing gap above the status bar
    // whenever the pane has comfortable split height (`>= 16` rows).
    let bottom_gap: u16 = u16::from(r.height >= 16);
    let top_gap: u16 = u16::from(r.height >= 14);
    let inset_x: u16 = if r.width >= 44 { 2 } else { 1 };
    let box_x = r.x + inset_x;
    let box_w = r.width.saturating_sub(inset_x * 2).max(20);
    // Inside the rounded box: `│ › <field...> <Send ↵> │`
    let inner_x = box_x + if framed { 3 } else { 2 };
    let input_w = box_w.saturating_sub(send_w + if framed { 6 } else { 4 }).max(14);
    let (input_lines, has_pastes) = app
        .q()
        .map(|q| {
            let (ls, _) = q.ai_thread.input.wrap_lines(input_w.saturating_sub(2) as usize);
            (ls.len(), q.ai_thread.input.has_active_pastes())
        })
        .unwrap_or((1, false));
    let max_input_h = (r.height / 3).clamp(1, 4) as usize;
    let input_h = input_lines.clamp(1, max_input_h) as u16;
    let composer_h = input_h + if framed { 2 } else { 0 };
    let composer_top = r.bottom().saturating_sub(composer_h + bottom_gap);
    let transcript_y = r.y + 1 + top_gap;
    let transcript_gap = u16::from(r.height >= 22 && composer_top > transcript_y + 2);
    let transcript_rect = Rect {
        x: r.x + 1,
        y: transcript_y,
        width: r.width.saturating_sub(2),
        height: composer_top.saturating_sub(transcript_y + transcript_gap),
    };

    // 3. Render Transcript (or clean empty welcome + starter chips).
    let active_work = app.ai.work.as_ref().filter(|w| w.tab == tab_id && w.sql);
    let is_empty = !has_turns && active_work.is_none();

    let (hidden_above, hidden_below) = if is_empty {
        draw_empty_welcome(b, transcript_rect, app, &t, brand, has_sql_in_editor);
        (0, 0)
    } else {
        draw_transcript(b, transcript_rect, app, &t, brand, focused, moving, zoomed)
    };

    // 4. Render the inset rounded composer card with embedded scroll/paste hint badge.
    let badge_opt: Option<(String, Color)> = if has_pastes {
        Some((" hover [[ … ]] to preview ".into(), t.accent2))
    } else if hidden_below > 0 {
        Some((format!(" ↓ {hidden_below} newer · G bottom "), t.accent2))
    } else if hidden_above > 0 {
        Some((format!(" ↑ {hidden_above} earlier · wheel / PgUp "), t.faint))
    } else {
        None
    };

    let active_composer = focused && typing;
    let border_col = if active_composer { t.accent2 } else { t.border };
    let surface_bg = if framed { t.bg } else { t.raised };
    let box_right = box_x + box_w;

    let input_y = if framed {
        let top_y = composer_top;
        let bot_y = composer_top + input_h + 1;
        // Top border: `╭─────────────────────╮` (with optional scroll/paste badge embedded right)
        put(b, box_x, top_y, 1, "╭", t.s(border_col).bg(t.panel));
        for cx in (box_x + 1)..box_right.saturating_sub(1) {
            put(b, cx, top_y, 1, "─", t.s(border_col).bg(t.panel));
        }
        put(b, box_right.saturating_sub(1), top_y, 1, "╮", t.s(border_col).bg(t.panel));
        if let Some((badge, col)) = &badge_opt {
            let bw = width(badge) as u16;
            if box_w > bw + 8 {
                let bx = box_right.saturating_sub(bw + 2);
                put(b, bx, top_y, bw, badge, t.s(*col).bg(t.panel));
            }
        }
        // Bottom border: `╰─────────────────────╯`
        if bot_y < r.bottom() {
            put(b, box_x, bot_y, 1, "╰", t.s(border_col).bg(t.panel));
            for cx in (box_x + 1)..box_right.saturating_sub(1) {
                put(b, cx, bot_y, 1, "─", t.s(border_col).bg(t.panel));
            }
            put(b, box_right.saturating_sub(1), bot_y, 1, "╯", t.s(border_col).bg(t.panel));
        }
        // Side rails + recessed interior fill
        let body_r = Rect { x: box_x + 1, y: top_y + 1, width: box_w.saturating_sub(2), height: input_h };
        fill(b, body_r, surface_bg);
        for row in 0..input_h {
            let ry = top_y + 1 + row;
            put(b, box_x, ry, 1, "│", t.s(border_col).bg(t.panel));
            put(b, box_right.saturating_sub(1), ry, 1, "│", t.s(border_col).bg(t.panel));
        }
        put(b, box_x + 2, top_y + 1, 1, "›", t.bold(if active_composer { t.accent2 } else { t.dim }).bg(surface_bg));
        top_y + 1
    } else {
        let body_r = Rect { x: box_x, y: composer_top, width: box_w, height: input_h };
        fill(b, body_r, surface_bg);
        for row in 0..input_h {
            put(b, box_x, composer_top + row, 1, if active_composer { "▌" } else { "▎" }, t.s(border_col).bg(surface_bg));
        }
        put(b, box_x + 1, composer_top, 1, "›", t.bold(if active_composer { t.accent2 } else { t.dim }).bg(surface_bg));
        composer_top
    };

    let field_rect = Rect { x: inner_x, y: input_y, width: input_w, height: input_h };
    let hit_w = box_w.saturating_sub(send_w + 3);
    app.pointer.hits.push((Rect { x: box_x, y: input_y, width: hit_w, height: input_h }, Hit::AiChatInput));

    // Right-aligned Send pill cleanly seated inside the composer frame (never touching status bar).
    let sx = box_right.saturating_sub(send_w + if framed { 2 } else { 1 });
    let has_text = app.q().is_some_and(|q| !q.ai_thread.input.text.trim().is_empty());
    let busy = app.ai.work.as_ref().is_some_and(|w| w.tab == tab_id && w.sql);
    let listens = app.ai.work.as_ref().is_some_and(|w| w.tab == tab_id && w.notes.is_some());
    let send_st = if busy && !listens {
        t.s(t.dim).bg(t.raised)
    } else if has_text {
        t.bold(t.bg).bg(t.accent2)
    } else {
        t.s(t.dim).bg(t.raised)
    };
    if sx > field_rect.right() {
        put(b, sx, input_y, send_w, send_lbl, send_st);
        app.pointer.hits.push((Rect { x: sx, y: input_y, width: send_w, height: 1 }, Hit::AiChatSend));
    }

    let placeholder = if listens {
        "Add something while it works, such as \"ignore test users\"…"
    } else if has_turns {
        "Ask a follow-up (e.g. \"group by country\", \"why is this slow?\", or paste SQL)…"
    } else if has_sql_in_editor {
        "Describe the query change, optimize, or explain this query…"
    } else {
        "Describe the query or ask a question about your tables…"
    };

    let mut chip_hits = vec![];
    let caret = app.q().map(|q| {
        multiline_field_on(
            b,
            field_rect,
            &t,
            surface_bg,
            &q.ai_thread.input,
            placeholder,
            crate::app::state::TextInputTarget::AiChat,
            &mut chip_hits,
        )
    });
    app.pointer.hits.extend(chip_hits);
    caret.filter(|_| active_composer)
}

fn draw_empty_welcome(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, brand: Color, has_sql: bool) {
    if r.height < 2 || r.width < 20 {
        return;
    }
    let prov = app.ai.client.provider();
    let x = r.x + 2;
    let w = r.width.saturating_sub(4);
    // Vertically balance the 4-row welcome block slightly toward the composer card below
    // so the empty pane feels intentional instead of hollow.
    let content_h = 4u16;
    let top_pad = if r.height > content_h {
        ((r.height - content_h) * 3) / 5
    } else {
        0
    };
    let mut y = r.y + top_pad;

    let lead = format!(" {} ", prov.icon());
    let heading = format!("Multi-turn BigQuery chat with {}", prov.badge());
    runs(b, x, y, x + w, &[(&lead, t.bold(brand)), (&heading, t.bold(t.text))]);
    y += 1;

    if y < r.bottom() {
        let sub = if has_sql {
            "Iterate on the query above, ask why it scans so much, or request optimizations · $0 schema grounding & read-only guard active"
        } else {
            "Describe a query or ask about your tables · $0 schema grounding, dry-run validation & read-only guard active"
        };
        put(b, x + 3, y, w.saturating_sub(3), &util::fit(sub, w.saturating_sub(3) as usize), t.s(t.dim));
        y += 2;
    }

    if y < r.bottom() {
        let starters: &[(&str, &'static str)] = if has_sql {
            &[
                (" Explain this query ", "Explain what this query does and which columns drive its cost"),
                (" Make it cheaper ", "Optimize this query to scan less data while returning the exact same results"),
                (" Add 7-day rolling avg ", "Add a 7-day rolling average column to this query"),
            ]
        } else {
            &[
                (" Daily trend (7d) ", "Show daily row counts over the last 7 days for my most used table"),
                (" Top categories ", "Show the top 10 categories by count and share of total"),
                (" Week-over-week change ", "Compare this week vs last week with percentage change"),
            ]
        };
        let mut cx = x + 3;
        for (lbl, prompt) in starters {
            let sw = width(lbl) as u16;
            if cx + sw > x + w {
                break;
            }
            put(b, cx, y, sw, lbl, t.s(t.accent2).bg(t.raised));
            app.pointer.hits.push((Rect { x: cx, y, width: sw, height: 1 }, Hit::AiStarter(prompt)));
            cx += sw + 2;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MdStyle {
    Plain,
    Code,
    Bold,
    Bullet,
}

/// Parses a single paragraph into inline Markdown segments (`Plain`, `Code`, `Bold`,
/// and leading `Bullet`) BEFORE word-wrapping so `` `code` `` and `**bold**` spans
/// stay cleanly styled even when they wrap across multiple display lines.
fn parse_md_segments(raw: &str) -> (bool, Vec<(MdStyle, String)>) {
    let (is_bullet, rest) = match raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
        Some(after) => (true, after),
        None => (false, raw),
    };
    let mut segs: Vec<(MdStyle, String)> = Vec::new();
    let mut i = 0usize;
    let bytes = rest.as_bytes();
    let mut plain_start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`'
            && let Some(rel_end) = rest[i + 1..].find('`')
            && rel_end > 0
        {
            if i > plain_start {
                segs.push((MdStyle::Plain, rest[plain_start..i].to_string()));
            }
            segs.push((MdStyle::Code, rest[i + 1..i + 1 + rel_end].to_string()));
            i = i + 2 + rel_end;
            plain_start = i;
            continue;
        }
        if rest[i..].starts_with("**")
            && let Some(rel_end) = rest[i + 2..].find("**")
            && rel_end > 0
        {
            if i > plain_start {
                segs.push((MdStyle::Plain, rest[plain_start..i].to_string()));
            }
            segs.push((MdStyle::Bold, rest[i + 2..i + 2 + rel_end].to_string()));
            i = i + 4 + rel_end;
            plain_start = i;
            continue;
        }
        i += rest[i..].chars().next().map_or(1, char::len_utf8);
    }
    if plain_start < rest.len() {
        segs.push((MdStyle::Plain, rest[plain_start..].to_string()));
    }
    (is_bullet, segs)
}

/// Word-wraps an inline-Markdown paragraph into display lines of at most `max_w`
/// columns, preserving `Code` / `Bold` styling across line breaks and aligning
/// continuation lines of bullet items neatly under the bullet text.
fn wrap_md_paragraph(raw: &str, max_w: usize) -> Vec<Vec<(MdStyle, String)>> {
    let max_w = max_w.max(12);
    let (is_bullet, segs) = parse_md_segments(raw);
    let mut lines: Vec<Vec<(MdStyle, String)>> = Vec::new();
    let mut cur: Vec<(MdStyle, String)> = Vec::new();
    let mut cur_w = 0usize;
    let push_span = |line: &mut Vec<(MdStyle, String)>, st: MdStyle, s: &str| {
        if s.is_empty() {
            return;
        }
        if let Some((last_st, last_s)) = line.last_mut()
            && *last_st == st
        {
            last_s.push_str(s);
        } else {
            line.push((st, s.to_string()));
        }
    };
    if is_bullet {
        push_span(&mut cur, MdStyle::Bullet, "• ");
        cur_w = 2;
    }
    for (st, txt) in segs {
        // Split segment into alternating whitespace and non-whitespace runs so spaces
        // stay inside `Code` spans when on the same line, while still wrapping cleanly.
        let mut idx = 0usize;
        while idx < txt.len() {
            let is_ws = txt[idx..].chars().next().is_some_and(char::is_whitespace);
            let mut end = idx;
            for (o, ch) in txt[idx..].char_indices() {
                if ch.is_whitespace() != is_ws {
                    break;
                }
                end = idx + o + ch.len_utf8();
            }
            let tok = &txt[idx..end];
            idx = end;
            if is_ws {
                // Skip leading whitespace at the start of a wrapped line.
                let at_line_start = cur_w == 0 || (is_bullet && cur_w == 2);
                if !at_line_start && cur_w < max_w {
                    push_span(&mut cur, st, " ");
                    cur_w += 1;
                }
                continue;
            }
            let tw = width(tok);
            let at_line_start = cur_w == 0 || (is_bullet && cur_w == 2);
            if !at_line_start && cur_w + tw > max_w {
                // Trim trailing space at end of wrapped line before pushing.
                if let Some((_, last_s)) = cur.last_mut() {
                    let trimmed_len = last_s.trim_end().len();
                    last_s.truncate(trimmed_len);
                }
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
                if is_bullet {
                    push_span(&mut cur, MdStyle::Plain, "  ");
                    cur_w = 2;
                }
            }
            push_span(&mut cur, st, tok);
            cur_w += tw;
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// The line below the names of a Markdown table: `|---|---:|`.
fn is_rule(l: &str) -> bool {
    let l = l.trim();
    l.starts_with('|') && l.contains('-') && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// A Markdown table with its columns in line, numbers to the right.
fn md_table(lines: &[&str], max_w: usize) -> Vec<Vec<(MdStyle, String)>> {
    let rows: Vec<Vec<String>> = lines
        .iter()
        .filter(|l| !is_rule(l))
        .map(|l| l.trim_matches('|').split('|').map(|c| c.trim().replace("**", "").replace('`', "")).collect())
        .collect();
    let n = rows.iter().map(Vec::len).max().unwrap_or(0);
    let cell = |r: &'_ [String], c: usize| r.get(c).cloned().unwrap_or_default();
    let number = |s: &str| s.chars().any(|c| c.is_ascii_digit()) && s.chars().all(|c| c.is_ascii_digit() || " .,-+%$€£<~".contains(c));
    let right: Vec<bool> = (0..n).map(|c| rows.iter().skip(1).all(|r| number(&cell(r, c)) || cell(r, c).is_empty())).collect();
    let mut wide: Vec<usize> = (0..n).map(|c| rows.iter().map(|r| width(&cell(r, c))).max().unwrap_or(0)).collect();
    // The widest give way until all have a place.
    while wide.iter().sum::<usize>() + n * 2 > max_w {
        let Some(w) = wide.iter_mut().max().filter(|w| **w > 4) else { break };
        *w -= 1;
    }
    let line = |(i, r): (usize, &Vec<String>)| {
        let text: String = (0..n)
            .map(|c| {
                let s = util::fit(&cell(r, c), wide[c]);
                let gap = " ".repeat(wide[c].saturating_sub(width(&s)));
                if right[c] { format!("{gap}{s}  ") } else { format!("{s}{gap}  ") }
            })
            .collect();
        vec![(if i == 0 { MdStyle::Bold } else { MdStyle::Plain }, text.trim_end().to_string())]
    };
    rows.iter().enumerate().map(line).collect()
}

/// Paints a pre-wrapped line of inline-Markdown `(MdStyle, String)` spans.
fn draw_md_spans(b: &mut Buffer, mut x: u16, y: u16, right: u16, spans: &[(MdStyle, String)], base: Style, t: &Theme) -> u16 {
    for (st, s) in spans {
        if x >= right {
            break;
        }
        let style = match st {
            MdStyle::Plain => base,
            MdStyle::Code => t.s(t.accent2).bg(t.raised),
            MdStyle::Bold => base.add_modifier(Modifier::BOLD),
            MdStyle::Bullet => t.bold(t.accent2),
        };
        x = put(b, x, y, right.saturating_sub(x), s, style);
    }
    x
}

/// Paints user prompt text on an elevated `t.raised` strip, styling embedded
/// `[[ queryN ]]` / `[[ pasteN ]]` pills distinctly so they pop cleanly.
fn draw_user_text(b: &mut Buffer, mut x: u16, y: u16, right: u16, text: &str, t: &Theme) {
    let base = t.bold(t.text).bg(t.raised);
    let mut off = 0usize;
    while off < text.len() && x < right {
        if let Some(rel) = text[off..].find("[[ ")
            && let Some(end_rel) = text[off + rel + 3..].find(" ]]")
            && end_rel <= 16
        {
            let a = off + rel;
            let z = a + 3 + end_rel + 3;
            if a > off {
                x = put(b, x, y, right.saturating_sub(x), &text[off..a], base);
            }
            let pill = &text[a..z];
            let pill_col = if pill.starts_with("[[ query") { t.accent2 } else { t.accent };
            x = put(b, x, y, right.saturating_sub(x), pill, t.bold(pill_col).bg(t.bg));
            off = z;
            continue;
        }
        put(b, x, y, right.saturating_sub(x), &text[off..], base);
        break;
    }
}

/// One pre-laid-out visual row in the scrollable AI conversation transcript.
enum ChatRow {
    Blank,
    Divider,
    User { text: String, first: bool, selected: bool },
    AssistantHeader { prov: String, meta: String, selected: bool },
    /// A step with data: of a turn, or of the answer under way.
    Act { turn: Option<usize>, i: usize, act: AiAct, selected: bool },
    Ask { text: String, first: bool },
    AskKeys { budget: bool },
    AssistantLine { spans: Vec<(MdStyle, String)>, selected: bool },
    TurnActions { idx: usize },
    Note { text: String },
    ThoughtLine { text: String },
    DiffLine { kind: char, text: String },
    SqlLine { text: String },
    LiveStep { label: String, done: bool, extra: String },
    LiveError { text: String },
    /// A note the AI proposes: a line of it, and the keys below.
    Learned { text: String, first: bool },
    LearnedKeys { turn: usize, i: usize, first: bool },
    LiveThinkHdr,
    LiveThinkLine { text: String },
    LiveDraft { text: String, is_sql: bool, caret: bool },
    LiveWait { text: String, pulse: bool },
}

/// `sonnet · medium · 12.4 s · 18k tokens · $0.021`
fn meta(model: &str, ms: u64, s: &crate::ai::Spent) -> String {
    let mut parts = vec![];
    if !model.is_empty() {
        parts.push(model.to_string());
    }
    if ms > 0 {
        parts.push(util::duration(ms as i64));
    }
    if !s.is_empty() {
        parts.push(s.label());
    }
    parts.join(" · ")
}

#[allow(clippy::too_many_arguments)]
fn draw_transcript(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, brand: Color, focused: bool, moving: bool, zoomed: bool) -> (usize, usize) {
    if r.height == 0 || r.width < 16 {
        return (0, 0);
    }
    let tab_id = app.tabs[app.active].id;
    let body_w = r.width.saturating_sub(4) as usize;
    let text_w = body_w.saturating_sub(2).max(12);
    // User prompt text starts right after `▌  YOU  ` (8 cells) on the elevated strip.
    let user_w = body_w.saturating_sub(8).max(12);

    // Snapshot turns + live work cleanly so we can lay out every row and then paint the visible slice.
    // The turns are lent, not copied, as their thoughts can be long. They go back below.
    let (sel_idx, browsing, pending_user, turns) = match app.q() {
        Some(q) => (q.ai_thread.selected_idx(), focused && !q.ai_thread.typing, q.ai_thread.pending_user.clone(), std::mem::take(&mut q.ai_thread.turns)),
        None => return (0, 0),
    };
    let act_sel = app.q().and_then(|q| q.ai_thread.act).filter(|_| browsing);
    let on_live = app.q().is_some_and(|q| q.ai_thread.live);
    // Letters on buttons only where pressing them does something.
    let keys_of = sel_idx.filter(|_| browsing && !on_live);
    let work_snap = app.ai.work.as_ref().filter(|w| w.tab == tab_id && w.sql).map(|w| {
        (
            w.steps.clone(),
            w.grounded.clone(),
            w.why.clone(),
            w.thinking.clone(),
            w.thought_ms,
            w.think_since,
            w.show_thinking,
            w.draft.clone(),
            w.step.clone(),
        )
    });

    let mut rows: Vec<ChatRow> = Vec::new();
    for (idx, turn) in turns.iter().enumerate() {
        if idx > 0 {
            rows.push(ChatRow::Blank);
            rows.push(ChatRow::Divider);
            rows.push(ChatRow::Blank);
        }
        let selected = keys_of == Some(idx);
        for (li, line) in wrap(&turn.user, user_w).into_iter().enumerate() {
            rows.push(ChatRow::User { text: line, first: li == 0, selected });
        }
        // Clean 1-row breathing gap separating the elevated `YOU` strip from the Agent's reply.
        rows.push(ChatRow::Blank);
        rows.push(ChatRow::AssistantHeader { prov: turn.provider.clone(), meta: { let m = meta(&turn.model, turn.took_ms, &turn.spent); let n = crate::app::notes::count(turn.used.len()); if m.is_empty() { n.trim_start_matches(" + ").to_string() } else { m + &n.replace(" + ", " · ") } }, selected });

        let prose = if !turn.reply.trim().is_empty() {
            turn.reply.trim().to_string()
        } else if turn.sql.is_some() {
            if turn.bad {
                "Drafted SQL (BigQuery dry-run reported an error — check SQL or ask a follow-up).".into()
            } else {
                "Updated SQL query.".into()
            }
        } else {
            "(empty response)".into()
        };
        let mut in_fence = false;
        let mut prev_blank = false;
        let mut lines = prose.lines().peekable();
        while let Some(raw_l) = lines.next() {
            let trimmed = raw_l.trim();
            if !in_fence && trimmed.starts_with('|') && lines.peek().is_some_and(|l| is_rule(l)) {
                let mut table = vec![trimmed];
                while let Some(l) = lines.next_if(|l| l.trim().starts_with('|')) {
                    table.push(l.trim());
                }
                rows.extend(md_table(&table, text_w).into_iter().map(|spans| ChatRow::AssistantLine { spans, selected }));
                prev_blank = false;
                continue;
            }
            if trimmed.starts_with("```") {
                in_fence = !in_fence;
                prev_blank = false;
                continue;
            }
            if trimmed.is_empty() {
                if !prev_blank && !rows.is_empty() {
                    rows.push(ChatRow::Blank);
                    prev_blank = true;
                }
                continue;
            }
            prev_blank = false;
            if in_fence {
                for line in wrap(raw_l, text_w.saturating_sub(2).max(12)) {
                    rows.push(ChatRow::AssistantLine { spans: vec![(MdStyle::Code, format!("  {line}"))], selected });
                }
                continue;
            }
            if let Some(heading) = trimmed
                .strip_prefix("### ")
                .or_else(|| trimmed.strip_prefix("## "))
                .or_else(|| trimmed.strip_prefix("# "))
            {
                for line in wrap(heading.trim(), text_w) {
                    rows.push(ChatRow::AssistantLine { spans: vec![(MdStyle::Bold, line)], selected });
                }
                continue;
            }
            // Preserve indentation for nested list items (`  - item`, `    * item`).
            let indent = raw_l.len().saturating_sub(raw_l.trim_start().len()).min(8);
            let para = if indent >= 2 && (trimmed.starts_with("- ") || trimmed.starts_with("* ")) {
                format!("{}{}", " ".repeat(indent), trimmed)
            } else {
                trimmed.to_string()
            };
            for spans in wrap_md_paragraph(&para, text_w) {
                rows.push(ChatRow::AssistantLine { spans, selected });
            }
        }
        // Compact interactive chip row (Thinking toggle, cost delta, Diff/SQL toggle, Apply/Verify/Revert).
        if turn.thought.is_some() || turn.sql.is_some() || !turn.steps.is_empty() {
            rows.push(ChatRow::TurnActions { idx });
        }
        if turn.show_steps {
            rows.extend(turn.steps.iter().enumerate().map(|(i, a)| ChatRow::Act { turn: Some(idx), i, act: a.clone(), selected: selected && act_sel == Some(i) }));
        }
        if let Some(note) = &turn.note
            && !note.trim().is_empty()
        {
            for l in wrap(note.trim(), text_w.saturating_sub(2)).into_iter().take(3) {
                rows.push(ChatRow::Note { text: l });
            }
        }
        // Expanded per-turn thinking trace
        if turn.show_thought
            && let Some((_, _, th)) = &turn.thought
        {
            let clean = th.replace('\r', "");
            let mut th_lines = Vec::new();
            for raw in clean.lines() {
                let tr = raw.trim();
                if !tr.is_empty() {
                    th_lines.extend(wrap(tr, text_w.saturating_sub(2)));
                }
            }
            let max_th = if r.height >= 24 { 10 } else { 4 };
            let total_th = th_lines.len();
            for l in th_lines.into_iter().take(max_th) {
                rows.push(ChatRow::ThoughtLine { text: l });
            }
            if total_th > max_th {
                rows.push(ChatRow::ThoughtLine { text: format!("… ({} more lines — Space a t opens full viewer)", total_th - max_th) });
            }
        }
        // Expanded per-turn SQL or inline Diff (smart hunk filtering keeps changed lines front & center)
        if turn.show_sql
            && let Some(sql) = &turn.sql
        {
            let max_code = if zoomed {
                40
            } else if r.height >= 24 {
                16
            } else if turn.show_thought && turn.thought.is_some() {
                5
            } else {
                8
            };
            let more_hint = if zoomed { "scroll with j/k" } else { "Alt+Z for fullscreen" };
            if let Some(prev) = &turn.prev_sql {
                let raw_diff = compute_sql_diff(prev, sql);
                let changed: Vec<bool> = raw_diff.iter().map(|(k, _)| *k != ' ').collect();
                let mut hunks: Vec<(char, String)> = Vec::new();
                let mut skipped_run = false;
                for (i, (k, line)) in raw_diff.into_iter().enumerate() {
                    let near = changed[i]
                        || (i > 0 && changed[i - 1])
                        || (i + 1 < changed.len() && changed[i + 1]);
                    if near {
                        if skipped_run {
                            hunks.push((' ', "···".into()));
                            skipped_run = false;
                        }
                        hunks.push((k, line));
                    } else {
                        skipped_run = true;
                    }
                }
                let total_d = hunks.len();
                for (kind, line) in hunks.into_iter().take(max_code) {
                    rows.push(ChatRow::DiffLine { kind, text: line });
                }
                if total_d > max_code {
                    rows.push(ChatRow::Note { text: format!("… {} more diff lines ({more_hint})", total_d - max_code) });
                }
            } else {
                let ls: Vec<&str> = sql.lines().collect();
                let total_s = ls.len();
                for line in ls.into_iter().take(max_code) {
                    rows.push(ChatRow::SqlLine { text: line.to_string() });
                }
                if total_s > max_code {
                    rows.push(ChatRow::Note { text: format!("… {} more SQL lines ({more_hint})", total_s - max_code) });
                }
            }
        }
        // What it wants to remember stands last, next to the prompt.
        if turn.learned.iter().any(|l| l.keep != Keep::Skipped) {
            rows.push(ChatRow::Blank);
        }
        for (i, l) in turn.learned.iter().enumerate().filter(|(_, l)| l.keep != Keep::Skipped) {
            let mut say = |text: String, first: bool| rows.extend(wrap(&text, text_w.saturating_sub(4)).into_iter().enumerate().map(|(n, text)| ChatRow::Learned { text, first: first && n == 0 }));
            if l.keep == Keep::Saved {
                say(format!("✓ Noted in {}: {}", l.file, l.fact.note), false);
                continue;
            }
            say(format!("Remember about {}?", l.topic.name()), true);
            say(l.fact.note.clone(), false);
            if !l.fact.instead.is_empty() {
                say(format!("instead of: {}", l.fact.instead), false);
            }
            let first = turn.learned.iter().position(|l| l.keep == Keep::Open) == Some(i);
            rows.push(ChatRow::LearnedKeys { turn: idx, i, first });
        }
    }

    // Live streaming turn at the bottom of the transcript!
    if let Some((steps, grounded, why, thinking, thought_ms, think_since, show_thinking, draft, step_name)) = &work_snap {
        if !rows.is_empty() {
            rows.push(ChatRow::Blank);
            rows.push(ChatRow::Divider);
            rows.push(ChatRow::Blank);
        }
        if let Some(u) = &pending_user {
            for (li, l) in wrap(u, user_w).into_iter().enumerate() {
                rows.push(ChatRow::User { text: l, first: li == 0, selected: false });
            }
            rows.push(ChatRow::Blank);
        }
        let work = app.ai.work.as_ref();
        // What was said since stands where it was said: after the question.
        let said = work.map_or(&[][..], |w| &w.said);
        if !said.is_empty() {
            rows.pop();
            rows.extend(said.iter().flat_map(|s| wrap(&format!("+ {s}"), user_w)).map(|text| ChatRow::User { text, first: false, selected: false }));
            rows.push(ChatRow::Blank);
        }
        let info = work.map_or(String::new(), |w| meta(&app.ai_model_label(), w.since.elapsed().as_millis() as u64, &w.spent()));
        rows.push(ChatRow::AssistantHeader { prov: app.ai.client.provider().badge().to_string(), meta: info, selected: false });
        let acts = work.map_or(&[][..], |w| &w.acts);
        rows.extend(acts.iter().enumerate().map(|(i, a)| ChatRow::Act { turn: None, i, act: a.clone(), selected: on_live && act_sel == Some(i) }));
        // The steps with data say more than the timeline.
        let max_steps = if acts.is_empty() { 3usize } else { 1 };
        let skip_steps = steps.len().saturating_sub(max_steps);
        for (lbl, done) in steps.iter().skip(skip_steps).filter(|s| s.0 != "looking") {
            let extra = if lbl == "reading tables" && !grounded.is_empty() {
                format!(" ({})", util::fit(&grounded.join(", "), 36))
            } else {
                String::new()
            };
            rows.push(ChatRow::LiveStep { label: lbl.clone(), done: *done, extra });
        }
        if let Some(e) = why {
            for l in wrap(&util::one_line(e, 300), text_w.saturating_sub(2)).into_iter().take(2) {
                rows.push(ChatRow::LiveError { text: l });
            }
        }
        let has_think = !thinking.trim().is_empty() || thought_ms.is_some();
        if has_think {
            rows.push(ChatRow::LiveThinkHdr);
            if *show_thinking && !thinking.trim().is_empty() {
                // It grows with every frame, and only its end is shown.
                let mut last: Vec<String> = vec![];
                for l in thinking.lines().rev().map(str::trim).filter(|l| !l.is_empty()) {
                    last.extend(wrap(&l.replace('\r', ""), text_w.saturating_sub(2)).into_iter().rev());
                    if last.len() >= 5 {
                        break;
                    }
                }
                rows.extend(last.into_iter().take(5).rev().map(|text| ChatRow::LiveThinkLine { text }));
            }
        }
        // What it asks bqx to do is shown as steps.
        let trimmed_draft = draft.split("```bqx").next().unwrap_or("").split("```note").next().unwrap_or("").trim();
        if let Some(ask) = work.and_then(|w| w.ask.as_ref()) {
            rows.push(ChatRow::Blank);
            rows.extend(wrap(&ask.text, text_w.saturating_sub(4)).into_iter().enumerate().map(|(i, text)| ChatRow::Ask { text, first: i == 0 }));
            rows.push(ChatRow::AskKeys { budget: ask.budget });
        } else if !trimmed_draft.is_empty() {
            // Strip markdown ```sql / ``` fence lines and syntax-highlight lines inside a SQL fence!
            let mut parsed: Vec<(String, bool)> = Vec::new();
            let mut in_sql = false;
            for line in trimmed_draft.lines() {
                let lt = line.trim();
                if lt.starts_with("```") {
                    in_sql = !in_sql;
                    continue;
                }
                parsed.push((line.to_string(), in_sql));
            }
            let skip = parsed.len().saturating_sub(6);
            let show: Vec<(String, bool)> = parsed.into_iter().skip(skip).collect();
            let last_i = show.len().saturating_sub(1);
            for (i, (l, is_sql)) in show.into_iter().enumerate() {
                rows.push(ChatRow::LiveDraft { text: l, is_sql, caret: i == last_i && step_name != "checking" });
            }
        } else {
            let wait_txt = if step_name == "looking" {
                "Looking at your data…".into()
            } else if step_name.starts_with("reading") {
                "Grounding tables & sample values ($0)…".into()
            } else if !thinking.is_empty() {
                format!("{} is reasoning…", app.ai.client.provider().badge())
            } else {
                format!("Waiting for {}…", app.ai.client.provider().badge())
            };
            rows.push(ChatRow::LiveWait { text: wait_txt, pulse: true });
        }
        let _ = (thought_ms, think_since);
    }

    // The cursor of the next key needs to know where everything is.
    let mut turn = None;
    let stops_at = rows.iter().enumerate().filter_map(|(y, r)| match r {
        ChatRow::User { first: true, .. } => {
            turn = Some(turn.map_or(0, |n: usize| n + 1));
            turn.filter(|n| *n < turns.len()).map(|n| ((Some(n), None), y))
        }
        ChatRow::Act { turn, i, act, .. } if act.sql.is_some() => Some(((*turn, Some(*i)), y)),
        _ => None,
    });
    let stops_at = stops_at.collect();
    let total_rows = rows.len();
    let vis = r.height as usize;
    let max_scroll = total_rows.saturating_sub(vis);
    let scroll_up = app.q().map_or(0, |q| {
        q.ai_thread.scroll_up = q.ai_thread.scroll_up.min(max_scroll);
        q.ai_thread.scroll_up
    });
    let top = total_rows.saturating_sub(vis + scroll_up);

    let mut hits = vec![(r, Hit::AiTranscript { top })];
    let x = r.x + 1;
    let w = r.width.saturating_sub(2);
    let right = x + w;

    for (vi, row) in rows.iter().skip(top).take(vis).enumerate() {
        let y = r.y + vi as u16;
        match row {
            ChatRow::Blank => {
                // The mark of the selected answer goes on through its paragraphs.
                let marked = |i: Option<usize>| matches!(i.and_then(|i| rows.get(i)), Some(ChatRow::AssistantLine { selected: true, .. }));
                if marked((top + vi).checked_sub(1)) && marked(Some(top + vi + 1)) {
                    put(b, r.x, y, 1, "▌", t.s(t.accent2));
                }
            }
            ChatRow::Divider => {
                let dw = w.saturating_sub(2) as usize;
                put(b, x + 1, y, dw as u16, &"─".repeat(dw), t.s(t.border));
            }
            ChatRow::User { text, first, selected } => {
                let rail_col = if *selected { t.accent2 } else { t.accent };
                fill(b, Rect { x, y, width: w, height: 1 }, t.raised);
                put(b, x, y, 1, "▌", t.s(rail_col).bg(t.raised));
                if *first {
                    put(b, x + 2, y, 5, " YOU ", t.bold(t.bg).bg(rail_col));
                    draw_user_text(b, x + 8, y, right.saturating_sub(1), text, t);
                } else {
                    draw_user_text(b, x + 8, y, right.saturating_sub(1), text, t);
                }
            }
            ChatRow::AssistantHeader { prov, meta, selected } => {
                if *selected {
                    put(b, r.x, y, 1, "▌", t.s(t.accent2));
                }
                let tag = format!("✦ {}", if prov.is_empty() { "AI" } else { prov.as_str() });
                let end = put(b, x, y, w, &tag, t.bold(brand));
                put(b, end + 2, y, right.saturating_sub(end + 2), meta, t.s(t.dim));
            }
            ChatRow::Act { turn, i, act, selected } => {
                let line = Rect { x, y, width: w, height: 1 };
                let hot = *selected || act.sql.is_some() && app.pointer.hover.is_some_and(|(hx, hy)| line.contains((hx, hy).into()));
                let bg = |s: Style| if hot { s.bg(t.raised) } else { s };
                if hot {
                    fill(b, line, t.raised);
                }
                let (icon, ic) = match act.state {
                    Outcome::Going => (spin(), t.bold(brand)),
                    Outcome::Good => ("✓", t.s(t.good)),
                    Outcome::Bad => ("✗", t.s(t.bad)),
                };
                let mut out = act.out.clone();
                if let Some(n) = act.bytes {
                    out += &if n == 0 { " · free".into() } else { format!(" · {}", util::bytes(n)) };
                }
                if hot && act.sql.is_some() {
                    out += if *selected { "  Enter open" } else { "  open" };
                }
                let room = w.saturating_sub(8) as usize;
                // A failure needs the room more than what it was about.
                let out = util::fit(&out, if act.state == Outcome::Bad { room * 2 / 3 } else { room / 2 });
                let ox = put_right(b, x + 8, right, y, &out, bg(t.s(if act.state == Outcome::Bad { t.warn } else { t.dim })));
                let nx = put(b, x + 2, y, 3, &format!("{:>2} ", i + 1), bg(t.s(t.faint)));
                put(b, nx, y, 1, icon, bg(ic));
                let what = util::fit(&act.what, ox.saturating_sub(nx + 4) as usize);
                put(b, nx + 2, y, ox.saturating_sub(nx + 3), &what, bg(t.s(if act.sql.is_some() { t.text } else { t.dim })));
                if act.sql.is_some() {
                    hits.push((line, Hit::AiAct(*turn, *i)));
                }
            }
            ChatRow::Ask { text, first } => {
                put(b, x + 2, y, 1, "▌", t.s(t.warn));
                put(b, x + 4, y, w.saturating_sub(4), text, if *first { t.bold(t.text) } else { t.s(t.text) });
            }
            ChatRow::AskKeys { budget } => {
                put(b, x + 2, y, 1, "▌", t.s(t.warn));
                let mut kx = x + 4;
                for (l, a, on) in [(" y  Yes ", Allow::Once, true), (" a  No more questions about the budget ", Allow::Budget, *budget), (" n  No ", Allow::No, true)] {
                    let kw = width(l) as u16;
                    if !on || kx + kw > right {
                        continue;
                    }
                    put(b, kx, y, kw, l, if a == Allow::Once { t.bold(t.pill_fg).bg(t.warn) } else { t.s(t.text).bg(t.raised) });
                    hits.push((Rect { x: kx, y, width: kw, height: 1 }, Hit::AiAllow(a)));
                    kx += kw + 1;
                }
            }
            ChatRow::Learned { text, first } => {
                put(b, x + 2, y, 1, "▌", t.s(t.accent2));
                put(b, x + 4, y, w.saturating_sub(4), text, if *first { t.bold(t.text) } else { t.s(t.dim) });
            }
            ChatRow::LearnedKeys { turn, i, first } => {
                put(b, x + 2, y, 1, "▌", t.s(t.accent2));
                let mut kx = x + 4;
                for (l, c) in [(" Save m ", 'm'), (" Edit e ", 'e'), (" Skip x ", 'x')] {
                    // The keys act on the first one.
                    let l = if *first && browsing { l } else { &l[..6] };
                    let kw = width(l) as u16;
                    if kx + kw > right {
                        break;
                    }
                    put(b, kx, y, kw, l, if c == 'm' { t.bold(t.pill_fg).bg(t.accent2) } else { t.s(t.text).bg(t.raised) });
                    hits.push((Rect { x: kx, y, width: kw, height: 1 }, Hit::AiNote(*turn, *i, c)));
                    kx += kw + 1;
                }
                let file = turns.get(*turn).and_then(|t| t.learned.get(*i)).map_or("", |l| &l.file);
                put(b, kx + 1, y, right.saturating_sub(kx + 1), &util::fit(file, right.saturating_sub(kx + 1) as usize), t.s(t.faint));
            }
            ChatRow::AssistantLine { spans, selected } => {
                if *selected {
                    put(b, r.x, y, 1, "▌", t.s(t.accent2));
                }
                draw_md_spans(b, x + 2, y, right, spans, t.s(t.text), t);
            }
            ChatRow::TurnActions { idx } => {
                if let Some(turn) = turns.get(*idx) {
                    let is_latest = *idx + 1 == turns.len();
                    let shimmer = if is_latest { app.fx.left(|w| *w == crate::ui::fx::What::Shimmer(tab_id)) } else { 0.0 };
                    draw_turn_action_row(b, x + 2, y, right, t, turn, *idx, is_latest, keys_of == Some(*idx), shimmer, &mut hits);
                }
            }
            ChatRow::Note { text } => {
                put(b, x + 3, y, w.saturating_sub(3), text, t.s(t.warn));
            }
            ChatRow::ThoughtLine { text } => {
                put(b, x + 2, y, 1, "┆", t.s(t.accent2));
                put(b, x + 4, y, w.saturating_sub(4), text, t.s(t.dim).add_modifier(Modifier::ITALIC));
            }
            ChatRow::DiffLine { kind, text } => {
                let (sym, st) = match kind {
                    '+' => ("+", t.s(t.good)),
                    '-' => ("-", t.s(t.bad)),
                    _ => (" ", t.s(t.dim)),
                };
                put(b, x + 2, y, 1, "│", t.s(t.border));
                put(b, x + 3, y, 1, sym, st);
                put(b, x + 5, y, w.saturating_sub(5), &util::fit(text, w.saturating_sub(5) as usize), st);
            }
            ChatRow::SqlLine { text } => {
                put(b, x + 2, y, 1, "│", t.s(t.accent));
                let toks = crate::sql::lex(text);
                sql_line(b, x + 4, y, w.saturating_sub(4), t, text, &toks, 0, text.len(), 0);
            }
            ChatRow::LiveStep { label, done, extra } => {
                let (icon, ic, tc) = if *done {
                    ("✓", t.s(t.good), t.s(t.dim))
                } else {
                    (spin(), t.bold(brand), t.bold(t.text))
                };
                runs(b, x + 2, y, right, &[(icon, ic), (" ", Style::new()), (label.as_str(), tc), (extra.as_str(), t.s(t.faint))]);
            }
            ChatRow::LiveError { text } => {
                put(b, x + 2, y, 1, "▌", t.s(t.bad));
                put(b, x + 4, y, w.saturating_sub(4), text, t.s(t.dim));
            }
            ChatRow::LiveThinkHdr => {
                if let Some((_, _, _, thinking, thought_ms, think_since, show_thinking, draft, _)) = &work_snap {
                    let done = !draft.trim().is_empty();
                    let next = draw_thinking_box(b, x + 2, y, w.saturating_sub(2), 0, t, thinking, *thought_ms, *think_since, done, *show_thinking, "t");
                    if next > y {
                        hits.push((Rect { x: x + 2, y, width: w.saturating_sub(2), height: 1 }, Hit::ToggleThinking));
                    }
                }
            }
            ChatRow::LiveThinkLine { text } => {
                put(b, x + 2, y, 1, "┆", t.s(t.accent2));
                put(b, x + 4, y, w.saturating_sub(4), text, t.s(t.dim).add_modifier(Modifier::ITALIC));
            }
            ChatRow::LiveDraft { text, is_sql, caret } => {
                put(b, x + 2, y, 1, "│", t.s(if *is_sql { t.accent } else { brand }));
                let avail = w.saturating_sub(5);
                let shown = util::fit(text, avail as usize);
                let end_x = if *is_sql {
                    let toks = crate::sql::lex(&shown);
                    sql_line(b, x + 4, y, avail, t, &shown, &toks, 0, shown.len(), 0);
                    (x + 4 + width(&shown) as u16).min(right)
                } else {
                    let wrapped = wrap_md_paragraph(&shown, avail as usize);
                    if let Some(first_line) = wrapped.first() {
                        draw_md_spans(b, x + 4, y, right, first_line, t.s(t.text), t)
                    } else {
                        x + 4
                    }
                };
                if *caret && end_x < right {
                    put(b, end_x, y, 1, "▍", t.bold(brand));
                }
            }
            ChatRow::LiveWait { text, pulse } => {
                let cancel_lbl = " Esc Cancel ";
                let cw = width(cancel_lbl) as u16;
                let mut lim = right;
                if lim > x + cw + 18 {
                    let cx = lim - cw;
                    put(b, cx, y, cw, cancel_lbl, t.s(t.text).bg(t.raised));
                    hits.push((Rect { x: cx, y, width: cw, height: 1 }, Hit::Do(crate::app::Action::Cancel)));
                    lim = cx.saturating_sub(2);
                }
                let tx = put(b, x + 2, y, lim.saturating_sub(x + 2), text, t.s(t.dim));
                if *pulse && tx + 10 < lim {
                    pulse_bar(b, tx + 2, y, lim.saturating_sub(tx + 2).min(24), t, brand, moving);
                }
            }
        }
    }

    // Record rendered row text for exact drag-to-copy and paint any active transcript selection.
    let sel_range = app.q().and_then(|q| q.ai_thread.normalized_transcript_sel());
    let visible_n = total_rows.saturating_sub(top).min(vis);
    if let Some(q) = app.q() {
        q.ai_thread.turns = turns;
        q.ai_thread.shown = top..top + visible_n;
        q.ai_thread.stops_at = stops_at;
        if q.ai_thread.transcript_lines.len() < total_rows {
            q.ai_thread.transcript_lines.resize(total_rows, String::new());
        } else {
            q.ai_thread.transcript_lines.truncate(total_rows);
        }
        for vi in 0..visible_n {
            let y = r.y + vi as u16;
            if y >= b.area.bottom() {
                break;
            }
            let mut s = String::with_capacity(r.width as usize);
            for cx in r.x..r.right().min(b.area.right()) {
                s.push_str(b[(cx, y)].symbol());
            }
            q.ai_thread.transcript_lines[top + vi] = s;
        }
    }
    if let Some(((r0, c0), (r1, c1))) = sel_range {
        for vi in 0..visible_n {
            let row_idx = top + vi;
            if row_idx < r0 || row_idx > r1 {
                continue;
            }
            let y = r.y + vi as u16;
            if y >= b.area.bottom() {
                break;
            }
            let col_lo = if row_idx == r0 { c0 } else { 0 };
            let col_hi = if row_idx == r1 { c1 } else { r.width as usize };
            for col in col_lo..col_hi.min(r.width as usize) {
                let cx = r.x + col as u16;
                if cx < b.area.right() {
                    b[(cx, y)].set_bg(t.sel);
                }
            }
        }
    }

    scrollbar(b, Rect { x: r.x, y: r.y, width: r.width + 1, height: r.height }, t, top, total_rows);
    app.pointer.hits.extend(hits);
    (top, scroll_up)
}

#[allow(clippy::too_many_arguments)]
fn draw_turn_action_row(
    b: &mut Buffer,
    mut cx: u16,
    y: u16,
    right: u16,
    t: &Theme,
    turn: &AiTurn,
    idx: usize,
    is_latest: bool,
    keys: bool,
    shimmer: f32,
    hits: &mut Vec<(Rect, Hit)>,
) {
    let named = |name: &str, key: char| if keys { format!(" {name} {key} ") } else { format!(" {name} ") };
    // What the AI found: the rows of its query, or how many results to choose from.
    let found: Vec<usize> = turn.found().collect();
    let found = match found[..] {
        [] => None,
        [one] => Some(named(&format!("▤ {}", turn.steps[one].out), 'o')),
        _ => Some(named(&format!("▤ {} results", found.len()), 'o')),
    };
    let show_found = |b: &mut Buffer, hits: &mut Vec<(Rect, Hit)>, cx: u16| {
        let Some(l) = &found else { return cx };
        let w = width(l) as u16;
        if cx + w > right {
            return cx;
        }
        put(b, cx, y, w, l, t.bold(t.good).bg(t.panel));
        hits.push((Rect { x: cx, y, width: w, height: 1 }, Hit::AiTurnFound(idx)));
        cx + w + 1
    };

    // 1. Collapsible Thinking pill
    if let Some((ms, _, _)) = &turn.thought {
        let arrow = if turn.show_thought { "▾" } else { "▸" };
        let lbl = named(&format!("{arrow} ◈ Thought {:.1}s", *ms as f64 / 1000.0), 't');
        let lw = width(&lbl) as u16;
        if cx + lw <= right {
            put(b, cx, y, lw, &lbl, t.s(t.accent2).bg(t.panel));
            hits.push((Rect { x: cx, y, width: lw, height: 1 }, Hit::AiTurnThought(idx)));
            cx += lw + 1;
        }
    }

    if !turn.steps.is_empty() {
        let n = turn.steps.len();
        let lbl = named(&format!("{} {n} step{}", if turn.show_steps { "▾" } else { "▸" }, if n == 1 { "" } else { "s" }), 's');
        let lw = width(&lbl) as u16;
        if cx + lw <= right {
            put(b, cx, y, lw, &lbl, t.s(t.text).bg(t.panel));
            hits.push((Rect { x: cx, y, width: lw, height: 1 }, Hit::AiTurnSteps(idx)));
            cx += lw + 1;
        }
    }

    if turn.sql.is_none() {
        show_found(b, hits, cx);
        return;
    }

    // 2. Cost delta / Dry-run status badge
    if turn.bad {
        let lbl = " ⚠ Dry-run error ";
        let lw = width(lbl) as u16;
        if cx + lw <= right {
            put(b, cx, y, lw, lbl, t.bold(t.bad).bg(t.panel));
            cx += lw + 1;
        }
    } else if let Some(delta) = format_cost_delta(turn.prev_bytes, turn.new_bytes) {
        let col = match (turn.prev_bytes, turn.new_bytes) {
            (Some(pb), Some(nb)) if nb < pb => t.good,
            (Some(pb), Some(nb)) if nb > pb => t.warn,
            _ => t.dim,
        };
        let lbl = format!(" {delta} ");
        let lw = width(&lbl) as u16;
        if cx + lw <= right {
            put(b, cx, y, lw, &lbl, t.s(col).bg(t.panel));
            if shimmer > 0.0 && col == t.good {
                crate::ui::fx::emerald_shimmer(b, Rect { x: cx, y, width: lw, height: 1 }, t.good, shimmer);
            }
            cx += lw + 1;
        }
    }

    // 3. Collapsible Diff / SQL preview pill
    let sql_lbl = named(&format!("{} {}", if turn.show_sql { "▾" } else { "▸" }, if turn.prev_sql.is_some() { "Diff" } else { "SQL" }), 'd');
    let sw = width(&sql_lbl) as u16;
    if cx + sw <= right {
        put(b, cx, y, sw, &sql_lbl, t.s(t.text).bg(t.panel));
        hits.push((Rect { x: cx, y, width: sw, height: 1 }, Hit::AiTurnSql(idx)));
        cx += sw + 1;
    }

    // 4. Applied ✓, prominent Apply (latest unapplied turn), or quiet Re-apply (older turns)
    let (ap_lbl, ap_st) = if turn.applied {
        (" Applied ✓ ".to_string(), t.s(t.good).bg(t.panel))
    } else if is_latest {
        (named("Apply", 'a'), t.bold(t.bg).bg(t.accent))
    } else {
        (named("Re-apply", 'a'), t.s(t.dim).bg(t.panel))
    };
    let aw = width(&ap_lbl) as u16;
    if cx + aw <= right {
        put(b, cx, y, aw, &ap_lbl, ap_st);
        hits.push((Rect { x: cx, y, width: aw, height: 1 }, Hit::AiTurnApply(idx)));
        cx += aw + 1;
    }
    cx = show_found(b, hits, cx);

    // 5. Verify Refactor v (only when before & after SQL both exist and valid)
    if turn.prev_sql.is_some() && !turn.bad {
        let vlbl = named("Verify", 'v');
        let vw = width(&vlbl) as u16;
        if cx + vw <= right {
            put(b, cx, y, vw, &vlbl, t.s(t.accent2).bg(t.panel));
            hits.push((Rect { x: cx, y, width: vw, height: 1 }, Hit::AiTurnVerify(idx)));
            cx += vw + 1;
        }
    }

    // 6. Revert u (when prior SQL exists)
    if turn.prev_sql.is_some() {
        let rlbl = named("Revert", 'u');
        let rw = width(&rlbl) as u16;
        if cx + rw <= right {
            put(b, cx, y, rw, &rlbl, t.s(t.dim).bg(t.panel));
            hits.push((Rect { x: cx, y, width: rw, height: 1 }, Hit::AiTurnRevert(idx)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_stand_in_line() {
        let t = ["| City | Paid |", "|---|---:|", "| **Oslo** | 9,030 |", "| Rome | 48 |"];
        let show = |w| md_table(&t, w).iter().map(|l| l[0].1.clone()).collect::<Vec<_>>();
        assert_eq!(show(40), ["City   Paid", "Oslo  9,030", "Rome     48"]);
        assert!(show(12).iter().all(|l| width(l) <= 12), "{:?}", show(12));
        assert!(is_rule("|:--|--:|") && !is_rule("| a |"));
    }
}
