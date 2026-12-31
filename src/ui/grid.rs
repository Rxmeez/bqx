use super::*;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use crate::bq::types::{Job, Ty};
use crate::grid::ops::{self, compact};
use crate::grid::sheet::Kind as SheetKind;
use crate::ui::fx::What;

/// The lower pane of a query tab: switchable between `RESULTS`, `✦ AI`, and `PLAN`.
/// Returns an optional cursor caret position when `✦ AI` prompt input is focused.
pub fn results(b: &mut Buffer, r: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme;
    let tab = app.tabs[app.active].id;
    let focused = app.focus == Focus::Results && app.overlay.is_none();
    let usd = app.cfg.usd_per_tib;
    let moving = app.cfg.animations;
    let ai_enabled = app.cfg.ai.enabled;
    let bottom_view = app.q().map_or(BottomView::Results, |q| q.bottom);

    if bottom_view == BottomView::Ai {
        return super::ai_chat::draw(b, r, app);
    }
    if app.focus == Focus::Editor
        && app.ai.work.as_ref().is_some_and(|w| w.sql && w.tab == tab)
    {
        draft(b, r, app);
        return None;
    }
    if bottom_view == BottomView::Plan {
        let has_job = app.q().is_some_and(|q| q.job.is_some());
        let x0 = super::ai_chat::bottom_tabs(b, r, app, "RESULTS", focused);
        let mut plan_hits = vec![];
        if ai_enabled && has_job && r.width >= 52 {
            let opt_lbl = " O  Optimize slow stage with AI ";
            let ow = width(opt_lbl) as u16;
            if r.right().saturating_sub(1) > x0 + ow + 2 {
                let ox = put_right(b, x0 + 2, r.right() - 1, r.y, opt_lbl, t.bold(t.bg).bg(t.accent2));
                plan_hits.push((Rect { x: ox, y: r.y, width: ow, height: 1 }, Hit::Do(crate::app::Action::OptimizePlan)));
            }
        }
        let inner = Rect { x: r.x + 2, y: r.y + 1, width: r.width.saturating_sub(3), height: r.height.saturating_sub(1) };
        let q = app.q()?;
        match &q.job {
            Some(j) => {
                let n = plan(b, inner, &t, j, usd, q.plan_top);
                q.plan_top = q.plan_top.min(n.saturating_sub(inner.height as usize));
            }
            None => _ = put(b, inner.x, inner.y + 1, inner.width, "The plan appears once a query has run", t.s(t.dim)),
        }
        app.pointer.hits.extend(plan_hits);
        return None;
    }
    let q = app.q()?;
    let mid = r.y + r.height / 2;
    match &q.state {
        RunState::Idle => {
            start(b, r, app, focused);
        }
        RunState::Running { since, live, cancel, job, usual } => {
            let ms = since.elapsed().as_millis() as i64;
            running::draw(b, r, &t, &running::Run { ms, cancel: *cancel, sent: job.is_some(), live: live.as_ref(), usual: *usual, moving }, focused);
        }
        RunState::Failed(m) if m.contains("was cancelled") => {
            super::ai_chat::bottom_tabs(b, r, app, "CANCELLED", focused);
            put(b, r.x + 2, r.y + 2, r.width.saturating_sub(3), "Stopped at your request", t.s(t.dim));
        }
        // Once the text has been fixed, the old message is history.
        RunState::Failed(_) if matches!(q.dry, Dry::Ok(_)) && q.sql != q.statement_text() => {
            super::ai_chat::bottom_tabs(b, r, app, "READY", focused);
            put(b, r.x + 2, r.y + 2, r.width.saturating_sub(3), "The error of the last run is gone. Ctrl+Enter runs the query", t.s(t.dim));
        }
        RunState::Failed(m) => {
            let err_text = m.clone();
            let placed = matches!(q.dry, Dry::Err(_, Some(_)));
            super::ai_chat::bottom_tabs(b, r, app, "ERROR", focused);
            // Errors raised while running have no place in the text.
            let w = r.width.saturating_sub(6) as usize;
            let mut y = r.y + 2;
            let ai_enabled = app.cfg.ai.enabled;
            let sugg = app.error_suggestions(&err_text);
            let err_start_y = r.y + 2;
            let max_err_rows = r.height.saturating_sub(if sugg.is_empty() { 5 } else { 7 }) as usize;
            for l in wrap(&err_text, w).iter().take(max_err_rows.max(1)) {
                put(b, r.x + 2, y, 1, "▌", t.s(t.bad));
                put(b, r.x + 4, y, w as u16, l, t.s(t.text));
                y += 1;
            }
            if y > err_start_y {
                app.pointer.hits.push((Rect { x: r.x + 2, y: err_start_y, width: r.width.saturating_sub(4), height: y - err_start_y }, Hit::CopyText(err_text.clone())));
            }
            if !sugg.is_empty() && y + 1 < r.bottom() {
                let hint = format!("Did you mean: {}?", sugg.join(", "));
                put(b, r.x + 4, y + 1, r.width.saturating_sub(6), &util::fit(&hint, w), t.bold(t.warn));
                y += 2;
            }
            if y + 1 < r.bottom() {
                let mut bx = r.x + 4;
                if let Some(n) = app.next.as_ref().filter(|n| n.ready) {
                    let l = format!(" Ctrl+N  {} ", n.label);
                    let e = put(b, bx, y + 1, r.right().saturating_sub(bx + 1), &l, t.bold(t.bg).bg(t.accent2));
                    app.pointer.hits.push((Rect { x: bx, y: y + 1, width: e - bx, height: 1 }, Hit::Do(crate::app::Action::Next)));
                    bx = e + 2;
                }
                if ai_enabled {
                    let fix_lbl = " F  Fix with AI ";
                    let fw = width(fix_lbl) as u16;
                    if bx + fw < r.right() {
                        let fe = put(b, bx, y + 1, r.right().saturating_sub(bx + 1), fix_lbl, t.bold(t.bg).bg(t.accent));
                        app.pointer.hits.push((Rect { x: bx, y: y + 1, width: fe - bx, height: 1 }, Hit::Do(crate::app::Action::Fix)));
                        bx = fe + 2;
                    }
                }
                let copy_lbl = " y  Copy error ";
                let cw = width(copy_lbl) as u16;
                if bx + cw < r.right() {
                    let ce = put(b, bx, y + 1, r.right().saturating_sub(bx + 1), copy_lbl, t.s(t.text).bg(t.raised));
                    app.pointer.hits.push((Rect { x: bx, y: y + 1, width: ce - bx, height: 1 }, Hit::CopyText(err_text)));
                    bx = ce + 2;
                }
                if placed && bx + 16 < r.right() {
                    put(b, bx, y + 1, r.right().saturating_sub(bx + 1), "Failing token underlined in editor", t.s(t.dim));
                }
            }
        }
        RunState::Done if q.grid.is_none() => {
            let children = q.children.len();
            let what = q.job.as_ref().map(|j| j.statement.to_lowercase().replace('_', " ")).unwrap_or_default();
            let affected = q.affected;
            let took = q.took;
            super::ai_chat::bottom_tabs(b, r, app, "DONE", focused);
            let s = match affected {
                Some(n) => format!("✓ {} rows affected in {}", util::count(n as u64), util::duration(took)),
                None => format!("✓ {} finished in {}", if what.is_empty() { "statement" } else { &what }, util::duration(took)),
            };
            put(b, r.x + (r.width.saturating_sub(width(&s) as u16)) / 2, mid, r.width, &s, t.bold(t.good));
            if children > 0 && mid + 2 < r.bottom() {
                let btn = format!(" J  Browse {children} script statements ");
                let bx = r.x + (r.width.saturating_sub(width(&btn) as u16)) / 2;
                let e = put(b, bx, mid + 2, r.width, &btn, t.bold(t.bg).bg(t.accent2));
                app.pointer.hits.push((Rect { x: bx, y: mid + 2, width: e.saturating_sub(bx), height: 1 }, Hit::Do(crate::app::Action::ScriptJobs)));
            }
        }
        RunState::Done => {
            let heading = match &q.cte_label {
                Some(name) => format!("RESULTS · CTE: {name}"),
                None => "RESULTS".into(),
            };
            draw(b, r, app, &heading, false);
        }
    }
    None
}

