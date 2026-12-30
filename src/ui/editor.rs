use super::*;
use crate::app::Action;
use crate::app::overlay::{Overlay, PromptKind};
use crate::sql::complete::{ItemKind, signature_at};

/// Returns true for local authentication or transport errors that AI SQL fixing
/// cannot resolve (e.g. missing `gcloud auth` credentials or offline DNS errors).
fn is_auth_or_net_error(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    low.contains("no google credentials")
        || low.contains("application-default login")
        || low.contains("gcloud auth")
        || low.contains("failed to refresh")
        || low.contains("oauth")
        || low.contains("connection refused")
        || low.contains("dns error")
        || low.contains("failed to lookup address")
        || low.contains("timed out")
}

/// Finds the `(line_idx, byte_offset)` where `WITH <name> AS (` or `, <name> AS (`
/// is defined in `sql`, for rendering a sticky CTE context header when scrolled deep.
fn cte_def_location(sql: &str, name: &str) -> Option<(usize, usize)> {
    let toks = crate::sql::lex(sql);
    let code: Vec<_> = toks.into_iter().filter(|t| t.kind != Kind::Comment).collect();
    for (i, tok) in code.iter().enumerate() {
        if tok.text(sql).eq_ignore_ascii_case(name)
            && code.get(i + 1).is_some_and(|n| n.text(sql).eq_ignore_ascii_case("as"))
            && code.get(i + 2).is_some_and(|n| n.text(sql) == "(")
        {
            let line = sql[..tok.start].bytes().filter(|&b| b == b'\n').count();
            return Some((line, tok.start));
        }
    }
    None
}

