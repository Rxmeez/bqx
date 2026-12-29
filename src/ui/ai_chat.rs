//! Switchable bottom-pane Multi-Turn AI Chat renderer (`RESULTS | ✦ AI | PLAN`).
//! Keeps SQL Editor 100% full-width above, supports both Q&A and iterative SQL
//! editing with per-turn collapsible thinking, inline SQL/diff preview, cost
//! delta badges, 1-click Apply/Verify/Revert, and an auto-expanding prompt box
//! with `[[ query1 ]]` paste chip hover previews.
use super::*;
use crate::app::ai_chat::{AiTurn, compute_sql_diff, format_cost_delta};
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
    let effort = app.ai.client.effort();
    let model = app.cfg.ai.ask_model.clone();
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
    let zlbl = if zoomed { " ⤡ Split " } else { " ⤢ Full " };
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

    // Clickable Provider/Model badge
    let model_short = if model.is_empty() || model == "default" {
        effort.id().to_string()
    } else {
        format!("{} · {}", util::fit(&model, 16), effort.id())
    };
    let plbl = format!(" {} {} · {model_short} ", prov.icon(), prov.badge());
    let pw = width(&plbl) as u16;
    if right > x0 + pw + 4 {
        let px = right - pw;
        put(b, px, r.y, pw, &plbl, t.bold(brand).bg(t.raised));
        hdr_hits.push((Rect { x: px, y: r.y, width: pw, height: 1 }, Hit::AiBadge));
    }
    app.pointer.hits.extend(hdr_hits);

    if r.height < 4 || r.width < 24 {
        return None;
    }

    // 2. Measure the docked auto-expanding prompt input box at the bottom of the AI pane.
    let typing = app.q().is_some_and(|q| q.ai_thread.typing);
    let send_lbl = " Send ↵ ";
    let send_w = width(send_lbl) as u16;
    let input_x = r.x + 2;
    let input_w = r.width.saturating_sub(send_w + 5).max(16);
    let (input_lines, has_pastes) = app
        .q()
        .map(|q| {
            let (ls, _) = q.ai_thread.input.wrap_lines(input_w as usize);
            (ls.len(), q.ai_thread.input.has_active_pastes())
        })
        .unwrap_or((1, false));
    let max_input_h = (r.height / 3).clamp(1, 4) as usize;
    let input_h = input_lines.clamp(1, max_input_h) as u16;
    // Prompt area occupies: 1 separator/hint row + `input_h` rows at the bottom.
    let prompt_sep_y = r.bottom().saturating_sub(input_h + 1);
    let transcript_rect = Rect {
        x: r.x + 1,
        y: r.y + 1,
        width: r.width.saturating_sub(2),
        height: prompt_sep_y.saturating_sub(r.y + 1),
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

    // 4. Render calm docked prompt separator (no duplicate status-bar hints!) + input box.
    if prompt_sep_y > r.y && prompt_sep_y < r.bottom() {
        for cx in r.x..r.right() {
            put(b, cx, prompt_sep_y, 1, "─", t.s(t.border));
        }
        let sep_badge: Option<(String, Color)> = if has_pastes {
            Some((" hover [[ … ]] to preview ".into(), t.accent2))
        } else if hidden_below > 0 {
            Some((format!(" ↓ {hidden_below} newer lines · G bottom "), t.accent2))
        } else if hidden_above > 0 {
            Some((format!(" ↑ {hidden_above} earlier lines · wheel / PgUp "), t.faint))
        } else {
            None
        };
        if let Some((badge, col)) = sep_badge {
            let bw = width(&badge) as u16;
            if r.width > bw + 8 {
                let bx = r.right().saturating_sub(bw + 1);
                put(b, bx, prompt_sep_y, bw, &badge, t.s(col));
            }
        }
    }

    let input_area = Rect { x: r.x, y: prompt_sep_y + 1, width: r.width, height: r.bottom().saturating_sub(prompt_sep_y + 1) };
    if input_area.height == 0 {
        return None;
    }
    fill(b, input_area, t.panel);
    let bar_col = if focused && typing { t.accent2 } else { t.border };
    for row in 0..input_area.height {
        put(b, input_area.x, input_area.y + row, 1, if focused && typing { "▌" } else { "▎" }, t.s(bar_col).bg(t.panel));
    }
    put(b, input_area.x + 1, input_area.y, 1, "›", t.bold(if focused && typing { t.accent2 } else { t.dim }).bg(t.panel));

    let field_rect = Rect { x: input_x, y: input_area.y, width: input_w, height: input_area.height };
    app.pointer.hits.push((Rect { x: input_area.x, y: input_area.y, width: input_area.width.saturating_sub(send_w + 2), height: input_area.height }, Hit::AiChatInput));

    // Right-aligned Send pill
    let sx = input_area.right().saturating_sub(send_w + 1);
    let has_text = app.q().is_some_and(|q| !q.ai_thread.input.text.trim().is_empty());
    let busy = app.ai.work.as_ref().is_some_and(|w| w.tab == tab_id && w.sql);
    let send_st = if busy {
        t.s(t.dim).bg(t.raised)
    } else if has_text {
        t.bold(t.bg).bg(t.accent2)
    } else {
        t.s(t.dim).bg(t.raised)
    };
    if sx > field_rect.right() {
        put(b, sx, input_area.y, send_w, send_lbl, send_st);
        app.pointer.hits.push((Rect { x: sx, y: input_area.y, width: send_w, height: 1 }, Hit::AiChatSend));
    }

    let placeholder = if has_turns {
        "Ask a follow-up (e.g. \"group by country\", \"why is this slow?\", or paste SQL)…"
    } else if has_sql_in_editor {
        "Describe the query change, optimize, or explain this query…"
    } else {
        "Describe the query or ask a question about your tables…"
    };

    let mut chip_hits = vec![];
    let caret = app.q().map(|q| {
        multiline_field(b, field_rect, &t, &q.ai_thread.input, placeholder, focused && typing, &mut chip_hits)
    });
    app.pointer.hits.extend(chip_hits);
    caret.filter(|_| focused && typing)
}