/// The query a model is writing, with live step timeline, streaming thinking
/// preview (which folds once SQL begins), animated progress bar, and caret.
fn draft(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme;
    let prov = app.ai.client.provider();
    let effort = app.ai.client.effort();
    let model = app.cfg.ai.ask_model.clone();
    let moving = app.cfg.animations;
    let brand = super::logos::brand_color(Some(prov), &t);
    let Some(w) = app.ai.work.as_ref() else { return };

    // Header row: DRAFT + provider/model/effort pill + grounded tag + elapsed + Cancel button.
    let x0 = title(b, r, &t, "DRAFT", false);
    let mut hits = vec![];
    let mut right = r.right().saturating_sub(1);
    let cancel_lbl = " Esc Cancel ";
    let cw = width(cancel_lbl) as u16;
    if right > x0 + cw + 12 {
        let cx = right - cw;
        put(b, cx, r.y, cw, cancel_lbl, t.s(t.text).bg(t.raised));
        hits.push((Rect { x: cx, y: r.y, width: cw, height: 1 }, Hit::Do(crate::app::Action::Cancel)));
        right = cx.saturating_sub(2);
    }
    let elapsed = format!("{:.1}s", w.since.elapsed().as_secs_f64());
    let stats = if w.chars > 0 {
        format!("{elapsed} · {} chars", util::count(w.chars as u64))
    } else {
        elapsed
    };
    if right > x0 + width(&stats) as u16 + 10 {
        right = put_right(b, x0 + 8, right, r.y, &stats, t.s(t.dim)).saturating_sub(2);
    }
    let model_short = if model.is_empty() || model == "default" {
        effort.id().to_string()
    } else {
        format!("{} · {}", util::fit(&model, 18), effort.id())
    };
    let badge = format!(" {} {} · {model_short} ", prov.icon(), prov.badge());
    let mut hx = put(b, x0, r.y, right.saturating_sub(x0), &badge, t.bold(brand).bg(t.raised));
    if !w.grounded.is_empty() && hx + 12 < right {
        let mut ctx_tag = if w.has_context { " + context.md".to_string() } else { String::new() };
        ctx_tag += &crate::app::notes::count(w.used);
        let g = format!("  {} table{}{ctx_tag}", w.grounded.len(), if w.grounded.len() == 1 { "" } else { "s" });
        hx = put(b, hx, r.y, right.saturating_sub(hx), &g, t.s(t.dim));
    }
    if hx + 4 < right {
        put(b, hx + 2, r.y, right.saturating_sub(hx + 2), &w.step, t.s(t.accent2));
    }

    let (x, room) = (r.x + 2, r.width.saturating_sub(4));
    if room < 12 || r.height < 4 {
        return;
    }
    let mut y = r.y + 2;

    // Live step timeline (show up to 3 most recent steps so the SQL pane stays generous).
    let max_steps = if r.height >= 16 { 3 } else if r.height >= 10 { 2 } else { 1 };
    let skip_steps = w.steps.len().saturating_sub(max_steps);
    for (label, done) in w.steps.iter().skip(skip_steps) {
        if y >= r.bottom().saturating_sub(1) {
            break;
        }
        let (icon, ic, tc) = if *done {
            ("✓", t.s(t.good), t.s(t.dim))
        } else {
            (spin(), t.bold(brand), t.bold(t.text))
        };
        let extra = if label == "reading tables" && !w.grounded.is_empty() {
            format!(" ({})", util::fit(&w.grounded.join(", "), 36))
        } else {
            String::new()
        };
        runs(b, x, y, x + room, &[(icon, ic), (" ", Style::new()), (label, tc), (&extra, t.s(t.faint))]);
        y += 1;
    }

    // Repair error callout, if BigQuery rejected the previous attempt.
    if let Some(e) = &w.why {
        for l in wrap(&util::one_line(e, 400), room.saturating_sub(2) as usize).iter().take(2) {
            if y >= r.bottom().saturating_sub(1) {
                break;
            }
            put(b, x, y, 1, "▌", t.s(t.bad));
            put(b, x + 2, y, room.saturating_sub(2), l, t.s(t.dim));
            y += 1;
        }
    }

    let sql = crate::ai::partial_sql(&w.draft);
    let has_sql = !sql.is_empty();

    // Collapsible AI thinking disclosure (starts collapsed with a live 1-line snippet;
    // click or press `Space a t` to expand/collapse full reasoning inline).
    if y < r.bottom().saturating_sub(1) {
        let max_think = if r.height >= 16 { 6 } else { 3 };
        let th_y = y;
        let next_y = draw_thinking_box(b, x, y, room, max_think, &t, &w.thinking, w.thought_ms, w.think_since, has_sql, w.show_thinking, "Space a t");
        if next_y > y {
            hits.push((Rect { x, y: th_y, width: room, height: 1 }, Hit::ToggleThinking));
            y = next_y;
        }
    }

    if !has_sql {
        if y + 1 < r.bottom() {
            y += 1;
            let wait_txt = if w.step.starts_with("reading") {
                "Finding the tables and values this is about".into()
            } else if !w.thinking.is_empty() {
                format!("{} is reasoning through the query…", prov.badge())
            } else {
                format!("Waiting for {} ({model})", prov.badge())
            };
            put(b, x, y, room, &wait_txt, t.s(t.dim));
            if y + 1 < r.bottom() {
                pulse_bar(b, x, y + 1, room.min(44), &t, brand, moving);
            }
        }
        app.pointer.hits.extend(hits);
        return;
    }

    // Leave a 1-row separator before the live streaming SQL block when space permits.
    if y + 2 < r.bottom() {
        y += 1;
    }
    let h = r.bottom().saturating_sub(y);
    if h == 0 {
        app.pointer.hits.extend(hits);
        return;
    }
    let total_lines = sql.lines().count();
    let top = total_lines.saturating_sub(h as usize);
    sql_block(b, Rect { x, y, width: room, height: h }, &t, &sql, top);
    // Streaming caret at the end of the last visible SQL line while tokens are flowing.
    if w.step != "checking"
        && let Some(last_line) = sql.lines().last()
    {
        let visible_row = total_lines.saturating_sub(1).saturating_sub(top) as u16;
        let cy = y + visible_row;
        let cx = x + (width(last_line) as u16).min(room.saturating_sub(1));
        if cy < r.bottom() && cx < x + room {
            put(b, cx, cy, 1, "▍", t.bold(brand));
        }
    }
    app.pointer.hits.extend(hits);
}