pub fn draw(b: &mut Buffer, r: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme;
    let focused = app.focus == Focus::Editor;
    fill(b, r, t.panel);
    let foot = Rect { y: r.bottom() - 1, height: 1, ..r };
    footer(b, foot, app, &t);
    let title_s = app.tab().title.to_uppercase();
    let ed_active = focused && app.overlay.is_none();
    let mode_color = app.q().filter(|q| q.ed.vim.on && ed_active).map_or(t.accent, |q| t.vim_mode(q.ed.vim.mode));
    let x = title_colored(b, r, &t, &title_s, ed_active, mode_color);
    let zoomed = app.layout.zoom && app.focus == Focus::Editor;
    let ln = app.q().map_or(0, |q| q.ed.line_count());
    let gw = ln.to_string().len().max(2) as u16 + 3;
    let detected_params = app.q().map_or_else(Vec::new, |q| q.detected_params());
    let show_param_bar = !detected_params.is_empty() && r.height >= 6;
    let sticky_cte: Option<(String, usize, usize)> = app.q().and_then(|q| {
        if q.ed.top == 0 || r.height < 8 {
            return None;
        }
        let name = q.ed.cached_cte_name()?;
        let (def_line, def_off) = cte_def_location(q.ed.text(), &name)?;
        (def_line < q.ed.top).then_some((name, def_line, def_off))
    });
    let extra_top = u16::from(show_param_bar) + u16::from(sticky_cte.is_some());
    let body_top = r.y + 1 + extra_top;
    let body = Rect { x: r.x + gw, y: body_top, width: r.width.saturating_sub(gw + 1), height: r.height.saturating_sub(2 + extra_top) };
    app.pointer.hits.push((body, Hit::EditorPane));
    let hint = "Type SQL, paste a query, or press Ctrl+R to search your past queries";
    let finding = matches!(app.overlay, Some(Overlay::Prompt { kind: PromptKind::Find, .. }));
    let mut header_hits = vec![(Rect { x: r.x, y: r.y, width: x.saturating_sub(r.x), height: 1 }, Hit::PaneHeader(Focus::Editor))];
    if show_param_bar {
        let py = r.y + 1;
        let mut px = put(b, r.x + 2, py, r.width.saturating_sub(4), "Params:", t.s(t.dim)) + 1;
        for p in &detected_params {
            let val = if p.value.is_empty() {
                app.store.get(&format!("param/{}", p.name)).unwrap_or_default()
            } else {
                p.value.clone()
            };
            let shown = if val.is_empty() { "unset".into() } else { util::fit(&val, 14) };
            let pill = format!(" @{}: {shown} ▾ ", p.name);
            let pw = width(&pill) as u16;
            if px + pw >= r.right() - 1 {
                break;
            }
            let st = if val.is_empty() { t.s(t.warn).bg(t.raised) } else { t.s(t.text).bg(t.raised) };
            put(b, px, py, pw, &pill, st);
            header_hits.push((Rect { x: px, y: py, width: pw, height: 1 }, Hit::QueryParam(p.name.clone())));
            px += pw + 1;
        }
    }
    if let Some((cte_name, def_line, def_off)) = &sticky_cte {
        let sy = r.y + 1 + u16::from(show_param_bar);
        let sr = Rect { x: r.x, y: sy, width: r.width, height: 1 };
        fill(b, sr, t.raised);
        let meta = format!("line {} · click to jump", def_line + 1);
        let rx = put_right(b, r.x + 20, r.right().saturating_sub(2), sy, &meta, t.s(t.faint).bg(t.raised)).saturating_sub(2);
        runs(
            b,
            r.x + 2,
            sy,
            rx,
            &[
                ("↳ ", t.s(t.accent2).bg(t.raised)),
                ("WITH ", t.s(t.kw).bg(t.raised)),
                (cte_name.as_str(), t.bold(t.text).bg(t.raised)),
                (" AS (", t.s(t.dim).bg(t.raised)),
            ],
        );
        header_hits.push((sr, Hit::JumpToOffset(*def_off)));
    }
    let (copied, flash) = app.q().map(|q| q.ed.version).map_or((vec![], 0.0), |v| app.fx.copied(v));
    // Inline SQL "Cost X-Ray" ($0 cached table sizes + partition-filter awareness per line).
    let xray: std::collections::HashMap<usize, (String, u8)> = {
        let mut map = std::collections::HashMap::new();
        let tables = app.scope_tables();
        if !tables.is_empty() && body.width >= 54 {
            let full_lower = app.q().map(|q| q.ed.text().to_ascii_lowercase()).unwrap_or_default();
            let q_lines: Vec<String> = app
                .q()
                .map(|q| {
                    let start = q.ed.top;
                    let end = (start + body.height as usize + 2).min(q.ed.line_count());
                    (start..end).map(|i| q.ed.text()[q.ed.line(i)].to_ascii_lowercase()).collect()
                })
                .unwrap_or_default();
            let base_line = app.q().map_or(0, |q| q.ed.top);
            for tr in &tables {
                let Some(info) = app.cat.infos.get(&app.cat.concrete(tr)) else { continue };
                if info.bytes == 0 && info.partition.is_none() {
                    continue;
                }
                let needle = tr.table.to_ascii_lowercase();
                if needle.is_empty() {
                    continue;
                }
                if let Some((off, _)) = q_lines.iter().enumerate().find(|(_, l)| l.contains(&needle) && (l.contains("from") || l.contains("join") || l.contains('`') || l.contains('.'))) {
                    let line_no = base_line + off;
                    if map.contains_key(&line_no) {
                        continue;
                    }
                    let sz = if info.bytes > 0 { util::bytes(info.bytes) } else { "view".into() };
                    let (tag, tone) = match &info.partition {
                        Some((col, _)) => {
                            let col_l = col.to_ascii_lowercase();
                            let has_where = full_lower.contains("where") || full_lower.contains(" on ");
                            let filtered = has_where && full_lower.contains(&col_l);
                            if filtered {
                                (format!("  {sz} · ✓ {col}"), 1u8)
                            } else {
                                (format!("  {sz} · ! unpartitioned ({col})"), 2u8)
                            }
                        }
                        None if !info.clustering.is_empty() => (format!("  {sz} · clustered"), 0u8),
                        None => (format!("  {sz}"), 0u8),
                    };
                    map.insert(line_no, (tag, tone));
                }
            }
        }
        map
    };
    let scope_n = app.scope_tables().len();
    let schema_on = app.layout.show_columns;
    let ai_enabled_sel = app.cfg.ai.enabled;
    let no_overlay = app.overlay.is_none();
    let q = app.q()?;
    {
        let running = matches!(q.state, RunState::Running { .. });
        let (l, c, a) = if running { (" ■ Stop ", t.bad, Action::Cancel) } else { (" ▶ Run ", t.accent, Action::Run) };
        let bx = put_right(b, x, r.right() - 1, r.y, l, t.bold(t.bg).bg(c));
        header_hits.push((Rect { x: bx, y: r.y, width: width(l) as u16, height: 1 }, Hit::Do(a)));
        let mut rx = bx.saturating_sub(1);
        if !running
            && let Some(cte_name) = q.ed.cached_cte_name()
        {
            let clbl = format!(" ↳ CTE: {} ", util::fit(&cte_name, 14));
            let cw = width(&clbl) as u16;
            if rx >= x + cw + 6 {
                let cx = put_right(b, x, rx, r.y, &clbl, t.bold(t.bg).bg(t.good));
                header_hits.push((Rect { x: cx, y: r.y, width: cw, height: 1 }, Hit::Do(Action::RunCte)));
                rx = cx.saturating_sub(1);
            }
        }
        if r.width >= 60 {
            let zlbl = if zoomed { " ↙ Split " } else { " ↗ Full " };
            let zw = width(zlbl) as u16;
            if rx >= x + zw + 6 {
                let zst = if zoomed { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
                let zx = put_right(b, x, rx, r.y, zlbl, zst);
                header_hits.push((Rect { x: zx, y: r.y, width: zw, height: 1 }, Hit::ZoomPane(Focus::Editor)));
                rx = zx.saturating_sub(1);
            }
        }
        if r.width >= 60 {
            let schema_lbl = if scope_n > 0 { format!(" Schema ({scope_n}) ") } else { " Schema ".into() };
            let pills: &[(&str, Hit, bool)] = if r.width >= 94 {
                &[
                    (" ⋯ ", Hit::PaneMenu(Focus::Editor), false),
                    (" ⊞ Pin ", Hit::Do(Action::PinToDashboard), false),
                    (&schema_lbl, Hit::Do(Action::Columns), schema_on),
                    (" Save ", Hit::Do(Action::Save), false),
                    (" Format ", Hit::Do(Action::Format), false),
                ]
            } else {
                &[(" ⋯ ", Hit::PaneMenu(Focus::Editor), false)]
            };
            for (lbl, hit, active) in pills {
                let pw = width(lbl) as u16;
                if rx < x + pw + 10 {
                    break;
                }
                let pst = if *active { t.bold(t.accent2).bg(t.raised) } else { t.s(t.dim).bg(t.raised) };
                let px = put_right(b, x, rx, r.y, lbl, pst);
                header_hits.push((Rect { x: px, y: r.y, width: pw, height: 1 }, hit.clone()));
                rx = px.saturating_sub(1);
            }
        }
    }
    q.ed.scroll(body.height as usize, body.width as usize);
    let stmt = q.ed.cached_statement();
    let multi = q.ed.semicolons() > 1 || stmt.1 + 1 < q.ed.text().trim_end().len();
    let ed = &q.ed;
    let block = ed.block();
    let sel = ed.selection().filter(|_| block.is_none());
    let cur_line = ed.line_of(ed.cur);
    let err = match &q.dry {
        Dry::Err(m, at) => Some((m.as_str(), *at)),
        _ => None,
    };
    let pair = ed.matching(ed.cur);
    let ghost: Vec<&str> = q.ghost.as_ref().map(|g| g.0.split('\n').collect()).unwrap_or_default();
    let mut below: Vec<&str> = vec![];
    let search = (!ed.search.is_empty() && finding).then(|| ed.search.to_ascii_lowercase());
    let mut y = body.y;
    let mut caret = None;
    let mut n = ed.top;
    let mut rows: Vec<std::ops::Range<usize>> = vec![];
    let mut sel_bounds: Option<(u16, u16)> = None;
    while y < body.bottom() && n < ed.line_count() {
        let line = ed.line(n);
        let segs = ed.segments(n);
        let first = if n == ed.top { ed.skip } else { 0 };
        for (i, l) in segs.iter().enumerate().skip(first) {
        if y >= body.bottom() {
            break;
        }
        let last = i + 1 == segs.len();
        // The caret's own row, and all rows of its line.
        let on = n == cur_line && l.start <= ed.cur && (ed.cur < l.end || last);
        let lit = n == cur_line;
        rows.push(l.clone());
        if lit && focused {
            tint(b, Rect { x: r.x, y, width: r.width, height: 1 }, t.line);
            if ed.vim.on && ed_active {
                put(b, r.x, y, 1, "▎", t.s(mode_color).bg(t.line));
            }
        }
        if i == 0 {
            let num_st = if lit && ed_active && ed.vim.on {
                t.bold(mode_color)
            } else if lit {
                t.s(t.text)
            } else {
                t.s(t.faint)
            };
            put_right(b, r.x + 1, r.x + gw - 2, y, &(n + 1).to_string(), num_st);
        }
        // Marks the statement that would run.
        if multi && l.end > stmt.0 && l.start < stmt.1 {
            put(b, r.x + gw - 2, y, 1, "▎", t.s(t.accent));
        }
        sql_line(b, body.x, y, body.width, &t, ed.text(), ed.toks(), l.start, l.end, 0);
        let xs = |p: usize| (body.x as usize + width(&ed.text()[l.start..p.max(l.start)])).min(body.right() as usize) as u16;
        let mark = |b: &mut Buffer, a: usize, z: usize, st: Style| {
            let (x0, x1) = (xs(a.max(l.start)), xs(z.min(l.end)));
            let seg = Rect { x: x0, y, width: x1.saturating_sub(x0), height: 1 }.intersection(b.area);
            b.set_style(seg, st);
        };
        if let Some(s) = &search {
            let low = ed.text()[l.clone()].to_ascii_lowercase();
            for (i, _) in low.match_indices(s.as_str()) {
                mark(b, l.start + i, l.start + i + s.len(), Style::new().bg(t.warn).fg(t.bg));
            }
        }
        if let Some(s) = &sel
            && s.start <= l.end
            && s.end >= l.start
        {
            mark(b, s.start, s.end, Style::new().bg(t.sel));
            if s.end > l.end && line.is_empty() {
                tint(b, Rect { x: body.x, y, width: 1, height: 1 }, t.sel);
            }
            sel_bounds = Some(match sel_bounds {
                Some((top_y, bot_y)) => (top_y.min(y), bot_y.max(y)),
                None => (y, y),
            });
        }
        if let Some((_, s)) = block.iter().flatten().find(|x| x.0 == n) {
            mark(b, s.start, s.end, Style::new().bg(t.sel));
        }
        for c in copied.iter().filter(|c| c.start <= l.end && c.end >= l.start) {
            let (x0, x1) = (xs(c.start.max(l.start)), xs(c.end.min(l.end)));
            fx::glow(b, Rect { x: x0, y, width: x1.saturating_sub(x0), height: 1 }, t.accent2, flash * 0.6);
        }
        if let Some((p, m)) = pair.filter(|_| focused) {
            for i in [p, m] {
                if l.contains(&i) {
                    mark(b, i, i + 1, Style::new().fg(t.accent2).add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
                }
            }
        }
        let mut end_x = xs(l.end);
        if on && !ghost.is_empty() && focused {
            // Drawn at the cursor; closers such as `)` slide to its right.
            let w = body.width as usize;
            let mut parts = wrap(ghost[0], body.right().saturating_sub(xs(ed.cur)) as usize, w);
            let x = put(b, xs(ed.cur), y, body.right().saturating_sub(xs(ed.cur)), parts.remove(0), t.s(t.faint).add_modifier(Modifier::ITALIC));
            end_x = put(b, x, y, body.right().saturating_sub(x), if parts.is_empty() { &ed.text()[ed.cur..l.end] } else { "" }, t.s(t.dim));
            below = parts;
            below.extend(ghost[1..].iter().flat_map(|g| wrap(g, w, w)));
        }
        let mut drew_err = false;
        if let Some((m, Some(at))) = err
            && l.start <= at
            && (at < l.end || last && at <= l.end)
        {
            let w = ed.toks().iter().find(|k| k.start <= at && at < k.end).map_or(at + 1, |k| k.end);
            mark(b, at, w.min(l.end), Style::new().fg(t.bad).add_modifier(Modifier::UNDERLINED));
            let short = m.rsplit_once(" at [").map_or(m, |x| x.0);
            let room = body.right().saturating_sub(end_x + 3);
            if room > 12 && !(on && focused) {
                put(b, end_x + 2, y, room, &util::fit(&format!("● {}", util::one_line(short, 200)), room as usize), t.s(t.bad));
                drew_err = true;
            }
        }
        // Inline SQL "Cost X-Ray" whisper tag when spare columns exist on a FROM/JOIN line.
        if !drew_err && i == 0 && last && !(on && !ghost.is_empty() && focused)
            && let Some((tag, tone)) = xray.get(&n)
        {
            let tw = width(tag) as u16;
            if end_x + tw + 3 <= body.right() {
                let st = match tone {
                    2 => t.s(t.warn),
                    1 => t.s(t.good),
                    _ => t.s(t.faint),
                };
                put(b, end_x + 1, y, tw, tag, st);
            }
        }
        if on {
            caret = Some((xs(ed.cur).min(body.right() - 1), y));
        }
        y += 1;
        if on && focused {
            for g in std::mem::take(&mut below) {
                if y >= body.bottom() {
                    // Tab would insert more than fits here.
                    put(b, body.right() - 1, y - 1, 1, "…", t.s(t.warn));
                    break;
                }
                rows.push(l.clone());
                put(b, body.x, y, body.width, g, t.s(t.faint).add_modifier(Modifier::ITALIC));
                y += 1;
            }
        }
        }
        n += 1;
    }
    if ed.text().is_empty() {
        put(b, body.x + 2, body.y, body.width.saturating_sub(2), hint, t.s(t.faint));
    }
    scrollbar(b, Rect { y: body.y, height: body.height, ..r }, &t, ed.top, ed.line_count());
    let long = ed.line_count() > body.height as usize;
    // Selection-First Floating Action Pill (Helix/Zed-inspired): appears calmly below
    // or above an active SQL selection when no completion popup is covering it.
    let mut sel_hits = vec![];
    if focused
        && no_overlay
        && q.popup.is_none()
        && let Some((sel_top, sel_bot)) = sel_bounds
        && body.width >= 40
        && body.height >= 4
    {
        let py = if sel_bot + 1 < body.bottom() {
            Some(sel_bot + 1)
        } else if sel_top > body.y {
            Some(sel_top - 1)
        } else {
            None
        };
        if let Some(py) = py {
            let mut items: Vec<(&str, Style, Hit)> = vec![
                (" ▶ Run ", t.bold(t.bg).bg(t.accent), Hit::Do(Action::Run)),
            ];
            if ai_enabled_sel {
                items.push((" ✦ Ask AI ", t.bold(t.accent2).bg(t.raised), Hit::AskSelection));
            }
            items.push((" = Format ", t.s(t.text).bg(t.raised), Hit::Do(Action::Format)));
            items.push((" y Copy ", t.s(t.dim).bg(t.raised), Hit::Press(ratatui::crossterm::event::KeyCode::Char('y'), ratatui::crossterm::event::KeyModifiers::NONE)));
            let total_w: u16 = items.iter().map(|(l, _, _)| width(l) as u16).sum::<u16>() + items.len().saturating_sub(1) as u16;
            if total_w + 2 <= body.width {
                let mut px = body.x + 1;
                let pill_bg = Rect { x: px, y: py, width: total_w, height: 1 };
                fill(b, pill_bg, t.raised);
                for (idx, (lbl, st, hit)) in items.into_iter().enumerate() {
                    if idx > 0 {
                        put(b, px, py, 1, "·", t.s(t.faint).bg(t.raised));
                        px += 1;
                    }
                    let lw = width(lbl) as u16;
                    put(b, px, py, lw, lbl, st);
                    sel_hits.push((Rect { x: px, y: py, width: lw, height: 1 }, hit));
                    px += lw;
                }
            }
        }
    }
    if let Some(q) = app.q() {
        q.ed.rows = rows;
    }
    app.pointer.hits.extend(header_hits);
    app.pointer.hits.extend(sel_hits);
    if long {
        app.pointer.hits.push((Rect { x: r.right() - 1, width: 1, ..body }, Hit::Bar(Pane::Editor)));
    }
    caret.filter(|_| focused)
}

/// The dry-run line: always says what the next run would cost.
fn footer(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme) {
    let usd = app.cfg.usd_per_tib;
    let lint = app.lint();
    let part_target = app.lint_target();
    let tab = app.tabs[app.active].id;
    let prov = app.ai.client.provider();
    let effort = app.ai.client.effort();
    let ask_model = app.cfg.ai.ask_model.clone();
    let ai_pane_visible = app.q().is_some_and(|q| q.bottom == super::BottomView::Ai)
        && !(app.layout.zoom && app.focus == Focus::Editor);
    let work = (!ai_pane_visible)
        .then(|| {
            app.ai.work.as_ref().filter(|w| w.tab == tab && w.sql).map(|w| {
                let thinking_now = !w.thinking.is_empty() && w.thought_ms.is_none() && w.chars == 0;
                let has_thought = !w.thinking.trim().is_empty() || w.thought_ms.is_some();
                (w.step.clone(), w.since.elapsed().as_secs_f64(), w.chars, thinking_now, has_thought, w.show_thinking)
            })
        })
        .flatten();
    let ai_busy = work.is_some();
    let mut right = r.right() - 1;
    let mut lint = lint;
    let last_thought_ms = (!ai_busy && !ai_pane_visible).then(|| app.q().and_then(|q| q.last_thought.as_ref().map(|t| t.0))).flatten();
    if let Some(ms) = last_thought_ms {
        let lbl = format!(" ▸ ◈ Thought {:.1}s ", ms as f64 / 1000.0);
        let lw = width(&lbl) as u16;
        if right > r.x + lw + 36 {
            let tx = right - lw;
            put(b, tx, r.y, lw, &lbl, t.s(t.accent2).bg(t.raised));
            app.pointer.hits.push((Rect { x: tx, y: r.y, width: lw, height: 1 }, Hit::Do(Action::ShowThought)));
            right = tx.saturating_sub(1);
        }
    }
    let scanned = match app.q().map(|q| q.dry.clone()) {
        Some(Dry::Ok(d)) => Some(d.bytes),
        _ => None,
    };
    if let Some(n) = app.next.as_ref().filter(|n| n.ready && !ai_busy) {
        // The saving is the argument, so it is part of the suggestion.
        let save = match (scanned, n.bytes) {
            (Some(_), Some(0)) if matches!(n.what, crate::app::next::Do::Save(_)) => String::new(),
            (Some(a), Some(z)) if z < a => {
                let (from, to) = (util::usd(util::cost(a, usd)), util::usd(util::cost(z, usd)));
                let money = if from == to || r.width < 150 { String::new() } else { format!(" · {from} → {to}") };
                format!("  {} → {}{money}", util::bytes(a), util::bytes(z))
            }
            _ => String::new(),
        };
        let room = (r.width as usize * 6 / 10).saturating_sub(width(&save) + 9);
        let l = util::fit(&n.label, room);
        let w = (width(&l) + width(&save) + 9) as u16;
        let x = right.saturating_sub(w);
        runs(b, x, r.y, right, &[(" Ctrl+N ", t.bold(t.accent2).bg(t.raised)), (&l, t.s(t.text).bg(t.raised)), (&save, t.bold(t.good).bg(t.raised)), (" ", t.s(t.dim).bg(t.raised))]);
        app.pointer.hits.push((Rect { x, y: r.y, width: w, height: 1 }, Hit::Do(Action::Next)));
        right = x.saturating_sub(1);
        lint = None;
    }
    let on = app.cfg.animations && t.blends();
    let shimmer = app.fx.left(|w| *w == crate::ui::fx::What::Shimmer(tab));
    let chip = scanned.map(|n| {
        let target = t.cost(util::cost(n, usd));
        app.fx.chip(tab, target, on, target == t.good || shimmer > 0.0)
    });
    let Some(q) = app.q() else { return };
    let x = r.x + 2;
    if let Some((step, secs, chars, thinking_now, has_thought, show_thinking)) = work {
        let cancel_lbl = " Esc Cancel ";
        let cw = width(cancel_lbl) as u16;
        let cancel_x = right.saturating_sub(cw);
        if cancel_x > x + 16 {
            put(b, cancel_x, r.y, cw, cancel_lbl, t.s(t.text).bg(t.raised));
            app.pointer.hits.push((Rect { x: cancel_x, y: r.y, width: cw, height: 1 }, Hit::Do(Action::Cancel)));
            right = cancel_x.saturating_sub(1);
        }
        if has_thought {
            let th_lbl = if show_thinking { " ▾ Thinking " } else { " ▸ Thinking " };
            let tw = width(th_lbl) as u16;
            if right > x + tw + 24 {
                let tx = right - tw;
                put(b, tx, r.y, tw, th_lbl, t.s(t.accent2).bg(t.raised));
                app.pointer.hits.push((Rect { x: tx, y: r.y, width: tw, height: 1 }, Hit::ToggleThinking));
                right = tx.saturating_sub(1);
            }
        }
        let brand = super::logos::brand_color(Some(prov), t);
        let model_tag = if ask_model.is_empty() || ask_model == "default" {
            effort.id().to_string()
        } else {
            format!("{} · {}", util::fit(&ask_model, 18), effort.id())
        };
        let label = format!(" {} {} ({model_tag}): ", prov.icon(), prov.badge());
        let activity = if thinking_now { "thinking…" } else { step.as_str() };
        let stats = if chars > 0 {
            format!(" · {secs:.1}s · {} chars", util::count(chars as u64))
        } else {
            format!(" · {secs:.1}s")
        };
        runs(
            b,
            x,
            r.y,
            right,
            &[
                (spin(), t.bold(brand)),
                (&label, t.bold(brand)),
                (activity, t.s(t.text)),
                (&stats, t.s(t.dim)),
            ],
        );
        return;
    }
    let sig = signature_at(q.ed.text(), q.ed.toks(), q.ed.cur);
    match &q.dry {
        Dry::Idle => {
            let s = "Dry run cost appears here as you type";
            if x + width(s) as u16 <= right {
                put(b, x, r.y, right - x, s, t.s(t.faint));
            }
        }
        Dry::Pending => _ = runs(b, x, r.y, right, &[(spin(), t.s(t.accent)), (" checking cost", t.s(t.dim))]),
        Dry::Err(m, at) => {
            let full_err = m.clone();
            let err_at = *at;
            let ai_on = app.cfg.ai.enabled;
            let mut eright = right;
            let mut err_hits = vec![];
            let copy_lbl = " y Copy ";
            let cw = width(copy_lbl) as u16;
            if eright > x + cw + 18 {
                let cx = put_right(b, x + 16, eright, r.y, copy_lbl, t.s(t.dim).bg(t.raised));
                err_hits.push((Rect { x: cx, y: r.y, width: cw, height: 1 }, Hit::CopyText(full_err.clone())));
                eright = cx.saturating_sub(1);
            }
            if ai_on && !is_auth_or_net_error(&full_err) {
                let fix_lbl = " F Fix ";
                let fw = width(fix_lbl) as u16;
                if eright > x + fw + 18 {
                    let fx = put_right(b, x + 16, eright, r.y, fix_lbl, t.bold(t.pill_fg).bg(t.accent));
                    err_hits.push((Rect { x: fx, y: r.y, width: fw, height: 1 }, Hit::Do(Action::Fix)));
                    eright = fx.saturating_sub(1);
                }
            }
            let one = util::one_line(&full_err, 400);
            let shown = if err_at.is_some() { one } else { one.rsplit_once(" at [").map_or(one.clone(), |p| p.0.into()) };
            let end = runs(b, x, r.y, eright, &[("✗ ", t.s(t.bad)), (&util::fit(&shown, eright.saturating_sub(x + 2) as usize), t.s(t.bad))]);
            let click_hit = match err_at {
                Some(off) => Hit::JumpToOffset(off),
                None => Hit::CopyText(full_err),
            };
            app.pointer.hits.push((Rect { x, y: r.y, width: end.saturating_sub(x), height: 1 }, click_hit));
            app.pointer.hits.extend(err_hits);
            return;
        }
        Dry::Ok(d) => {
            let c = util::cost(d.bytes, usd);
            let col = chip.unwrap_or(t.cost(c));
            // Without values BigQuery reports zero bytes, which is not a cost.
            if !d.params.is_empty() {
                let v: Vec<_> = d.params.iter().map(|p| format!("@{} {}", p.0, p.1.sql().to_lowercase())).collect();
                runs(b, x, r.y, right, &[(" $ ? ", t.bold(t.bg).bg(t.warn)), (" cost is known once you set ", t.s(t.dim)), (&v.join(", "), t.s(t.warn))]);
                return;
            }
            if d.unknown {
                let least = if d.bytes > 0 { format!("at least {}, ", util::bytes(d.bytes)) } else { String::new() };
                runs(b, x, r.y, right, &[(" $ ? ", t.bold(t.bg).bg(t.warn)), (" ", Style::new()), (&least, t.s(t.text)), ("BigQuery cannot price this ahead · asks before it runs", t.s(t.dim))]);
                return;
            }
            let approx = if d.precise { "" } else { "~" };
            let cost = format!(" {approx}{} ", util::usd(c));
            let size = format!(" {approx}{}", util::bytes(d.bytes));
            let from = x;
            let mut x = runs(b, x, r.y, right, &[(&cost, t.bold(t.bg).bg(col)), (&size, t.s(t.text))]);
            let chip = Rect { x: from, y: r.y, width: x - from, height: 1 };
            if shimmer > 0.0 && on {
                crate::ui::fx::emerald_shimmer(b, chip, t.good, shimmer);
            }
            let st = d.statement.to_lowercase().replace('_', " ");
            if d.statement != "SELECT" && !st.is_empty() {
                x = runs(b, x, r.y, right, &[("  ", Style::new()), (&st, t.bold(t.warn))]);
            }
            if !d.fields.is_empty() {
                x = runs(b, x, r.y, right, &[(&format!("  {} column{}", d.fields.len(), if d.fields.len() == 1 { "" } else { "s" }), t.s(t.dim))]);
            }
            let mut part_hit = None;
            if let Some((_, col, _)) = &part_target {
                let btn = format!(" + Filter {col} ");
                let bw = width(&btn) as u16;
                if right > x + bw + 12 {
                    let px = put_right(b, x + 2, right, r.y, &btn, t.bold(t.bg).bg(t.warn));
                    part_hit = Some(Rect { x: px, y: r.y, width: right.saturating_sub(px), height: 1 });
                    right = px.saturating_sub(1);
                }
            }
            if let Some(l) = lint {
                let avail = right.saturating_sub(x + 4) as usize;
                if avail > 6 {
                    x = runs(b, x, r.y, right, &[("  ▲ ", t.s(t.warn)), (&util::fit(&l, avail), t.s(t.warn))]);
                }
            }
            let ps = q.param_list();
            if !ps.is_empty() {
                let v: Vec<_> = ps.iter().map(|p| if p.value.is_empty() { format!("@{}", p.name) } else { format!("@{}={}", p.name, util::fit(&p.value, 14)) }).collect();
                x = runs(b, x, r.y, right, &[("  ", Style::new()), (&v.join(" "), t.s(t.warn))]);
            }
            if let Some((n, a, d)) = sig {
                let s = format!("{n}({a})  {d}");
                let w = width(&s) as u16;
                if x + w + 3 < right {
                    put_right(b, x + 2, right, r.y, &s, t.s(t.dim));
                }
            }
            app.pointer.hits.push((chip, Hit::Do(Action::Cheaper)));
            if let Some(ph) = part_hit {
                app.pointer.hits.push((ph, Hit::Do(Action::AddPartitionFilter)));
            }
            return;
        }
    }
    if let (Some((n, a, d)), false) = (sig, matches!(q.dry, Dry::Err(_, Some(_)) if r.width < 100)) {
        let s = format!("  {n}({a})  {d} ");
        if width(&s) + 30 < r.width as usize {
            put_right(b, r.x, right, r.y, &s, t.s(t.dim));
        }
    }
}

pub fn popup(b: &mut Buffer, area: Rect, app: &mut App) {
    let t = app.theme;
    if app.focus != Focus::Editor || app.overlay.is_some() {
        return;
    }
    let Some((body, _)) = app.pointer.hits.iter().find(|h| h.1 == Hit::EditorPane).cloned() else { return };
    let Some(q) = app.q() else { return };
    let ed = &q.ed;
    let Some(p) = &mut q.popup else { return };
    let start = p.c.range.0.min(ed.cur);
    let row = ed.rows.iter().position(|r| r.start <= ed.cur && (ed.cur < r.end || ed.cur == r.end && r.end == ed.line(ed.line_of(ed.cur)).end)).unwrap_or(0);
    let from = ed.rows.get(row).map_or(0, |r| r.start);
    let x = body.x + width(&ed.text()[from.min(start)..start]) as u16;
    let y = body.y + row as u16;
    let n = p.c.items.len().min(9);
    let lw = p.c.items.iter().take(60).map(|i| width(&i.label)).max().unwrap_or(0).min(56);
    let dw = p.c.items.iter().take(60).map(|i| width(&i.detail)).max().unwrap_or(0).min(40);
    let w = ((lw + dw + 7) as u16).clamp(20, area.width.saturating_sub(2));
    let below = area.bottom().saturating_sub(y + 1) >= n as u16;
    let r = Rect {
        x: x.saturating_sub(3).min(area.right().saturating_sub(w)).max(area.x),
        y: if below { y + 1 } else { y.saturating_sub(n as u16) },
        width: w,
        height: n as u16,
    };
    p.top = p.top.clamp((p.sel + 1).saturating_sub(n), p.sel);
    fill(b, r, t.raised);
    for (row, i) in (p.top..(p.top + n).min(p.c.items.len())).enumerate() {
        let it = &p.c.items[i];
        let yy = r.y + row as u16;
        if i == p.sel {
            fill(b, Rect { y: yy, height: 1, ..r }, t.sel);
        }
        let (icon, c) = match it.kind {
            ItemKind::Column => ("│", t.accent2),
            ItemKind::Table => ("▦", t.func),
            ItemKind::View => ("◫", t.ty),
            ItemKind::Dataset => ("▸", t.warn),
            ItemKind::Cte => ("◇", t.kw),
            ItemKind::Function => ("ƒ", t.func),
            ItemKind::Keyword => ("·", t.kw),
            ItemKind::Join => ("↔", t.good),
        };
        put(b, r.x + 1, yy, 1, icon, t.s(c));
        let st = if i == p.sel { t.bold(t.text) } else { t.s(t.text) };
        let room = r.width.saturating_sub(4);
        let end = put(b, r.x + 3, yy, room, &util::fit(&it.label, room as usize), st);
        let left = (r.right() - 1).saturating_sub(end + 2);
        if left > 3 {
            put_right(b, end + 2, r.right() - 1, yy, &util::fit(&it.detail, left as usize), t.s(t.dim));
        }
    }
    scrollbar(b, r, &t, p.top, p.c.items.len());
}

/// Splits text into screen rows, after a space where that is possible.
fn wrap(s: &str, first: usize, rest: usize) -> Vec<&str> {
    let (mut out, mut a, mut used, mut space, mut room) = (vec![], 0, 0, None, first);
    for (i, c) in s.char_indices() {
        let w = width(&s[i..i + c.len_utf8()]);
        if used + w > room {
            // The first row may be too narrow for even one word.
            let cut = space.unwrap_or(if out.is_empty() && room < rest { a } else { i });
            out.push(&s[a..cut]);
            (a, used, space, room) = (cut, width(&s[cut..i]), None, rest.max(1));
        }
        used += w;
        if c == ' ' {
            space = Some(i + 1);
        }
    }
    out.push(&s[a..]);
    out
}

#[cfg(test)]
#[test]
fn ghost_text_wraps() {
    assert_eq!(wrap("where a > 1 order by 2", 8, 10), ["where a ", "> 1 order ", "by 2"]);
    assert_eq!(wrap("where a", 3, 10), ["", "where a"]);
    assert_eq!(wrap("abcdef", 3, 3), ["abc", "def"]);
}