fn draw_empty_welcome(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, brand: Color, has_sql: bool) {
    if r.height < 2 || r.width < 20 {
        return;
    }
    let prov = app.ai.client.provider();
    let x = r.x + 2;
    let w = r.width.saturating_sub(4);
    let top_pad = if r.height >= 8 { 2 } else if r.height >= 5 { 1 } else { 0 };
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

/// Wraps `text` using `first_w` for the first line (e.g. after an inline `✦ Claude: `
/// prefix) and `rest_w` for every subsequent continuation line so no character clips.
fn wrap_first(text: &str, first_w: usize, rest_w: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut limit = first_w.max(8);
    for word in text.split_whitespace() {
        let ww = width(word);
        if cur.is_empty() {
            cur.push_str(word);
        } else if width(&cur) + 1 + ww <= limit {
            cur.push(' ');
            cur.push_str(word);
        } else {
            out.push(std::mem::take(&mut cur));
            limit = rest_w.max(8);
            cur.push_str(word);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// One pre-laid-out visual row in the scrollable AI conversation transcript.
enum ChatRow {
    Blank,
    User { text: String, first: bool, selected: bool },
    Assistant { prov: String, text: String, first: bool, selected: bool },
    TurnActions { idx: usize },
    Note { text: String },
    ThoughtLine { text: String },
    DiffLine { kind: char, text: String },
    SqlLine { text: String },
    LiveStep { label: String, done: bool, extra: String },
    LiveError { text: String },
    LiveThinkHdr,
    LiveThinkLine { text: String },
    LiveDraft { text: String, is_sql: bool, caret: bool },
    LiveWait { text: String, pulse: bool },
}

#[allow(clippy::too_many_arguments)]
fn draw_transcript(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, brand: Color, focused: bool, moving: bool, zoomed: bool) -> (usize, usize) {
    if r.height == 0 || r.width < 16 {
        return (0, 0);
    }
    let tab_id = app.tabs[app.active].id;
    let body_w = r.width.saturating_sub(4) as usize;
    let text_w = body_w.saturating_sub(2).max(12);

    // Snapshot turns + live work cleanly so we can lay out every row and then paint the visible slice.
    let (turns, sel_idx, browsing, pending_user) = match app.q() {
        Some(q) => (q.ai_thread.turns.clone(), q.ai_thread.selected_idx(), focused && !q.ai_thread.typing, q.ai_thread.pending_user.clone()),
        None => return (0, 0),
    };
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
        }
        let selected = browsing && sel_idx == Some(idx);
        for (li, line) in wrap(&turn.user, text_w).into_iter().enumerate() {
            rows.push(ChatRow::User { text: line, first: li == 0, selected });
        }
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
        let tag_label = format!("✦ {}: ", if turn.provider.is_empty() { "AI" } else { turn.provider.as_str() });
        let tag_w = width(&tag_label);
        let mut first_asst = true;
        for raw_l in prose.lines() {
            let trimmed = raw_l.trim();
            if trimmed.is_empty() {
                continue;
            }
            let first_w = if first_asst { body_w.saturating_sub(tag_w).max(12) } else { text_w };
            for l in wrap_first(trimmed, first_w, text_w) {
                rows.push(ChatRow::Assistant { prov: turn.provider.clone(), text: l, first: first_asst, selected });
                first_asst = false;
            }
        }
        // Compact interactive chip row (Thinking toggle, cost delta, Diff/SQL toggle, Apply/Verify/Revert).
        if turn.thought.is_some() || turn.sql.is_some() {
            rows.push(ChatRow::TurnActions { idx });
        }
        if let Some(note) = &turn.note
            && !note.trim().is_empty()
        {
            for l in wrap(note.trim(), text_w.saturating_sub(2)).into_iter().take(2) {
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
            let max_code = if zoomed { 40 } else if r.height >= 24 { 16 } else { 8 };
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
    }

    // Live streaming turn at the bottom of the transcript!
    if let Some((steps, grounded, why, thinking, thought_ms, think_since, show_thinking, draft, step_name)) = &work_snap {
        if !rows.is_empty() {
            rows.push(ChatRow::Blank);
        }
        if let Some(u) = &pending_user {
            for (li, l) in wrap(u, text_w).into_iter().enumerate() {
                rows.push(ChatRow::User { text: l, first: li == 0, selected: false });
            }
        }
        let max_steps = 3usize;
        let skip_steps = steps.len().saturating_sub(max_steps);
        for (lbl, done) in steps.iter().skip(skip_steps) {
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
                let clean = thinking.replace('\r', "");
                let mut th_lines = Vec::new();
                for raw in clean.lines() {
                    let tr = raw.trim();
                    if !tr.is_empty() {
                        th_lines.extend(wrap(tr, text_w.saturating_sub(2)));
                    }
                }
                let skip = th_lines.len().saturating_sub(5);
                for l in th_lines.into_iter().skip(skip) {
                    rows.push(ChatRow::LiveThinkLine { text: l });
                }
            }
        }
        let trimmed_draft = draft.trim();
        if !trimmed_draft.is_empty() {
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
            let wait_txt = if step_name.starts_with("reading") {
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

    let total_rows = rows.len();
    let vis = r.height as usize;
    let max_scroll = total_rows.saturating_sub(vis);
    let scroll_up = app.q().map_or(0, |q| {
        q.ai_thread.scroll_up = q.ai_thread.scroll_up.min(max_scroll);
        q.ai_thread.scroll_up
    });
    let top = total_rows.saturating_sub(vis + scroll_up);

    let mut hits = vec![];
    let x = r.x + 1;
    let w = r.width.saturating_sub(2);
    let right = x + w;

    for (vi, row) in rows.iter().skip(top).take(vis).enumerate() {
        let y = r.y + vi as u16;
        match row {
            ChatRow::Blank => {}
            ChatRow::User { text, first, selected } => {
                if *selected {
                    put(b, r.x, y, 1, "▌", t.s(t.accent2));
                }
                if *first {
                    runs(b, x, y, right, &[("› ", t.bold(t.accent)), (text.as_str(), t.bold(t.text))]);
                } else {
                    put(b, x + 2, y, w.saturating_sub(2), text, t.bold(t.text));
                }
            }
            ChatRow::Assistant { prov, text, first, selected } => {
                if *selected {
                    put(b, r.x, y, 1, "▌", t.s(t.accent2));
                }
                if *first {
                    let tag = format!("✦ {}: ", if prov.is_empty() { "AI" } else { prov.as_str() });
                    runs(b, x, y, right, &[(&tag, t.bold(brand)), (text.as_str(), t.s(t.text))]);
                } else {
                    put(b, x + 2, y, w.saturating_sub(2), text, t.s(t.text));
                }
            }
            ChatRow::TurnActions { idx } => {
                if let Some(turn) = turns.get(*idx) {
                    let is_latest = *idx + 1 == turns.len();
                    draw_turn_action_row(b, x + 2, y, right, t, turn, *idx, is_latest, &mut hits);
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
                    put(b, x + 4, y, avail, &shown, t.s(t.text))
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
    hits: &mut Vec<(Rect, Hit)>,
) {
    // 1. Collapsible Thinking pill
    if let Some((ms, _, _)) = &turn.thought {
        let arrow = if turn.show_thought { "▾" } else { "▸" };
        let lbl = format!(" {arrow} ◈ Thought {:.1}s ", *ms as f64 / 1000.0);
        let lw = width(&lbl) as u16;
        if cx + lw <= right {
            put(b, cx, y, lw, &lbl, t.s(t.accent2).bg(t.panel));
            hits.push((Rect { x: cx, y, width: lw, height: 1 }, Hit::AiTurnThought(idx)));
            cx += lw + 1;
        }
    }

    if turn.sql.is_none() {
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
            cx += lw + 1;
        }
    }

    // 3. Collapsible Diff / SQL preview pill
    let sql_lbl = match (turn.show_sql, turn.prev_sql.is_some()) {
        (true, true) => " ▾ Diff d ",
        (false, true) => " ▸ Diff d ",
        (true, false) => " ▾ SQL d ",
        (false, false) => " ▸ SQL d ",
    };
    let sw = width(sql_lbl) as u16;
    if cx + sw <= right {
        put(b, cx, y, sw, sql_lbl, t.s(t.text).bg(t.panel));
        hits.push((Rect { x: cx, y, width: sw, height: 1 }, Hit::AiTurnSql(idx)));
        cx += sw + 1;
    }

    // 4. Applied ✓, prominent Apply (latest unapplied turn), or quiet Re-apply (older turns)
    let (ap_lbl, ap_st) = if turn.applied {
        (" Applied ✓ ", t.s(t.good).bg(t.panel))
    } else if is_latest {
        (" Apply a ", t.bold(t.bg).bg(t.accent))
    } else {
        (" Re-apply ", t.s(t.dim).bg(t.panel))
    };
    let aw = width(ap_lbl) as u16;
    if cx + aw <= right {
        put(b, cx, y, aw, ap_lbl, ap_st);
        hits.push((Rect { x: cx, y, width: aw, height: 1 }, Hit::AiTurnApply(idx)));
        cx += aw + 1;
    }

    // 5. Verify Refactor v (only when before & after SQL both exist and valid)
    if turn.prev_sql.is_some() && !turn.bad {
        let vlbl = " Verify v ";
        let vw = width(vlbl) as u16;
        if cx + vw <= right {
            put(b, cx, y, vw, vlbl, t.s(t.accent2).bg(t.panel));
            hits.push((Rect { x: cx, y, width: vw, height: 1 }, Hit::AiTurnVerify(idx)));
            cx += vw + 1;
        }
    }

    // 6. Revert u (when prior SQL exists)
    if turn.prev_sql.is_some() {
        let rlbl = " Revert u ";
        let rw = width(rlbl) as u16;
        if cx + rw <= right {
            put(b, cx, y, rw, rlbl, t.s(t.dim).bg(t.panel));
            hits.push((Rect { x: cx, y, width: rw, height: 1 }, Hit::AiTurnRevert(idx)));
        }
    }
}