/// Before anything has run: past queries one key away.
fn start(b: &mut Buffer, r: Rect, app: &mut App, focused: bool) {
    let t = app.theme;
    let recent = app.recent();
    if recent.is_empty() {
        super::ai_chat::bottom_tabs(b, r, app, "RESULTS", focused);
        let auth_issue = app.toast.as_ref().is_some_and(|m| m.text.contains("credentials") || m.text.contains("Google login expired"))
            || app.q().is_some_and(|q| matches!(&q.dry, Dry::Err(m, _) if m.contains("credentials") || m.contains("Google login expired")));
        if auth_issue && r.height >= 10 && r.width >= 56 {
            let cw = 64u16.min(r.width.saturating_sub(4));
            let cx = r.x + (r.width.saturating_sub(cw)) / 2;
            let cy = r.y + (r.height.saturating_sub(6)) / 2;
            let box_r = Rect { x: cx, y: cy, width: cw, height: 6 };
            fill(b, box_r, t.raised);
            for xx in box_r.x..box_r.right() {
                put(b, xx, box_r.y, 1, "▔", t.s(t.warn).bg(t.raised));
            }
            put(b, cx + 2, cy + 1, cw - 4, "Connect Google Cloud to run BigQuery queries", t.bold(t.text));
            let cmd = "gcloud auth application-default login";
            let btn = " Copy command ";
            let bx = put_right(b, cx + 2, box_r.right() - 2, cy + 3, btn, t.bold(t.bg).bg(t.accent));
            put(b, cx + 2, cy + 3, bx.saturating_sub(cx + 3), cmd, t.s(t.accent2));
            app.pointer.hits.push((Rect { x: bx, y: cy + 3, width: width(btn) as u16, height: 1 }, Hit::CopyText(cmd.into())));
            put(b, cx + 2, cy + 4, cw - 4, "Or open local files offline:  bqx data.parquet", t.s(t.dim));
            return;
        }
        let rows = [
            ("Ctrl+Enter", "run the statement under the cursor", crate::app::Action::Run),
            ("Ctrl+O", "jump to any table", crate::app::Action::FindTable),
            ("Ctrl+K", "find anything or run any command", crate::app::Action::Palette),
            ("Space D D", "open or create a mini-dashboard", crate::app::Action::Dashboards),
            ("Space f q", "open saved .sql library", crate::app::Action::SavedFiles),
            ("Space a p", "configure AI provider & model", crate::app::Action::AiProvider),
        ];
        let take = rows.len().min(r.height.saturating_sub(2) as usize);
        let card_w = 56u16.min(r.width.saturating_sub(4));
        let start_y = r.y + r.height.saturating_sub(take as u16) / 2;
        let mut card_x = r.x + r.width.saturating_sub(card_w) / 2;
        // The mark stands beside the keys, where there is room for all of it.
        let (mw, mh) = (super::logos::BQX_W, super::logos::LOGO_H);
        if r.height >= mh + 3 && r.width >= mw + card_w + 6 {
            let left = r.x + (r.width - mw - card_w - 4) / 2;
            super::logos::bqx(b, Rect { x: left, y: start_y + take as u16 / 2 - mh / 2, width: mw, height: mh }, t.panel, &t);
            card_x = left + mw + 4;
        }
        for (i, (k, v, act)) in rows.iter().take(take).enumerate() {
            let y = start_y + i as u16;
            if y < r.bottom() {
                let kw = 11u16.min(card_w / 3);
                put_right(b, card_x, card_x + kw, y, k, t.s(t.accent));
                let end = put(b, card_x + kw + 2, y, card_w.saturating_sub(kw + 2), v, t.s(t.dim));
                app.pointer.hits.push((Rect { x: card_x, y, width: end.saturating_sub(card_x), height: 1 }, Hit::Do(*act)));
            }
        }
        return;
    }
    let mut r = r;
    let used = if r.width >= 96 { app.favourites() } else { vec![] };
    let on_tables = app.start_sel.0 && !used.is_empty();
    let len = if on_tables { used.len() } else { recent.len() };
    app.start_sel = (on_tables, app.start_sel.1.min(len - 1));
    let row = app.start_sel.1;
    if !used.is_empty() {
        let w = (r.width * 2 / 5).min(64);
        let side = Rect { x: r.right() - w, width: w, ..r };
        r.width -= w + 1;
        let x = title(b, side, &t, "MOST USED TABLES", focused && on_tables);
        put_right(b, x, side.right() - 2, r.y, "Ctrl+E explores all", t.s(t.faint));
        for (n, (tr, item)) in used.iter().enumerate().take(side.height.saturating_sub(1) as usize) {
            let y = side.y + 1 + n as u16;
            let line = Rect { y, height: 1, ..side };
            if focused && on_tables && n == row {
                fill(b, line, t.sel);
            }
            let tag = if item.bytes > 0 { util::bytes(item.bytes as u64) } else { String::new() };
            let e = put_right(b, side.x + 4, side.right() - 2, y, &tag, t.s(t.dim)).saturating_sub(1);
            let name = util::fit_mid(&tr.table, e.saturating_sub(side.x + 4) as usize);
            runs(b, side.x + 2, y, e, &[("▦ ", t.s(t.func)), (&name, t.s(t.text)), ("  ", Style::new()), (&tr.dataset, t.s(t.faint))]);
            app.pointer.hits.push((line, Hit::Used(tr.clone())));
        }
    }
    let x = super::ai_chat::bottom_tabs(b, r, app, "RECENT QUERIES", focused && !on_tables);
    put_right(b, x, r.right() - 2, r.y, "Ctrl+R searches all", t.s(t.faint));
    let usd = app.cfg.usd_per_tib;
    for (n, &i) in recent.iter().enumerate() {
        let y = r.y + 1 + n as u16;
        if y >= r.bottom() {
            break;
        }
        let h = &app.history[i];
        let line = Rect { x: r.x, y, width: r.width, height: 1 };
        if focused && !on_tables && n == row {
            fill(b, line, t.sel);
        }
        put(b, r.x + 2, y, 1, if h.starred { "★" } else { "·" }, t.s(if h.starred { t.warn } else { t.faint }));
        let cost = if h.bytes > 0 { util::usd(util::cost(h.bytes as u64, usd)) } else { String::new() };
        let e = put_right(b, r.x + 4, r.right() - 2, y, &format!("{cost}  {:>8}", util::ago(h.at)), t.s(t.dim));
        let room = e.saturating_sub(r.x + 5);
        let s = util::one_line(crate::sql::skip_comments(&h.sql), room as usize);
        let toks = crate::sql::lex(&s);
        let sx = match &h.name {
            Some(m) => put(b, r.x + 4, y, room / 3, m, t.bold(t.text)) + 2,
            None => r.x + 4,
        };
        sql_line(b, sx, y, e.saturating_sub(sx + 1), &t, &s, &toks, 0, s.len(), 0);
        app.pointer.hits.push((line, Hit::Recent(i)));
    }
}

/// A grid with its heading, optional profile panel and column summary.
pub fn draw(b: &mut Buffer, r: Rect, app: &mut App, name: &str, plain: bool) {
    let t = app.theme;
    let focused = app.focus == Focus::Results && app.overlay.is_none();
    let usd = app.cfg.usd_per_tib;
    let want = app.layout.show_profile;
    let zoomed = app.layout.zoom && app.focus == Focus::Results;
    let x = if plain || app.q().is_none() {
        let x = title(b, r, &t, name, focused);
        if !plain {
            app.pointer.hits.push((Rect { x: r.x, y: r.y, width: x.saturating_sub(r.x), height: 1 }, Hit::PaneHeader(Focus::Results)));
        }
        x
    } else {
        super::ai_chat::bottom_tabs(b, r, app, name, focused)
    };
    let run = app.q().map(|q| (q.took, q.job.as_ref().map(|j| (j.billed, j.cache_hit)), q.children.len(), q.active_child));
    let Some(g) = app.grid() else { return };

    // Heading: breadcrumb and filters on the left, run facts on the right.
    let mut facts = String::new();
    let (loaded, total) = (g.loaded(), g.total.max(g.loaded()));
    let shown = g.top().rows.len() as u64;
    if shown != g.top().frame.len as u64 {
        facts += &format!("{} of ", util::count(shown));
    }
    if g.sheets.len() == 1 && loaded < total {
        facts += &format!("{} loaded of {}", util::count(loaded), util::count(total));
    } else {
        facts += &util::count(g.top().frame.len as u64);
    }
    facts += if g.top().frame.len == 1 { " row" } else { " rows" };
    if g.sheets.len() > 1 && loaded < total {
        facts += &format!(" from the first {} of {}", util::count(loaded), util::count(total));
    } else if let (Some((took, info, children, active_child)), false, false) = (run, plain, g.parent.is_some()) {
        if children > 0 {
            match active_child {
                Some(i) => facts += &format!(" · step {}/{children} (J)", i + 1),
                None => facts += &format!(" · {children} statements (J)"),
            }
        }
        facts += &format!(" · {}", util::duration(took));
        match info {
            Some((_, true)) => facts += " · cached, free",
            Some((n, _)) => facts += &format!(" · {} billed · {}", util::bytes(n as u64), util::usd(util::cost(n as u64, usd))),
            None => {}
        }
    }
    if g.parent.is_some() {
        facts += &format!(" · {}", util::duration(g.took));
        match g.bill {
            Some((_, true)) => facts += " · cached, free",
            Some((n, _)) => facts += &format!(" · {} billed · {}", util::bytes(n as u64), util::usd(util::cost(n as u64, usd))),
            None => {}
        }
    }
    if g.loading {
        facts = format!("{} {facts}", spin());
    }
    if g.truncated {
        facts = format!("top {facts}");
    }
    if let Some(s) = &g.slicing {
        facts = if s.cancel { "Cancelling".into() } else { format!("{} {} over every row {} · Ctrl+X cancels", spin(), s.what, util::duration(s.since.elapsed().as_millis() as i64)) };
    }
    if let Some(a) = &g.counting {
        facts = format!("{} {} · q cancels", spin(), a.what);
    } else if let Some(sql) = g.top().diff.as_ref().map(|d| d.sql) {
        let here = g.top().change_here();
        facts = match here {
            Some((a, b, by)) => {
                let by = if by.is_empty() { by } else { format!(" ({by})") };
                format!("{} → {}{by}", util::one_line(&a, 18), util::one_line(&b, 18))
            }
            // What the comparison cost is worth knowing.
            None if sql => facts,
            None => format!("{} of {} rows", util::count(shown), util::count(g.top().frame.len as u64)),
        };
    }
    let mut path = g.remote.as_ref().map(|r| r.steps.clone()).unwrap_or_default();
    path.extend(g.sheets.iter().skip(1).map(|s| s.title.clone()));
    // The sides say well enough that this is a comparison.
    if g.sheets.len() > 1 && g.top().diff.is_some() {
        path.pop();
    }
    if g.top().chart.is_some() && !g.busy() {
        let n = g.top().frame.len;
        facts = facts.replacen(&format!("{} row", util::count(n as u64)), &format!("{} point", util::count(n as u64)), 1);
    }
    let partial = g.loaded_only && !g.whole() && g.sheets.len() == 1;
    let busy = g.slicing.is_some();
    let s = g.top();
    let partial = partial && (!s.filters.is_empty() || !s.sorts.is_empty());
    // What narrows the rows must stay visible, so the facts give way first:
    // bill, then time, then how much is loaded.
    let crumbs = if path.is_empty() { 0 } else { width(&path.join(" › ")) + 4 };
    let labels = |cap: usize| (0..s.filters.len()).map(|i| format!(" {} × ", s.filter_label(i, cap))).collect::<Vec<_>>();
    let mut sides = s.diff.as_ref().map(|d| sides(&t, d, &s.filters, usd)).unwrap_or_default();
    let sides_w = |v: &[Part]| v.iter().map(|p| width(&p.0) + usize::from(p.3)).sum::<usize>();
    let need = |v: &[String]| crumbs + v.iter().map(|l| width(l) + 1).sum::<usize>() + if partial { 14 } else { 0 };
    let room = (r.right() - 1).saturating_sub(x) as usize;
    let mut names = labels(30);
    // How the comparison was made gives way to what it found.
    while s.diff.is_some() && sides.len() > 2 && need(&names) + sides_w(&sides) + width(&facts) + 2 > room {
        match sides.iter().rposition(|p| p.2.is_none()) {
            Some(i) => _ = sides.remove(i),
            None => break,
        }
    }
    let room = room.saturating_sub(sides_w(&sides));
    if s.diff.is_some() && need(&names) + width(&facts) + 2 > room {
        facts.truncate(facts.find(" (").unwrap_or(facts.len()));
    }
    while !busy && need(&names) + width(&facts) + 2 > room {
        let Some(i) = facts.rfind(" · ") else { break };
        facts.truncate(i);
    }
    for cap in [20, 12] {
        if need(&names) + width(&facts) + 2 > room {
            names = labels(cap);
        }
    }
    if !busy && !s.filters.is_empty() && need(&names) + width(&facts) + 2 > room {
        facts = util::count(shown) + " rows";
    }
    let s_kind = g.top().kind.clone();
    let heat_on = g.top().heatmap;
    let recipe_n = g.top().recipe_steps();
    let is_chart = g.top().chart.is_some();
    let selected_count = g.top().selected.len();
    let mut chips = vec![];
    let mut header_right = r.right() - 1;
    if !plain && !is_chart && r.width >= 56 {
        let zlbl = if zoomed { " ↙ Split z " } else { " ↗ Full z " };
        let zw = width(zlbl) as u16;
        if header_right > x + zw + 8 {
            let zx = header_right - zw;
            let zst = if zoomed { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
            put(b, zx, r.y, zw, zlbl, zst);
            chips.push((Rect { x: zx, y: r.y, width: zw, height: 1 }, Hit::ZoomPane(Focus::Results)));
            header_right = zx.saturating_sub(2);
        }
    }

    // Progressive disclosure: only allocate a 2nd context strip when filters, breadcrumbs,
    // comparison sides, loaded-only warning, row selection, or Actions->SQL recipe are active.
    let has_context_strip = !path.is_empty()
        || !sides.is_empty()
        || !names.is_empty()
        || partial
        || selected_count > 0
        || (s_kind == SheetKind::Data && !is_chart && recipe_n > 0);

    // Trim facts cleanly if narrow so the inline toolbar never collides with row count.
    let want_inline_bar = s_kind == SheetKind::Data && !is_chart && r.width >= 56;
    let min_bar_room = if want_inline_bar { 24usize } else { 0 };
    let hdr_room = header_right.saturating_sub(x) as usize;
    while !busy && min_bar_room + width(&facts) + 2 > hdr_room {
        let Some(i) = facts.rfind(" · ") else { break };
        facts.truncate(i);
    }
    let facts_left = put_right(b, x, header_right, r.y, &facts, t.s(t.dim)).saturating_sub(2);

    // T1 Single Unified Results Header Bar: core 4 actions + `⋯ More m` right inline
    // on `r.y` (reclaiming +1 vertical row of data on every unfiltered query!).
    if want_inline_bar && facts_left > x + 12 {
        let show_keys = r.width >= 104;
        let mut ax = x;
        let sep_col = if t.light { t.faint } else { t.border };
        put(b, ax, r.y, 1, "│", t.s(sep_col).bg(t.panel));
        ax += 2;
        let can_profile = r.width > 70;
        let profile_on = can_profile && want.unwrap_or(false);
        let inline_items: &[(&str, &str, Hit)] = &[
            ("Filter", "f", Hit::PaneKey(Focus::Results, 'f')),
            ("Chart", "t", Hit::Do(crate::app::Action::Chart)),
            ("Heat", "H", Hit::Do(crate::app::Action::ToggleHeatmap)),
            ("Profile", "i", Hit::Do(crate::app::Action::Profile)),
            ("Export", "e", Hit::Do(crate::app::Action::Export)),
        ];
        let more_reserve = if show_keys { 12u16 } else { 9u16 };
        let items_right = facts_left.saturating_sub(more_reserve);
        let mut hidden = 0usize;
        for (label, key, hit) in inline_items {
            if *label == "Profile" && !can_profile {
                continue;
            }
            let is_heat_active = *label == "Heat" && heat_on;
            let is_prof_active = *label == "Profile" && profile_on;
            let show_k = show_keys && !key.is_empty();
            let pw = (width(label) + 2 + if show_k { width(key) + 1 } else { 0 }) as u16;
            if hidden > 0 || ax + pw > items_right {
                hidden += 1;
                continue;
            }
            let (bg, fg, kg) = if is_heat_active {
                (t.raised, t.bold(t.good).bg(t.raised), t.bold(t.good).bg(t.raised))
            } else if is_prof_active {
                (t.raised, t.bold(t.accent2).bg(t.raised), t.bold(t.accent2).bg(t.raised))
            } else {
                (t.panel, t.s(t.dim).bg(t.panel), t.s(t.accent).bg(t.panel))
            };
            let mut px = put(b, ax, r.y, pw, &format!(" {label}"), fg);
            if show_k {
                px = put(b, px, r.y, items_right.saturating_sub(px), &format!(" {key}"), kg);
            }
            put(b, px, r.y, 1, " ", t.s(t.dim).bg(bg));
            chips.push((Rect { x: ax, y: r.y, width: pw, height: 1 }, hit.clone()));
            ax += pw + 1;
        }
        let more_lbl = if hidden > 0 { format!("⋯ +{hidden}") } else { "⋯ More".into() };
        let mpw = (width(&more_lbl) + 2) as u16;
        if ax + mpw <= facts_left {
            let px = put(b, ax, r.y, mpw, &format!(" {more_lbl}"), t.s(if hidden > 0 { t.accent2 } else { t.dim }).bg(t.panel));
            put(b, px, r.y, 1, " ", t.s(t.dim).bg(t.panel));
            chips.push((Rect { x: ax, y: r.y, width: mpw, height: 1 }, Hit::PaneMenu(Focus::Results)));
        }
    }

    let mut body = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };

    // Progressive context strip: appears ONLY when filters, breadcrumbs, comparison sides,
    // loaded-only notice, selection count, or `↳ SQL (N) Q` recipe are active.
    if has_context_strip && body.height >= 2 {
        let cy = body.y;
        let mut cx = r.x + 2;
        let mut cright = r.right().saturating_sub(1);
        if s_kind == SheetKind::Data && !is_chart && recipe_n > 0 {
            let rlbl = format!(" ↳ SQL ({recipe_n}) Q ");
            let rw = width(&rlbl) as u16;
            if cright > cx + rw + 6 {
                let rx = cright - rw;
                put(b, rx, cy, rw, &rlbl, t.bold(t.bg).bg(t.accent2));
                chips.push((Rect { x: rx, y: cy, width: rw, height: 1 }, Hit::Do(crate::app::Action::RecipeSql)));
                cright = rx.saturating_sub(2);
            }
        }
        if !path.is_empty() {
            cx = runs(b, cx, cy, cright, &[("› ", t.s(t.faint)), (&path.join(" › "), t.s(t.accent2)), ("  ", Style::new())]);
        }
        for (l, st, hit, gap) in sides {
            let w = (width(&l) as u16).min(cright.saturating_sub(cx));
            put(b, cx, cy, w, &l, st);
            chips.extend(hit.map(|h| (Rect { x: cx, y: cy, width: w, height: 1 }, h)));
            cx += w + u16::from(gap);
        }
        for (i, l) in names.iter().enumerate() {
            let left = names.len() - i;
            let w = width(l) as u16;
            if cx + w + if left > 1 { 6 } else { 0 } > cright {
                put(b, cx, cy, cright.saturating_sub(cx), &format!(" +{left} ▼ "), t.s(t.bg).bg(t.warn));
                chips.push((Rect { x: cx, y: cy, width: 6.min(cright.saturating_sub(cx)), height: 1 }, Hit::Filters));
                cx += 7;
                break;
            }
            chips.push((Rect { x: cx, y: cy, width: w, height: 1 }, Hit::Filter(i)));
            cx = put(b, cx, cy, w, l, t.s(t.warn).bg(t.raised)) + 1;
        }
        if partial && let Some(l) = [" loaded rows only · R uses all ", " loaded only ", " part "].into_iter().find(|l| cx + width(l) as u16 <= cright) {
            chips.push((Rect { x: cx, y: cy, width: width(l) as u16, height: 1 }, Hit::Press(KeyCode::Char('R'), KeyModifiers::NONE)));
            cx = put(b, cx, cy, cright - cx, l, t.s(t.bg).bg(t.warn)) + 1;
        }
        if selected_count > 0 {
            put(b, cx, cy, cright.saturating_sub(cx), &format!("{} selected", util::count(selected_count as u64)), t.s(t.good));
        }
        body.y += 1;
        body.height = body.height.saturating_sub(1);
    }

    if is_chart {
        app.pointer.hits.extend(chips);
        return super::chart::draw(b, body, app, focused);
    }
    // Fixed 1-row inline cell preview footer on Data grids so navigating onto
    // truncated/JSON cells never bounces the viewport vertically (zero-jitter HUD).
    let mut formula_bar: Option<(String, String, String, bool)> = None;
    let reserve_footer = s_kind == SheetKind::Data && body.height >= 8 && body.width >= 48;
    if reserve_footer {
        let s = g.top();
        if let Some(&row_idx) = s.rows.get(s.row)
            && let Some(src) = s.src()
            && let Some(f) = s.frame.fields.get(src)
        {
            let col_name = s.name(src).to_string();
            let col = &s.frame.cols[src];
            if col.is_null(row_idx as usize) {
                formula_bar = Some((col_name, f.type_label(), "null".into(), false));
            } else {
                let mut raw = String::new();
                col.write(row_idx as usize, &mut raw);
                let col_w = s.visible().get(s.col).map_or(24usize, |&ci| s.cols[ci].width as usize);
                let nested = matches!(f.ty, Ty::Json | Ty::Record) || f.repeated;
                let expanded = nested || raw.contains('\n') || width(&raw) > col_w;
                formula_bar = Some((col_name, f.type_label(), raw, expanded));
            }
        }
        body.height -= 1;
    }
    // Off by default so query and file columns get full width; toggle anytime with `i` or `Profile i`.
    let show_profile = r.width > 70 && want.unwrap_or(false);
    if show_profile && s_kind == SheetKind::Data {
        let w = 38;
        body.width -= w;
        profile(b, Rect { x: body.right(), width: w, ..body }, &t, g, &mut chips);
    }
    let on = show_profile && s_kind == SheetKind::Data;
    app.layout.profiling = on;
    app.pointer.hits.extend(chips);
    table(b, body, app, focused);
    if let Some((col_name, ty_lbl, raw, expanded)) = formula_bar {
        let fy = body.bottom();
        let fr = Rect { x: r.x, y: fy, width: r.width, height: 1 };
        let fbg = if expanded {
            t.raised
        } else if t.blends() {
            fx::mix(t.panel, t.raised, 0.55)
        } else {
            t.raised
        };
        fill(b, fr, fbg);
        let mut fright = fr.right().saturating_sub(2);
        let copy_btn = " y copy ";
        let cw = width(copy_btn) as u16;
        if fright > fr.x + cw + 28 {
            let cx = put_right(b, fr.x + 20, fright, fy, copy_btn, t.s(t.dim).bg(fbg));
            app.pointer.hits.push((Rect { x: cx, y: fy, width: cw, height: 1 }, Hit::CopyText(raw.clone())));
            fright = cx.saturating_sub(1);
        }
        let insp_btn = " Enter inspect ";
        let iw = width(insp_btn) as u16;
        if fright > fr.x + iw + 24 {
            let ix = put_right(b, fr.x + 16, fright, fy, insp_btn, t.s(if expanded { t.accent } else { t.faint }).bg(fbg));
            app.pointer.hits.push((Rect { x: ix, y: fy, width: iw, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            fright = ix.saturating_sub(1);
        }
        put(b, fr.x + 1, fy, 1, "▎", t.s(if expanded { t.accent2 } else { t.border }).bg(fbg));
        let tag = format!(" {} ({}) ", util::fit(&col_name, 16), ty_lbl.to_lowercase());
        let fx = put(b, fr.x + 2, fy, fright.saturating_sub(fr.x + 2), &tag, if expanded { t.bold(t.accent2).bg(fbg) } else { t.s(t.dim).bg(fbg) });
        let preview_w = fright.saturating_sub(fx + 1) as usize;
        if preview_w >= 6 {
            let single = util::one_line(&raw, preview_w);
            put(b, fx + 1, fy, preview_w as u16, &single, t.s(if expanded { t.text } else { t.faint }).bg(fbg));
        }
    }
}

/// A piece of the heading: text, style, what a click does, and a gap after it.
type Part = (String, Style, Option<Hit>, bool);

/// The heading of a comparison: which side is on screen, and what differs.
fn sides(t: &Theme, d: &crate::grid::diff::Diff, filters: &[crate::grid::sheet::Filter], usd: f64) -> Vec<Part> {
    use crate::grid::{diff::By, sheet::Op};
    let flip = || Some(Hit::Do(crate::app::Action::Compare));
    let tab = |on: bool, c| if on { t.bold(t.bg).bg(c) } else { t.s(t.dim).bg(t.raised) };
    let mut v = vec![
        (format!(" {} ", util::fit(&d.names[0], 14)), tab(d.old, t.bad), flip(), false),
        (format!(" {} ", util::fit(&d.names[1], 14)), tab(!d.old, t.good), flip(), true),
    ];
    for (n, sign, word, c) in [(d.added, "+", "added", t.good), (d.removed, "−", "removed", t.bad), (d.changed, "~", "changed", t.warn)] {
        let on = filters.iter().any(|f| f.col == 0 && f.op == Op::Eq && f.val == word);
        let st = if n == 0 { t.s(t.faint) } else { t.bold(c) };
        v.push((format!("{sign}{}", util::count(n as u64)), if on { st.add_modifier(Modifier::UNDERLINED) } else { st }, Some(Hit::Changes(word)), true));
    }
    if let Some(rd) = &d.refactor {
        let col = if d.added == 0 && d.removed == 0 && d.changed == 0 && rd.improved() { t.good } else if rd.improved() { t.accent2 } else { t.warn };
        v.push((format!(" {} ", rd.summary(usd)), t.bold(col).bg(t.raised), None, true));
    }
    if d.part.iter().any(|p| p.is_some()) {
        v.push((" part ".into(), t.s(t.bg).bg(t.warn), (!d.sql).then_some(Hit::Do(crate::app::Action::LoadAll)), true));
    }
    v.push((
        match &d.by {
            By::Columns(c) => format!("by {}", util::fit(&c.join(", "), 24)),
            // With one row on each side there is nothing to match.
            By::Position if d.same + d.changed == 1 => String::new(),
            By::Position => "by row number".into(),
            By::Whole => "whole rows".into(),
        },
        t.s(t.dim),
        None,
        true,
    ));
    v.retain(|p| !p.0.is_empty());
    for (n, sign) in [(d.gained, "+"), (d.lost, "−")] {
        if n > 0 {
            v.push((format!("{sign}{n} column{}", if n == 1 { "" } else { "s" }), t.s(t.dim), None, true));
        }
    }
    v
}

fn table(b: &mut Buffer, r: Rect, app: &mut App, focused: bool) {
    let t = app.theme;
    if r.height < 2 {
        return;
    }
    let mut hits = vec![];
    let tab = app.tabs[app.active].id;
    let arriving = app.fx.left(|w| *w == What::Rows(tab));
    let [flipped, copied, copied_rows] = [What::Changes, What::Cell, What::CopiedRows].map(|k| app.fx.left(|w| *w == k));
    let Some(g) = app.grid() else { return };
    let reading = g.reading();
    let s = g.top();
    let show_spark = s.heatmap && r.height >= 4;
    let header_h: u16 = 1 + u16::from(show_spark);
    // Reserve 1 col for focus rail, digits.max(2) cols for row numbers, 1 col gutter gap, 1 col cell pad.
    let gutter = (s.rows.len().max(1).to_string().len() as u16).max(2) + 3;
    let h = r.height.saturating_sub(header_h) as usize;
    let body_w = r.width.saturating_sub(gutter + 1);
    s.scroll(h, body_w as usize);
    let vis = s.visible();
    let pinned = vis.iter().filter(|&&i| s.cols[i].pinned).count();
    fill(b, Rect { height: 1, ..r }, t.raised);
    let spark_bg = if t.blends() { fx::mix(t.panel, t.raised, 0.55) } else { t.raised };
    if show_spark {
        fill(b, Rect { y: r.y + 1, height: 1, ..r }, spark_bg);
    }
    let search = s.search.to_lowercase();
    let mut x = r.x + gutter;
    let right = r.right() - 1;
    let mut buf = String::new();
    let zebra = if t.blends() { super::fx::mix(t.panel, t.raised, 0.22) } else { t.panel };
    let hidden_left = s.left.saturating_sub(pinned);
    if hidden_left > 0 && gutter >= 4 {
        let lbl = format!("‹{hidden_left}");
        put(b, r.x + 1, r.y, gutter - 1, &lbl, t.bold(t.accent2).bg(t.raised));
    }
    let mut drawn_scroll = 0usize;
    let scroll_total = vis.len().saturating_sub(s.left.max(pinned));
    for ci in (0..pinned).chain(s.left.max(pinned)..vis.len()) {
        if x >= right {
            break;
        }
        if ci >= pinned {
            drawn_scroll += 1;
        }
        let col_heat = if s.heatmap { s.heat(s.cols[vis[ci]].src) } else { None };
        let cv = &s.cols[vis[ci]];
        let f = &s.frame.fields[cv.src];
        let col = &s.frame.cols[cv.src];
        let numeric = f.ty.numeric() && !f.repeated;
        let w = cv.width.min(right - x);
        let on_col = ci == s.col;
        // Header
        let icon = match f.ty {
            _ if f.repeated => "[]",
            Ty::Record => "{}",
            Ty::Json => "{}",
            Ty::Bool => "◐",
            _ if f.ty.temporal() => "◷",
            _ if numeric => "#",
            _ => "",
        };
        let twin = s.diff.as_ref().and_then(|d| d.twin(cv.src));
        let sort = s.sorts.iter().position(|k| k.0 == cv.src || Some(k.0) == twin).map(|i| {
            let a = if s.sorts[i].1 { "▼" } else { "▲" };
            if s.sorts.len() > 1 { format!("{a}{}", i + 1) } else { a.to_string() }
        });
        // In a comparison the heading tells which columns are worth a look.
        let head = match &s.diff {
            Some(d) if d.hot(cv.src) => t.warn,
            Some(d) => d.alone(cv.src).map_or(t.text, |old| if old { t.bad } else { t.good }),
            None => t.text,
        };
        let hst = if on_col && focused { t.bold(t.accent) } else { t.bold(head) }.bg(t.raised);
        let tail = sort.clone().unwrap_or_else(|| icon.into());
        // The space before the mark goes first when a name would not fit.
        let gap = usize::from(!tail.is_empty() && width(s.name(cv.src)) + width(&tail) != w as usize);
        let nw = (w as usize).saturating_sub(width(&tail) + gap);
        // A short name matters more than the rank of its sort key.
        let short = nw < width(s.name(cv.src)).min(6);
        let tail = if short && sort.is_some() { tail.chars().take(1).collect() } else { tail };
        let (nw, gap) = if short { ((w as usize).saturating_sub(width(&tail) + 1), 1) } else { (nw, gap) };
        let nm = util::fit(s.name(cv.src), nw.max(1));
        let tst = if sort.is_some() { t.s(t.accent2) } else { t.s(t.faint) }.bg(t.raised);
        if numeric {
            let nx = put_right(b, x, x + w, r.y, &nm, hst);
            if nx >= x + (gap + width(&tail)) as u16 {
                put(b, nx - (gap + width(&tail)) as u16, r.y, 3, &tail, tst);
            }
        } else {
            let e = put(b, x, r.y, w, &nm, hst);
            let e = e + gap as u16;
            put(b, e, r.y, (x + w).saturating_sub(e), &tail, tst);
        }
        let head_r = Rect { x, y: r.y, width: w + 1, height: 1 }.intersection(b.area);
        if !head_r.is_empty() {
            hits.push((head_r, Hit::GridHead(ci)));
        }
        let edge_r = Rect { x: x + w, y: r.y, width: 2, height: 1 }.intersection(b.area);
        if !edge_r.is_empty() {
            hits.push((edge_r, Hit::HeadEdge(ci)));
        }
        // Optional 1-row inline numeric distribution sparkline right under column headers!
        if show_spark
            && let Some(ch) = &col_heat
            && w >= 3
        {
            const SPARK: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
            let n_bins = (w as usize).min(8);
            let mut merged = [0u32; 8];
            for (bi, &cnt) in ch.bins.iter().enumerate() {
                let dst = (bi * n_bins) / 8;
                merged[dst] += cnt;
            }
            let max_bin = merged[..n_bins].iter().copied().max().unwrap_or(1).max(1);
            let mut sp = String::with_capacity(n_bins * 3);
            for &cnt in &merged[..n_bins] {
                if cnt == 0 {
                    sp.push('·');
                } else {
                    let idx = ((cnt as f64 / max_bin as f64) * 7.0).round() as usize;
                    sp.push_str(SPARK[idx.min(7)]);
                }
            }
            let sw = width(&sp) as u16;
            if sw <= w {
                let sx = x + w - sw;
                put(b, sx, r.y + 1, sw, &sp, t.s(t.accent2).bg(spark_bg));
            }
        }
        // Cells
        for row in 0..h.min(s.rows.len().saturating_sub(s.top)) {
            let i = s.top + row;
            let src = s.rows[i] as usize;
            let y = r.y + header_h + row as u16;
            let on_row = i == s.row;
            let mut bg = if on_row && on_col && focused {
                t.accent
            } else if s.selected.contains(&s.rows[i]) {
                t.sel
            } else if on_row || (on_col && focused) {
                t.line
            } else if i % 2 == 1 {
                zebra
            } else {
                t.panel
            };
            // Subtle 24-bit numeric heatmap tinting (never overrides active cursor cell).
            if !(on_row && on_col && focused)
                && t.blends()
                && let Some(ch) = &col_heat
                && let Some(v) = col.num(src)
                && v.is_finite()
                && (ch.max - ch.min).abs() > 0.0
            {
                let norm = ((v - ch.min) / (ch.max - ch.min)).clamp(0.0, 1.0) as f32;
                let heat_col = if norm < 0.5 {
                    fx::mix(t.accent, t.good, norm * 2.0)
                } else {
                    fx::mix(t.good, t.warn, (norm - 0.5) * 2.0)
                };
                bg = fx::mix(bg, heat_col, 0.08 + norm * 0.24);
            }
            let cell = Rect { x: x.saturating_sub(1), y, width: (w + 2).min(right + 1 - x), height: 1 };
            if bg != t.panel {
                tint(b, cell, bg);
            }
            hits.push((cell, Hit::GridCell(i, ci)));
            let hot = on_row && on_col && focused;
            let absent = s.diff.as_ref().is_some_and(|d| d.absent(&s.frame, cv.src, src));
            // A key stays readable where its row is missing; the rest is blank.
            if absent && (col.is_null(src) || s.diff.as_ref().is_some_and(|d| d.blank(cv.src))) {
                let st = t.s(if hot { t.pill_fg } else { t.faint });
                if numeric { put_right(b, x, x + w, y, "·", st) } else { put(b, x, y, w, "·", st) };
                continue;
            }
            // Old values in red, new ones in green, so that a switch is seen.
            let mark = s.diff.as_ref().and_then(|d| {
                let word = s.frame.cols[0].str(src);
                let new = !absent && cv.src > 0 && matches!(word, Some("added" | "removed"));
                (new || d.changed(&s.frame, cv.src, src)).then_some(if d.old { t.bad } else { t.good })
            });
            if let Some(c) = mark.filter(|_| flipped > 0.0 && !hot) {
                fx::glow(b, cell, c, flipped * 0.5);
            }
            if copied > 0.0 && hot || copied_rows > 0.0 && (s.selected.is_empty() || s.selected.contains(&s.rows[i])) {
                fx::glow(b, cell, t.accent2, if hot && copied > 0.0 { copied } else { copied_rows * 0.4 });
            }
            if col.is_null(src) {
                let st = t.s(if hot { t.pill_fg } else { mark.unwrap_or(t.faint) }).add_modifier(Modifier::ITALIC);
                // In the table sheet a missing size has not arrived yet.
                let word = if f.unit == crate::bq::types::Unit::Plain { "null" } else { "…" };
                if numeric { put_right(b, x, x + w, y, word, st) } else { put(b, x, y, w, word, st) };
                continue;
            }
            buf.clear();
            match s.frame.with_unit(cv.src, src) {
                Some(t) => buf += &t,
                None => col.write(src, &mut buf),
            }
            if let Some(n) = buf.find('\n') {
                buf.truncate(n);
                buf.push('⏎');
            }
            let fg = if hot {
                t.pill_fg
            } else if f.unit == crate::bq::types::Unit::Change {
                match buf.as_str() {
                    "added" => t.good,
                    "removed" => t.bad,
                    "changed" => t.warn,
                    _ => t.faint,
                }
            } else if absent {
                t.faint
            } else if let Some(c) = mark {
                c
            } else if s.diff.is_some() {
                // Type colours would drown the changes.
                if cv.pinned { t.text } else { t.dim }
            } else if matches!(s.kind, SheetKind::Freq(_)) && f.name == "share" {
                t.accent
            } else {
                match f.ty {
                    _ if f.repeated => t.dim,
                    Ty::Record | Ty::Json => t.dim,
                    Ty::Bool => if buf == "true" { t.good } else { t.bad },
                    _ if f.ty.temporal() => t.ty,
                    _ if numeric => t.num,
                    _ => t.text,
                }
            };
            let mut st = t.s(fg);
            if absent {
                st = st.add_modifier(Modifier::CROSSED_OUT);
            } else if mark.is_some() {
                st = st.add_modifier(Modifier::BOLD);
            }
            if hot {
                st = st.add_modifier(Modifier::BOLD);
            } else if !search.is_empty() && util::contains_ci(&buf, &search) {
                st = st.fg(t.warn).add_modifier(Modifier::UNDERLINED);
            }
            util::fit_in_place(&mut buf, w as usize);
            if numeric { put_right(b, x, x + w, y, &buf, st) } else { put(b, x, y, w, &buf, st) };
        }
        x += w + 2;
        if ci + 1 == pinned && x < right {
            put(b, x - 1, r.y, 1, "│", t.s(t.accent).bg(t.raised));
            for yy in (r.y + 1)..r.bottom() {
                put(b, x - 1, yy, 1, "│", t.s(t.border));
            }
            x += 1;
        }
    }
    let hidden_right = scroll_total.saturating_sub(drawn_scroll);
    if hidden_right > 0 && right > r.x + gutter + 6 {
        let lbl = format!(" +{hidden_right} ›");
        put_right(b, r.x + gutter, right + 1, r.y, &lbl, t.bold(t.accent2).bg(t.raised));
    }
    // Row numbers (reuse scratch buffer so zero per-row String allocations occur)
    for row in 0..h.min(s.rows.len().saturating_sub(s.top)) {
        let i = s.top + row;
        let y = r.y + header_h + row as u16;
        let row_bg = if i == s.row { t.line } else if i % 2 == 1 { zebra } else { t.panel };
        if row_bg != t.panel {
            tint(b, Rect { x: r.x, y, width: gutter.saturating_sub(1), height: 1 }, row_bg);
        }
        let st = if i == s.row {
            t.bold(if focused { t.accent } else { t.text }).bg(row_bg)
        } else {
            t.s(t.faint).bg(row_bg)
        };
        buf.clear();
        let _ = std::fmt::Write::write_fmt(&mut buf, format_args!("{}", i + 1));
        put_right(b, r.x + 1, r.x + gutter - 2, y, &buf, st);
        if s.selected.contains(&s.rows[i]) {
            put(b, r.x, y, 1, "▌", t.s(t.good).bg(row_bg));
        } else if i == s.row {
            put(b, r.x, y, 1, "▎", t.s(if focused { t.accent } else { t.border }).bg(row_bg));
        }
    }
    if s.rows.is_empty() && !reading {
        let m = if s.diff.is_some() && s.filters.is_empty() { "No differences" } else if s.filters.is_empty() { "No rows" } else { "No rows match. Press u to remove the last filter" };
        put(b, r.x + gutter, r.y + header_h + 1, r.width.saturating_sub(gutter), m, t.s(t.dim));
    }
    if arriving > 0.0 {
        fx::arrive(b, Rect { y: r.y + header_h, height: h as u16, ..r }, arriving);
    }
    scrollbar(b, Rect { y: r.y + header_h, height: h as u16, ..r }, &t, s.top, s.rows.len());
    if s.rows.len() > h {
        hits.push((Rect { x: r.right() - 1, y: r.y + header_h, width: 1, height: h as u16 }, Hit::Bar(Pane::Grid)));
    }
    app.pointer.hits.extend(hits);
}

/// Live interactive profile of the current column: compact stats + p50/p95,
/// inline numeric box-plot (`min ├────┼──◆────┤ max`), eighth-block histogram
/// with peak highlight, and 1-click bin filtering.
fn profile(b: &mut Buffer, r: Rect, t: &Theme, g: &mut Grid, hits: &mut Vec<(Rect, Hit)>) {
    fill(b, r, t.panel);
    for y in r.y..r.bottom() {
        put(b, r.x, y, 1, "│", t.s(t.border));
    }
    let Some(key) = g.profile_key() else { return };
    let c = key.2;
    let s = g.top();
    let (name, ty) = (s.frame.fields[c].name.clone(), s.frame.fields[c].type_label());
    let n = s.rows.len();
    // Many rows are profiled on another thread, see `App::profile_aside`.
    if g.profile.as_ref().is_none_or(|p| p.0 != key) && n < crate::grid::BIG {
        let s = g.top();
        let rows = s.target_rows();
        let p = ops::profile(&s.frame, c, &rows);
        g.profile = Some((key, p));
    }
    let (x, w) = (r.x + 2, r.width.saturating_sub(3));
    let mut y = r.y;
    let e = put(b, x, y, w, &util::fit(&name, w as usize - 10), t.bold(t.accent));
    put(b, e + 1, y, (r.right() - 1).saturating_sub(e + 1), &ty.to_lowercase(), t.s(t.ty));
    y += 1;
    let Some((_, p)) = g.profile.as_ref().filter(|p| p.0 == key) else {
        put(b, x, y, w, &format!("counting {} rows", util::count(n as u64)), t.s(t.dim));
        return;
    };
    let nulls = if p.rows == 0 { 0.0 } else { p.nulls as f64 / p.rows as f64 * 100.0 };
    let fmt_stat = |v: f64| format!("{}", (v * 1000.0).round() / 1000.0);
    let has_boxplot = matches!((p.min_num, p.max_num), (Some(lo), Some(hi)) if hi > lo);
    let mut rows: Vec<(&str, String)> = vec![
        ("distinct", util::count(p.distinct as u64)),
        ("nulls", format!("{} ({nulls:.1}%)", util::count(p.nulls as u64))),
    ];
    if !g.whole() {
        rows.insert(0, ("covers", format!("{} loaded rows", util::count(p.rows as u64))));
    }
    if !has_boxplot {
        rows.push(("min", p.min.clone()));
        rows.push(("max", p.max.clone()));
    }
    if let Some(v) = p.sum {
        rows.push(("sum", fmt_stat(v)));
    }
    if let Some(v) = p.mean {
        rows.push(("mean", fmt_stat(v)));
    }
    match (p.median, p.p95) {
        (Some(p50), Some(p95)) => rows.push(("p50 / p95", format!("{} / {}", compact(p50), compact(p95)))),
        (Some(p50), None) => rows.push(("median", fmt_stat(p50))),
        _ => {}
    }
    if !has_boxplot && let Some(v) = p.stddev {
        rows.push(("stddev", fmt_stat(v)));
    }
    for (k, v) in rows {
        if y >= r.bottom() {
            return;
        }
        put(b, x, y, 10, k, t.s(t.dim));
        put_right(b, x + 10, r.right() - 1, y, &util::fit(&util::one_line(&v, 80), w as usize - 11), t.s(t.text));
        y += 1;
    }

    // 1-row inline numeric box-plot: `24.1k ├────┼──◆────┤ 128.5k` (p50 = ┼, mean = ◆).
    if let (Some(lo), Some(hi)) = (p.min_num, p.max_num)
        && hi > lo
        && y + 2 < r.bottom()
    {
        y += 1;
        let lo_s = compact(lo);
        let hi_s = compact(hi);
        let right = r.right() - 1;
        let hi_x = put_right(b, x + 10, right, y, &hi_s, t.s(t.dim));
        let lo_end = put(b, x, y, hi_x.saturating_sub(x), &lo_s, t.s(t.dim));
        let track_x = lo_end + 1;
        let track_end = hi_x.saturating_sub(1);
        if track_end > track_x + 3 {
            let tw = (track_end - track_x) as usize;
            put(b, track_x, y, 1, "├", t.s(t.border));
            for cx in (track_x + 1)..(track_end - 1) {
                put(b, cx, y, 1, "─", t.s(t.border));
            }
            put(b, track_end - 1, y, 1, "┤", t.s(t.border));
            let pos = |v: f64| -> u16 {
                let frac = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
                let inner = tw.saturating_sub(2).max(1);
                track_x + 1 + (frac * (inner - 1) as f64).round() as u16
            };
            if let Some(m) = p.median {
                put(b, pos(m), y, 1, "●", t.bold(t.accent2));
            }
            if let Some(mn) = p.mean {
                put(b, pos(mn), y, 1, "◆", t.bold(t.warn));
            }
        }
        y += 1;
        if y + 2 < r.bottom() {
            let leg = "● p50  ◆ mean";
            put_right(b, x, right, y, leg, t.s(t.faint));
            y += 1;
        }
    }

    if p.bins.is_empty() || y + 1 >= r.bottom() {
        return;
    }
    y += 1;
    let right = r.right() - 1;
    let hdr = if p.histogram { "DISTRIBUTION" } else { "TOP VALUES" };
    put(b, x, y, w, hdr, t.s(t.faint));
    let any_clickable = p.bin_filters.iter().any(Option::is_some);
    if any_clickable {
        put_right(b, x + 13, right, y, "click to filter", t.s(t.faint));
    }
    y += 1;

    let top_n = p.bins.iter().map(|x| x.1).max().unwrap_or(1).max(1);
    let top_f = top_n as f64;
    let lw = if p.histogram { p.bins.iter().map(|x| width(&x.0)).max().unwrap_or(4).min(15) } else { 13 } as u16;
    for (idx, (l, n)) in p.bins.iter().enumerate() {
        if y >= r.bottom() {
            return;
        }
        let nx = put_right(b, x, right, y, &compact(*n as f64), t.s(t.dim));
        let is_peak = *n == top_n && *n > 0;
        if p.histogram {
            put_right(b, x, x + lw, y, &util::fit(l, lw as usize), t.s(if is_peak { t.text } else { t.dim }));
        } else {
            put(b, x, y, lw, &util::fit(&util::one_line(l, 60), lw as usize), t.s(t.text));
        }
        let bw = nx.saturating_sub(x + lw + 2) as usize;
        let bar_s = ops::bar(*n as f64 / top_f, bw);
        let bar_col = if is_peak { t.accent2 } else { t.accent };
        put(b, x + lw + 1, y, bw as u16, &bar_s, t.s(bar_col));
        if p.bin_filters.get(idx).is_some_and(Option::is_some) {
            hits.push((Rect { x: r.x + 1, y, width: r.width.saturating_sub(2), height: 1 }, Hit::ProfileBin(c, idx)));
        }
        y += 1;
    }
}

/// Job facts and a stage timeline. Returns the number of lines.
pub fn plan(b: &mut Buffer, r: Rect, t: &Theme, j: &Job, usd: f64, top: usize) -> usize {
    let mut n = 0usize;
    let mut line = |b: &mut Buffer, parts: &[(&str, Style)]| {
        if n >= top && n - top < r.height as usize {
            runs(b, r.x, r.y + (n - top) as u16, r.right(), parts);
        }
        n += 1;
    };
    let (d, x) = (t.s(t.dim), t.s(t.text));
    let cost = if j.cache_hit { "cached, free".to_string() } else { format!("{} billed, {}", util::bytes(j.billed as u64), util::usd(util::cost(j.billed as u64, usd))) };
    let el = j.elapsed().max(0);
    let slots = if el > 0 { format!("{:.1}", j.slot_ms as f64 / el as f64) } else { "0".into() };
    line(b, &[("duration  ", d), (&util::duration(el), t.bold(t.text)), ("   slot time  ", d), (&util::duration(j.slot_ms), x), ("   average slots  ", d), (&slots, x), ("   ", d), (&cost, x)]);
    line(b, &[("started   ", d), (&util::local_time(j.created), x), ("   queued  ", d), (&util::duration((j.started - j.created).max(0)), x), ("   job  ", d), (&j.id.id, t.s(t.faint))]);
    if !j.tables.is_empty() {
        let v: Vec<_> = j.tables.iter().take(6).map(|t| format!("{}.{}", t.dataset, t.table)).collect();
        line(b, &[("tables    ", d), (&v.join("  "), t.s(t.accent2))]);
    }
    let issues = j.diagnose();
    if !issues.is_empty() {
        line(b, &[]);
        for iss in issues.iter().take(4) {
            let col = if iss.severity == "spill" || iss.severity == "explosion" { t.bad } else { t.warn };
            let tag = format!("! {}  ", iss.severity.to_uppercase());
            line(b, &[(&tag, t.bold(col)), (&util::fit(&iss.summary, r.width.saturating_sub(14) as usize), t.s(t.text))]);
        }
    }
    line(b, &[]);
    let (lo, hi) = (j.stages.iter().map(|s| s.start).filter(|s| *s > 0).min().unwrap_or(0), j.stages.iter().map(|s| s.end).max().unwrap_or(0));
    let span = (hi - lo).max(1) as f64;
    let bw = (r.width as usize / 3).clamp(10, 40);
    let most = j.stages.iter().map(|s| s.slot_ms).max().unwrap_or(0);
    for s in &j.stages {
        let a = ((s.start - lo).max(0) as f64 / span * bw as f64) as usize;
        let len = (((s.end - s.start).max(0) as f64 / span * bw as f64).ceil() as usize).clamp(1, bw - a.min(bw - 1));
        let a = a.min(bw - 1);
        let bar = "━".repeat(len);
        // Flagged bottlenecks show in red; highest slot-time stage shows in warn.
        let c = if s.has_issue() { t.bad } else if s.slot_ms == most && most > 0 { t.warn } else { t.accent };
        let spill = if s.spilled > 0 { format!("  spilled {}", util::bytes(s.spilled as u64)) } else { String::new() };
        let skew = if s.compute_ms_max >= 1_000 && s.compute_ms_avg > 0 && s.compute_ms_max >= s.compute_ms_avg * 5 {
            format!("  skew {:.1}x", s.compute_ms_max as f64 / s.compute_ms_avg as f64)
        } else {
            String::new()
        };
        let pad = " ".repeat(a);
        let rest = " ".repeat(bw - (a + len).min(bw));
        line(b, &[
            (&util::pad(&s.name, 18), x), (&pad, x), (&bar, t.s(c)), (&rest, x),
            (&format!(" {:>8}", util::duration(s.slot_ms)), x),
            (&format!("  {} → {} rows", util::short_count(s.read as u64), util::short_count(s.written as u64)), d), (&spill, t.s(t.bad)), (&skew, t.s(t.warn)),
        ]);
        for st in &s.steps {
            line(b, &[("    ", d), (&util::one_line(st, r.width as usize), t.s(t.faint))]);
        }
    }
    if j.stages.is_empty() {
        line(b, &[(if j.cache_hit { "Served from cache, so there is no plan" } else { "No plan for this job" }, d)]);
    }
    n
}
