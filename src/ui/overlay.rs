use super::*;
use crate::app::action::{EXTRA_KEYS, SPECS};
use crate::app::overlay::*;

/// Dims what is behind a dialog so the eye lands on it.
pub fn shade(b: &mut Buffer, t: &Theme) {
    for c in &mut b.content {
        // The pane seam is drawn with its foreground; leave it invisible.
        if c.symbol() != "▀" {
            c.set_fg(t.faint);
        }
        if c.bg != t.bg {
            c.set_bg(t.panel);
        }
        c.modifier = Modifier::empty();
    }
}

fn card(b: &mut Buffer, area: Rect, t: &Theme, w: u16, h: u16) -> Rect {
    card_at(b, area, t, w, h, None)
}

fn card_at(b: &mut Buffer, area: Rect, t: &Theme, w: u16, h: u16, y: Option<u16>) -> Rect {
    let (w, h) = (w.min(area.width.saturating_sub(4)), h.min(area.height.saturating_sub(2)));
    let y = y.unwrap_or_else(|| area.y + (area.height - h) / 4 + 1).min(area.bottom().saturating_sub(h));
    let r = Rect { x: area.x + (area.width - w) / 2, y, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.raised));
    }
    r
}

fn field(b: &mut Buffer, r: Rect, t: &Theme, i: &Input, on: bool, hits: &mut Vec<(Rect, Hit)>) -> (u16, u16) {
    single_field(b, r, t, i, on, hits)
}

/// The ideas that lower the cost, with what each of them would scan.
fn cheaper(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, sel: &mut usize) {
    let usd = app.cfg.usd_per_tib;
    let was = app.q().and_then(|q| if let crate::app::state::Dry::Ok(d) = &q.dry { Some(d.bytes) } else { None }).unwrap_or(0);
    let Some(f) = app.found() else { return };
    let w = 92.min(area.width.saturating_sub(4));
    let inner = w.saturating_sub(4);
    let list = f.list.as_deref();
    let notes: Vec<String> = f.notes.iter().flat_map(|n| wrap(n, inner as usize)).collect();
    let n = list.map_or(1, |l| l.len().max(1)) as u16;
    let r = card(b, area, t, w, 6 + n + if notes.is_empty() { 0 } else { notes.len() as u16 + 1 });
    let (x, right) = (r.x + 2, r.right() - 2);
    let mut hits = vec![(r, Hit::Card)];
    let e = put(b, x, r.y + 1, inner, "Make this query cheaper", t.bold(t.text));
    put_right(b, e, right, r.y + 1, &format!("now {} · {}", util::bytes(was), util::usd(util::cost(was, usd))), t.s(t.warn));
    let y = r.y + 3;
    match list {
        None => _ = runs(b, x, y, right, &[(spin(), t.s(t.accent)), (" trying ideas with free dry runs", t.s(t.dim))]),
        Some([]) => _ = put(b, x, y, inner, "Nothing found that scans less", t.s(t.dim)),
        Some(l) => {
            *sel = (*sel).min(l.len() - 1);
            for (i, s) in l.iter().enumerate() {
                let line = Rect { x: r.x + 1, y: y + i as u16, width: r.width - 2, height: 1 };
                if i == *sel {
                    fill(b, line, t.sel);
                }
                let less = if was > 0 { 100.0 - s.bytes as f64 / was as f64 * 100.0 } else { 0.0 };
                let size = if s.bytes == 0 { "free".to_string() } else { format!("{} · {}", util::bytes(s.bytes), util::usd(util::cost(s.bytes, usd))) };
                // Never "100%" while something is still read.
                let gain = format!("−{:.0}%", less.floor());
                let from = right.saturating_sub(width(&gain) as u16);
                put(b, from, line.y, right - from, &gain, t.bold(t.good));
                let end = right.saturating_sub(6);
                let at = end.saturating_sub(width(&size) as u16);
                put(b, at, line.y, end - at, &size, t.s(t.text));
                let room = at.saturating_sub(x + 2);
                put(b, x, line.y, room, &util::fit(&s.label, room as usize), t.s(t.text));
                hits.push((line, Hit::PickItem(i)));
            }
        }
    }
    for (i, l) in notes.iter().enumerate() {
        put(b, x, y + n + 1 + i as u16, inner, l, t.s(t.dim));
    }
    let some = list.is_some_and(|l| !l.is_empty());
    let foot = r.bottom() - 2;
    let mut cx = x;
    if some {
        hits.push((Rect { x, y: foot, width: 9, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
        cx = runs(b, x, foot, right, &[("Enter", t.s(t.accent)), (" use it   ", t.s(t.dim))]);
    }
    cx = runs(b, cx, foot, right, &[("Esc", t.s(t.accent)), (" close", t.s(t.dim))]);
    if some && inner > 70 {
        put_right(b, cx + 2, right, foot, "each confirmed by a free dry run", t.s(t.faint));
    }
    app.pointer.hits.extend(hits);
}

/// Every setting grouped by section, with its value and what the chosen one does.
fn settings(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, d: &mut crate::app::settings::Dialog) -> Option<(u16, u16)> {
    use crate::config::{Kind, SETTINGS};
    enum Row {
        Gap,
        Head(&'static str),
        Item(usize),
    }
    let vis = d.visible_indices();
    if !vis.is_empty() && !vis.contains(&d.sel) {
        d.sel = vis[0];
    }
    let mut rows = Vec::with_capacity(vis.len() + 10);
    let mut last_sec = "";
    let mut sel_row = 0usize;
    for &i in &vis {
        let s = &SETTINGS[i];
        if s.section != last_sec {
            if !rows.is_empty() {
                rows.push(Row::Gap);
            }
            rows.push(Row::Head(s.section));
            last_sec = s.section;
        }
        if i == d.sel {
            sel_row = rows.len();
        }
        rows.push(Row::Item(i));
    }

    let r = card(b, area, t, 94, (rows.len() as u16 + 10).min(area.height.saturating_sub(2)));
    let (x, right) = (r.x + 2, r.right() - 2);
    let mut hits = vec![(r, Hit::Card)];
    let e = put(b, x, r.y + 1, r.width - 4, "Settings", t.bold(t.text));
    let path = crate::config::config_path();
    let path = path.strip_prefix(dirs::home_dir().unwrap_or_default()).map_or_else(|_| path.display().to_string(), |p| format!("~/{}", p.display()));
    let path_left = e + 4;
    if right > path_left + 12 {
        put_right(b, path_left, right, r.y + 1, &util::fit_mid(&path, right.saturating_sub(path_left) as usize), t.s(t.faint));
    }
    // Live `/` filter bar right under the header (matching `F1` Help & JSON Inspector).
    let sr = Rect { x, y: r.y + 2, width: right.saturating_sub(x), height: 1 };
    let mut caret = if d.filtering || !d.filter.text.is_empty() {
        put(b, sr.x, sr.y, 1, "/", t.bold(t.accent));
        let frect = Rect { x: sr.x + 2, width: sr.width.saturating_sub(2), ..sr };
        let c = field(b, frect, t, &d.filter, d.filtering, &mut hits);
        d.filtering.then_some(c)
    } else {
        put(b, sr.x, sr.y, sr.width, "Press / to filter settings (e.g. theme, cost, ai, vim)…", t.s(t.faint));
        hits.push((sr, Hit::Press(KeyCode::Char('/'), KeyModifiers::NONE)));
        None
    };

    let list_y = r.y + 4;
    let page = (r.height.saturating_sub(9) as usize).max(1);
    // Keep the selected row (and its section heading if directly above) in view.
    let anchor = if sel_row > 0 && matches!(rows.get(sel_row - 1), Some(Row::Head(_))) { sel_row - 1 } else { sel_row };
    let max_top = rows.len().saturating_sub(page);
    d.top = d.top.max((sel_row + 1).saturating_sub(page)).min(anchor).min(max_top);
    let defaults = crate::config::Config::default();
    if rows.is_empty() {
        put(b, x + 1, list_y, right.saturating_sub(x + 1), "No matching settings — press Esc to clear filter", t.s(t.dim));
    }
    for (row_off, row) in rows.iter().skip(d.top).take(page).enumerate() {
        let y = list_y + row_off as u16;
        match *row {
            Row::Gap => {}
            Row::Head(sec) => {
                let end = put(b, x, y, right.saturating_sub(x), sec, t.bold(t.accent2));
                if end + 2 < right {
                    let rule_w = right.saturating_sub(end + 2) as usize;
                    put(b, end + 2, y, rule_w as u16, &"─".repeat(rule_w), t.s(t.border));
                }
            }
            Row::Item(n) => {
                let s = &SETTINGS[n];
                let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                let on = n == d.sel && !d.filtering;
                if on {
                    fill(b, line, t.sel);
                    put(b, line.x, y, 1, "▌", t.s(t.accent));
                }
                hits.push((line, Hit::PickItem(n)));
                put(b, x + 1, y, 25, s.name, t.s(t.text));
                let vx = x + 27;
                let room = right.saturating_sub(vx);
                if let Some(i) = d.edit.as_ref().filter(|_| on) {
                    caret = Some(field(b, Rect { x: vx, y, width: room, height: 1 }, t, i, true, &mut hits));
                    continue;
                }
                let v = app.cfg.get(s.key);
                let own = v != defaults.get(s.key);
                if matches!(s.kind, Kind::Bool) {
                    let is_on = v == "true";
                    let pill = if is_on { " ● on " } else { " ○ off " };
                    let pst = if is_on { t.bold(t.good).bg(if on { t.sel } else { t.panel }) } else { t.s(t.faint).bg(if on { t.sel } else { t.panel }) };
                    put(b, vx, y, room, pill, pst);
                    continue;
                }
                let (text, note) = match s.kind {
                    Kind::Number(..) if s.key == "max_gb_billed" && v == "0" => ("no limit".into(), ""),
                    // Money has cents, unless it is finer than that.
                    Kind::Number("$", _) => (v.parse::<f64>().ok().filter(|_| v.split_once('.').is_none_or(|x| x.1.len() < 2)).map_or(format!("${v}"), |n| format!("${n:.2}")), ""),
                    Kind::Number(a, z) => (format!("{a}{v}{z}"), ""),
                    Kind::Count => (util::count(v.parse().unwrap_or(0)), ""),
                    Kind::Model if !app.ai.models.is_empty() && !app.ai.models.contains(&v) && !app.ai.models.iter().any(|m| m.split(':').next() == Some(v.as_str())) => (v, "not installed"),
                    _ if v.is_empty() => ("automatic".into(), ""),
                    _ => (v, ""),
                };
                let st = if own { t.bold(t.accent) } else { t.s(t.text) };
                let e = put(b, vx, y, room, &util::fit(&text, room as usize), st);
                put(b, e + 2, y, right.saturating_sub(e + 2), note, t.s(t.warn));
            }
        }
    }
    scrollbar(b, Rect { x: r.x, y: list_y, width: r.width, height: page as u16 }, t, d.top, rows.len());
    let s = &SETTINGS[d.sel];
    let y = r.bottom() - 4;
    let (l, st) = match &d.error {
        Some(e) => (e.clone(), t.s(t.bad)),
        None => {
            let v = defaults.get(s.key);
            (if v.is_empty() || matches!(s.kind, Kind::Model | Kind::Url) { s.help.into() } else { format!("{}. Default: {}", s.help, match v.as_str() { "true" => "on", "false" => "off", v => v }) }, t.s(t.dim))
        }
    };
    for (i, l) in wrap(&l, r.width as usize - 4).iter().take(2).enumerate() {
        put(b, x, y + i as u16, r.width - 4, l, st);
    }
    let keys: &[(&str, &str)] = match (d.filtering, d.edit.is_some(), s.kind) {
        (true, _, _) => &[("Enter", "done filtering"), ("↑/↓", "select"), ("Esc", "clear")],
        (_, true, _) => &[("Enter", "apply"), ("Esc", "cancel")],
        (_, _, Kind::Bool | Kind::Choice(_)) => &[("Enter", "change"), ("/", "filter"), ("r", "default"), ("y", "copy path"), ("Esc", "close")],
        (_, _, Kind::Model) => &[("Enter", "type a name"), ("l", "next installed"), ("/", "filter"), ("r", "default"), ("Esc", "close")],
        _ => &[("Enter", "edit"), ("/", "filter"), ("r", "default"), ("y", "copy path"), ("Esc", "close")],
    };
    let mut cx = x;
    for (k, l) in keys {
        let from = cx;
        cx = runs(b, cx, r.bottom() - 2, right, &[(k, t.s(t.accent)), (" ", Style::new()), (l, t.s(t.dim))]);
        if let Some((c, m)) = key_of(k) {
            hits.push((Rect { x: from, y: r.bottom() - 2, width: cx - from, height: 1 }, Hit::Press(c, m)));
        }
        cx += 3;
    }
    app.pointer.hits.extend(hits);
    caret
}

/// Which columns name a row and which are compared, with the price of it all.
fn versus(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, v: &mut crate::app::versus::Versus) {
    use crate::grid::join::Role;
    let n = v.cols.as_ref().map_or(3, |c| c.len());
    let w = 84.min(area.width.saturating_sub(4));
    let inner = w.saturating_sub(4);
    let mut notes: Vec<(String, Style)> = vec![];
    if let Some(Err(e)) = &v.price {
        notes.extend(wrap(e, inner as usize).into_iter().take(4).map(|l| (l, t.s(t.bad))));
    }
    notes.extend(v.notes.iter().flat_map(|l| wrap(l, inner as usize).into_iter().take(2)).map(|l| (l, t.s(t.dim))));
    if v.cols.as_ref().is_some_and(|c| !c.is_empty() && c.iter().all(|c| c.role != Role::Match)) {
        notes.push(("Nothing to match rows by, so only the totals are compared".into(), t.s(t.warn)));
    }
    let extra = notes.len() as u16 + u16::from(!notes.is_empty());
    let r = card(b, area, t, w, (n as u16).max(1).saturating_add(7 + extra));
    app.pointer.hits.push((r, Hit::Card));
    let (x, right) = (r.x + 2, r.right() - 2);
    let name = |s: &str| util::fit(s, 26);
    let e = runs(b, x, r.y + 1, right, &[("Compare  ", t.bold(t.text)), (&name(&v.a.name), t.bold(t.bad)), ("  →  ", t.s(t.dim)), (&name(&v.b.name), t.bold(t.good))]);
    app.pointer.hits.push((Rect { x: x + 9, y: r.y + 1, width: e.saturating_sub(x + 9), height: 1 }, Hit::Press(KeyCode::Char('s'), KeyModifiers::NONE)));
    let usd = app.cfg.usd_per_tib;
    let (price, st) = match &v.price {
        None => (format!("{} {}", spin(), if v.cols.is_none() { "reading columns" } else { "pricing" }), t.s(t.dim)),
        Some(Err(_)) => ("not possible".into(), t.s(t.bad)),
        Some(Ok(d)) if d.unknown => ("$ ?".into(), t.bold(t.warn)),
        Some(Ok(d)) if d.bytes == 0 => ("free".into(), t.bold(t.good)),
        Some(Ok(d)) => {
            // The smallest charge for reading a table is 10 MB.
            let n = d.bytes.max(10 << 20);
            let c = util::cost(n, usd);
            (format!("scans {} · {}", util::bytes(n), util::usd(c)), t.bold(if c > app.cfg.confirm_above_usd { t.warn } else { t.good }))
        }
    };
    put_right(b, e + 1, right, r.y + 1, &price, st);
    let h = r.height.saturating_sub(6 + extra) as usize;
    v.top = v.top.min(v.sel).max((v.sel + 1).saturating_sub(h.max(1)));
    for (i, c) in v.cols.iter().flatten().enumerate().skip(v.top).take(h) {
        let y = r.y + 3 + (i - v.top) as u16;
        let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
        if i == v.sel {
            fill(b, line, t.sel);
        }
        let (mark, word, col) = match c.role {
            Role::Match => ("●", "match rows by it", t.accent),
            Role::Compare if c.a.ty.numeric() && c.b.ty.numeric() && !c.b.repeated => ("~", "compare the sum", t.warn),
            Role::Compare => ("~", "compare", t.warn),
            Role::Skip => ("○", "leave out", t.faint),
        };
        put(b, x, y, 2, mark, t.bold(col));
        let nw = (inner / 2).saturating_sub(2);
        put(b, x + 2, y, nw, &util::fit(&c.b.name, nw as usize), t.s(if c.role == Role::Skip { t.dim } else { t.text }));
        let ty = if c.a.type_label() == c.b.type_label() { c.b.type_label() } else { format!("{} → {}", c.a.type_label(), c.b.type_label()) };
        put(b, x + 3 + nw, y, 18, &util::fit(&ty, 18), t.s(t.faint));
        put_right(b, x + 22 + nw, right, y, word, t.s(col));
        app.pointer.hits.push((line, Hit::Role(i)));
    }
    scrollbar(b, Rect { x: r.x, y: r.y + 3, width: r.width, height: h as u16 }, t, v.top, n);
    for (i, (l, st)) in notes.iter().enumerate() {
        put(b, x, r.bottom() - 2 - notes.len() as u16 + i as u16 - 1, inner, l, *st);
    }
    let y = r.bottom() - 2;
    let mut cx = x;
    for (k, l, code) in [("Enter", "run", KeyCode::Enter), ("Space", "change the column", KeyCode::Char(' ')), ("s", "swap sides", KeyCode::Char('s')), ("e", "open the SQL", KeyCode::Char('e')), ("Esc", "cancel", KeyCode::Esc)] {
        let from = cx;
        cx = runs(b, cx, y, right, &[(k, t.s(t.accent)), (" ", t.s(t.dim)), (l, t.s(t.dim))]);
        app.pointer.hits.push((Rect { x: from, y, width: cx - from, height: 1 }, Hit::Press(code, KeyModifiers::NONE)));
        cx += 3;
    }
}

pub fn draw(b: &mut Buffer, area: Rect, app: &mut App) -> Option<(u16, u16)> {
    let t = app.theme;
    let mut o = app.overlay.take()?;
    let small = matches!(&o, Overlay::Prompt { kind: PromptKind::Find | PromptKind::Replace | PromptKind::SearchGrid | PromptKind::Filter | PromptKind::ComputeCol, .. });
    // Live search and active theme-cycling preview need the page behind them in full colour.
    let live = small
        || matches!(&o, Overlay::Settings(d) if d.sel == 0 && d.preview_theme)
        || matches!(&o, Overlay::Setup(st) if st.step == crate::app::setup::SetupStep::FeelAndTheme)
        || matches!(&o, Overlay::Menu { .. })
        || matches!(&o, Overlay::Picker(p) if p.kind == PickKind::Themes);
    if !live {
        shade(b, &t);
    }
    let caret = match &mut o {
        Overlay::Picker(p) => picker(b, area, app, &t, p),
        Overlay::Prompt { kind, title, hint, input } => {
            if *kind == PromptKind::Ask {
                let w = area.width.saturating_sub(8).clamp(50, 96).min(area.width.saturating_sub(2));
                let field_w = w.saturating_sub(6) as usize;
                let (lines, _) = input.wrap_lines(field_w);
                let max_h = (area.height / 3).clamp(3, 8) as usize;
                let box_h = lines.len().clamp(2, max_h) as u16;
                let card_h = box_h + 6;
                let r = card(b, area, &t, w, card_h);
                app.pointer.hits.push((r, Hit::Card));
                put(b, r.x + 2, r.y + 1, r.width - 4, title, t.bold(t.text));
                let meta = if input.has_active_pastes() {
                    "hover [[ … ]] to preview".into()
                } else if lines.len() > 1 {
                    format!("{} lines · {} chars", lines.len(), input.text.chars().count())
                } else {
                    format!("{} · Shift+Enter newline", app.ai.client.provider().badge())
                };
                put_right(b, r.x + 16, r.right() - 2, r.y + 1, &meta, t.s(if input.has_active_pastes() { t.accent2 } else { t.faint }));
                let fr = Rect { x: r.x + 2, y: r.y + 3, width: r.width - 4, height: box_h };
                let c = multiline_field(b, fr, &t, input, hint, true, &mut app.pointer.hits);
                let fy = r.bottom() - 2;
                let go = " Enter · Ask AI ";
                let gx = put(b, r.x + 2, fy, r.width - 4, go, t.bold(t.bg).bg(t.accent));
                app.pointer.hits.push((Rect { x: r.x + 2, y: fy, width: gx.saturating_sub(r.x + 2), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
                put_right(b, gx + 2, r.right() - 2, fy, "Shift+Enter newline   Esc cancel", t.s(t.dim));
                Some(c)
            } else {
                let w = if small { 66 } else { 86 };
                let r = card_at(b, area, &t, w, 7, small.then(|| area.bottom().saturating_sub(9)));
                app.pointer.hits.push((r, Hit::Card));
                put(b, r.x + 2, r.y + 1, r.width - 4, title, t.bold(t.text));
                let c = field(b, Rect { x: r.x + 2, y: r.y + 3, width: r.width - 4, height: 1 }, &t, input, true, &mut app.pointer.hits);
                put(b, r.x + 2, r.y + 5, r.width - 4, hint, t.s(t.dim));
                Some(c)
            }
        }
        Overlay::Params { items, sel } => {
            let r = card(b, area, &t, 72, items.len() as u16 + 5);
            app.pointer.hits.push((r, Hit::Card));
            put(b, r.x + 2, r.y + 1, r.width - 4, "Query parameters", t.bold(t.text));
            let nw = items.iter().map(|i| width(&i.0.name)).max().unwrap_or(4).min(24) as u16 + 3;
            let mut caret = None;
            for (i, (p, v)) in items.iter().enumerate() {
                let y = r.y + 2 + i as u16;
                let on = i == *sel;
                put(b, r.x + 2, y, nw, &format!("@{}", p.name), t.s(if on { t.accent } else { t.text }));
                put(b, r.x + 2 + nw, y, 11, &p.ty.sql().to_lowercase(), t.s(t.ty));
                let c = field(b, Rect { x: r.x + nw + 13, y, width: r.width.saturating_sub(nw + 15), height: 1 }, &t, v, on, &mut app.pointer.hits);
                if on {
                    caret = Some(c);
                }
            }
            put(b, r.x + 2, r.bottom() - 2, r.width - 4, "Enter: next, then run   Ctrl+T: change type   Esc: cancel", t.s(t.dim));
            app.pointer.hits.push((Rect { x: r.x + 2, y: r.bottom() - 2, width: 21, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            caret
        }
        Overlay::Export { format, all, can_all, path, view_rows, total } => {
            let part = app.grid().is_some_and(|g| !g.whole());
            let size = app.grid().map_or(0, |g| g.sheets[0].frame.bytes() as u64 / g.loaded().max(1) * *total);
            let r = card(b, area, &t, 78, if *can_all { 12 } else { 10 });
            app.pointer.hits.push((r, Hit::Card));
            put(b, r.x + 2, r.y + 1, r.width - 4, "Export", t.bold(t.text));
            let mut x = r.x + 2;
            for (i, f) in Overlay::formats().iter().enumerate() {
                let st = if i == *format { t.bold(t.bg).bg(t.accent) } else { t.s(t.dim).bg(t.panel) };
                let l = format!(" {} ", f.ext());
                app.pointer.hits.push((Rect { x, y: r.y + 3, width: width(&l) as u16, height: 1 }, Hit::Format(i)));
                x = put(b, x, r.y + 3, 12, &l, st) + 1;
            }
            put(b, x + 1, r.y + 3, 12, "Tab", t.s(t.faint));
            let mut y = r.y + 5;
            if *can_all {
                app.pointer.hits.push((Rect { y, height: 1, ..r }, Hit::Rows(true)));
                app.pointer.hits.push((Rect { y: y + 1, height: 1, ..r }, Hit::Rows(false)));
                for (on, l) in [(*all, format!("All {} rows, streamed from BigQuery (free, about {})", util::count(*total), util::bytes(size))), (!*all, format!("Current view, {} rows{}", util::count(*view_rows as u64), if part { ". Only covers the rows loaded so far" } else { " as filtered and sorted" }))] {
                    put(b, r.x + 2, y, r.width - 4, &format!("{} {l}", if on { "●" } else { "○" }), t.s(if on { t.text } else { t.dim }));
                    y += 1;
                }
                y += 1;
            }
            let c = field(b, Rect { x: r.x + 2, y, width: r.width - 4, height: 1 }, &t, path, true, &mut app.pointer.hits);
            let fy = r.bottom() - 2;
            put(b, r.x + 2, fy, r.width - 4, if *can_all { "Enter: export   Tab: format   ↑↓: rows   Esc: cancel" } else { "Enter: export   Tab: format   Esc: cancel" }, t.s(t.dim));
            app.pointer.hits.push((Rect { x: r.x + 2, y: fy, width: 13, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            Some(c)
        }
        Overlay::Peek(tr) => {
            let r = card(b, area, &t, 64, 26);
            put(b, r.x + 2, r.y + 1, r.width - 4, &format!("{}.{}", tr.dataset, tr.table), t.bold(t.accent));
            let inner = Rect { x: r.x + 2, y: r.y + 3, width: r.width - 4, height: r.height.saturating_sub(6) };
            match app.cat.infos.get(tr) {
                Some(i) => explorer::quick_look(b, inner, &t, i),
                None => _ = put(b, inner.x, inner.y, inner.width, "Loading columns", t.s(t.dim)),
            }
            app.pointer.hits.push((r, Hit::Card));
            let fy = r.bottom() - 2;
            let mut bx = r.x + 2;
            for (lbl, key) in [
                (" Enter Open ", KeyCode::Enter),
                (" p Preview ", KeyCode::Char('p')),
                (" s Query ", KeyCode::Char('s')),
                (" Esc Close ", KeyCode::Esc),
            ] {
                let bw = width(lbl) as u16;
                if bx + bw <= r.right().saturating_sub(2) {
                    put(b, bx, fy, bw, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
                    bx += bw + 1;
                }
            }
            None
        }
        Overlay::Scope(s) => {
            // The stored result has a long internal name nobody needs to read.
            let shown = match s.sql.find("._").and_then(|i| Some((s.sql[..i].rfind('`')?, i + s.sql[i..].find('`')?))) {
                Some((a, z)) if s.sql[a..z].contains(".anon") => s.sql.replace(&s.sql[a..=z], "`this result`"),
                _ => s.sql.clone(),
            };
            let toks = crate::sql::lex(&shown);
            let lines: Vec<(usize, usize)> = shown
                .split_inclusive('\n')
                .scan(0, |a, l| {
                    let r = (*a, *a + l.trim_end_matches('\n').len());
                    *a += l.len();
                    Some(r)
                })
                .take(9)
                .collect();
            let r = card(b, area, &t, 84, 9 + lines.len().max(3) as u16);
            app.pointer.hits.push((r, Hit::Card));
            let w = r.width - 4;
            let e = put(b, r.x + 2, r.y + 1, w, &s.title, t.bold(t.accent2));
            put_right(b, e, r.right() - 2, r.y + 1, &format!("{} rows, {} loaded", util::count(s.total), util::count(s.loaded)), t.s(t.dim));
            let usd = app.cfg.usd_per_tib;
            let price = match &s.price {
                None => (format!("{} pricing", spin()), t.s(t.dim)),
                Some(Err(_)) => ("not possible".into(), t.s(t.bad)),
                Some(Ok(0)) => ("free".into(), t.bold(t.good)),
                Some(Ok(n)) => {
                    let c = util::cost(*n, usd);
                    let dear = c > app.cfg.confirm_above_usd;
                    // The smallest charge for reading a table is 10 MB.
                    (format!("scans {} · {}", util::bytes((*n).max(10 << 20)), util::usd(util::cost((*n).max(10 << 20), usd))), t.bold(if dear { t.warn } else { t.good }))
                }
            };
            for (y, all, l, (v, st)) in [(r.y + 3, true, "Every row, computed in BigQuery".to_string(), price), (r.y + 4, false, format!("Only the {} loaded rows", util::count(s.loaded)), ("free".into(), t.s(t.good)))] {
                let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                if s.all == all {
                    fill(b, line, t.sel);
                }
                put(b, r.x + 2, y, w, &format!("{} {l}", if s.all == all { "●" } else { "○" }), t.s(if s.all == all { t.text } else { t.dim }));
                put_right(b, r.x + 40, r.right() - 2, y, &v, st);
                app.pointer.hits.push((line, Hit::Rows(all)));
            }
            let y = r.y + 6;
            match &s.price {
                Some(Err(m)) => wrap(m, w as usize).iter().take(3).enumerate().for_each(|(i, l)| _ = put(b, r.x + 2, y + i as u16, w, l, t.s(t.bad))),
                _ => lines.iter().enumerate().for_each(|(i, &(a, z))| sql_line(b, r.x + 2, y + i as u16, w, &t, &shown, &toks, a, z, 0)),
            }
            let foot = r.bottom() - 2;
            if s.armed {
                put(b, r.x + 2, foot, w, "Above your cost limit. Press Enter again to run it", t.bold(t.warn));
            } else {
                put(b, r.x + 2, foot, w, "Enter: go   ↑↓: choose   e: edit as a query   Esc: cancel", t.s(t.dim));
                app.pointer.hits.push((Rect { x: r.x + 30, y: foot, width: 18, height: 1 }, Hit::Press(KeyCode::Char('e'), KeyModifiers::NONE)));
            }
            app.pointer.hits.push((Rect { x: r.x + 2, y: foot, width: 9, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            None
        }
        Overlay::Versus(v) => {
            versus(b, area, app, &t, v);
            None
        }
        Overlay::Menu { x, y, items, sel } => {
            let w = items.iter().map(|i| width(&i.label)).max().unwrap_or(10).min(area.width as usize - 12) as u16 + 8;
            let h = items.len() as u16 + 2;
            let r = Rect { x: (*x).min(area.right().saturating_sub(w)), y: (*y).min(area.bottom().saturating_sub(h)), width: w, height: h };
            fill(b, r, t.raised);
            app.pointer.hits.push((r, Hit::Card));
            for x in r.x..r.right() {
                put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.raised));
            }
            for (i, it) in items.iter().enumerate() {
                let line = Rect { y: r.y + 1 + i as u16, height: 1, ..r };
                if i == *sel {
                    fill(b, line, t.sel);
                }
                put(b, r.x + 2, line.y, w - 6, &util::fit(&it.label, w as usize - 6), t.s(t.text));
                put_right(b, r.x + 2, r.right() - 2, line.y, &it.key.to_string(), t.s(t.accent));
                app.pointer.hits.push((line, Hit::PickItem(i)));
            }
            None
        }
        Overlay::Settings(d) => settings(b, area, app, &t, d),
        Overlay::Cheaper { sel } => {
            cheaper(b, area, app, &t, sel);
            None
        }
        Overlay::Confirm { title, body, yes } => {
            let mut lines: Vec<String> = body.iter().flat_map(|l| wrap(l, 56)).collect();
            // The answer to "is it worth that much" may be that it need not be.
            let tip = app.best_saving().filter(|_| *yes == crate::app::action::Action::ForceRun).and_then(|i| app.found()?.list.as_ref()?.get(i)).map(|s| if s.bytes == 0 { s.label.clone() } else { format!("{}: {}", s.label, util::bytes(s.bytes)) });
            let tips = lines.len()..lines.len() + tip.as_ref().map_or(0, |t| 1 + wrap(t, 56).len());
            lines.extend(tip.iter().flat_map(|t| [String::new()].into_iter().chain(wrap(t, 56))));
            let r = card(b, area, &t, 62, lines.len() as u16 + 5);
            put(b, r.x + 2, r.y + 1, r.width - 4, title, t.bold(t.warn));
            for (i, l) in lines.iter().enumerate() {
                put(b, r.x + 2, r.y + 2 + i as u16, r.width - 4, l, t.s(if tips.contains(&i) { t.good } else { t.text }));
            }
            app.pointer.hits.push((r, Hit::Card));
            if tip.is_some() {
                app.pointer.hits.push((Rect { x: r.x + 32, y: r.bottom() - 2, width: 20, height: 1 }, Hit::Press(KeyCode::Char('c'), KeyModifiers::NONE)));
                runs(b, r.x + 32, r.bottom() - 2, r.right(), &[(" c ", t.bold(t.bg).bg(t.good)), (" make it cheaper", t.s(t.dim))]);
            }
            app.pointer.hits.push((Rect { x: r.x + 2, y: r.bottom() - 2, width: 14, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            app.pointer.hits.push((Rect { x: r.x + 18, y: r.bottom() - 2, width: 12, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            let verb = match yes {
                crate::app::action::Action::ConfirmRemoteAi => " approve   ",
                crate::app::action::Action::SwitchAi => " switch   ",
                _ => " run it   ",
            };
            runs(b, r.x + 2, r.bottom() - 2, r.right(), &[(" Enter ", t.bold(t.bg).bg(t.warn)), (verb, t.s(t.dim)), (" Esc ", t.s(t.text).bg(t.panel)), (" cancel", t.s(t.dim))]);
            None
        }
        Overlay::ApproveWrite { ops, sql, cost_note, scroll, .. } => {
            let line_count = sql.lines().count().max(1);
            let w = (area.width * 80 / 100).clamp(66, 114).min(area.width.saturating_sub(2));
            let chrome_h: u16 = if cost_note.is_some() { 9 } else { 8 };
            let max_sql_h = area.height.saturating_sub(chrome_h + 4).clamp(4, 24);
            let sql_h = (line_count as u16).clamp(3, max_sql_h);
            let h = (sql_h + chrome_h).min(area.height.saturating_sub(2));
            let r = card(b, area, &t, w, h);
            for cx in r.left()..r.right() {
                if r.y < b.area.bottom() && cx < b.area.right() {
                    b[(cx, r.y)].set_fg(t.bad);
                }
            }
            app.pointer.hits.push((r, Hit::Card));

            let op_label = if ops.is_empty() { "NON-SELECT".into() } else { ops.join(", ") };
            let hdr = format!("⚠ Approval Required — {op_label}");
            let lines_tag = format!("{line_count} line{}", if line_count == 1 { "" } else { "s" });
            let rx = put_right(b, r.x + 20, r.right() - 2, r.y + 1, &lines_tag, t.s(t.dim));
            put(b, r.x + 2, r.y + 1, rx.saturating_sub(r.x + 4), &hdr, t.bold(t.bad));

            let mut cy = r.y + 2;
            put(
                b,
                r.x + 2,
                cy,
                r.width.saturating_sub(4),
                "Read-only guardrail: only SELECT runs automatically. Review the FULL query below:",
                t.s(t.warn),
            );
            cy += 1;
            if let Some(note) = cost_note {
                put(b, r.x + 2, cy, r.width.saturating_sub(4), &util::fit(note, r.width.saturating_sub(4) as usize), t.s(t.dim));
                cy += 1;
            }
            cy += 1;

            let inner_h = r.bottom().saturating_sub(cy + 3).max(1);
            let max_scroll = line_count.saturating_sub(inner_h as usize);
            *scroll = (*scroll).min(max_scroll);
            let sql_box = Rect { x: r.x + 2, y: cy, width: r.width.saturating_sub(4), height: inner_h };
            fill(b, sql_box, t.panel);
            let sql_inner = Rect { x: sql_box.x + 1, y: sql_box.y, width: sql_box.width.saturating_sub(2), height: sql_box.height };
            sql_block(b, sql_inner, &t, sql, *scroll);
            scrollbar(b, Rect { x: r.x, width: r.width, ..sql_box }, &t, *scroll, line_count);

            let fy = r.bottom().saturating_sub(2);
            let approve_lbl = " Enter · Approve & run ";
            let aw = width(approve_lbl) as u16;
            put(b, r.x + 2, fy, aw, approve_lbl, t.bold(t.bg).bg(t.bad));
            app.pointer.hits.push((Rect { x: r.x + 2, y: fy, width: aw, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));

            let mut bx = r.x + 2 + aw + 2;
            let cancel_lbl = " Esc · Cancel ";
            let cw = width(cancel_lbl) as u16;
            if bx + cw < r.right().saturating_sub(2) {
                put(b, bx, fy, cw, cancel_lbl, t.s(t.text).bg(t.panel));
                app.pointer.hits.push((Rect { x: bx, y: fy, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
                bx += cw + 2;
            }
            let copy_lbl = " y · Copy SQL ";
            let yw = width(copy_lbl) as u16;
            if bx + yw < r.right().saturating_sub(2) {
                put(b, bx, fy, yw, copy_lbl, t.s(t.dim).bg(t.panel));
                app.pointer.hits.push((Rect { x: bx, y: fy, width: yw, height: 1 }, Hit::CopyText(sql.clone())));
                bx += yw + 2;
            }
            if max_scroll > 0 && bx + 12 < r.right().saturating_sub(2) {
                let first = *scroll + 1;
                let last = (*scroll + inner_h as usize).min(line_count);
                let scroll_hint = format!("lines {first}-{last}/{line_count} · j/k scroll");
                put_right(b, bx, r.right() - 2, fy, &scroll_hint, t.s(t.faint));
            }
            None
        }
        Overlay::Cell(cv) => {
            if cv.has_tree() {
                let w = (area.width * 76 / 100).clamp(50, 118).min(area.width.saturating_sub(2));
                let h = (cv.view.len() as u16 + 10).max(15).min(area.height.saturating_sub(4).min(32));
                let r = card(b, area, &t, w, h);
                app.pointer.hits.push((r, Hit::Card));
                let kind_badge = if cv.is_record { "STRUCT / ARRAY" } else { "JSON" };
                let hdr = format!("{}  ·  {}", cv.title, kind_badge);
                put(b, r.x + 2, r.y + 1, r.width - 4, &hdr, t.bold(t.accent));
                let cnt_s = format!("{} / {} paths", cv.view.len(), cv.entries.len());
                put_right(b, r.x + 2, r.right() - 2, r.y + 1, &cnt_s, t.s(t.faint));

                // Search bar row
                let sr = Rect { x: r.x + 2, y: r.y + 2, width: r.width - 4, height: 1 };
                let caret = if cv.searching || !cv.filter.text.is_empty() {
                    put(b, sr.x, sr.y, 1, "/", t.bold(t.accent));
                    let frect = Rect { x: sr.x + 2, width: sr.width.saturating_sub(2), ..sr };
                    let c = field(b, frect, &t, &cv.filter, cv.searching, &mut app.pointer.hits);
                    cv.searching.then_some(c)
                } else {
                    put(b, sr.x, sr.y, sr.width, "Press / to filter keys & values · j/k or click path · c copies BigQuery SQL", t.s(t.faint));
                    app.pointer.hits.push((sr, Hit::CellSearch));
                    None
                };

                // Path list
                let list_h = r.height.saturating_sub(9).max(3);
                let list = Rect { x: r.x + 1, y: r.y + 4, width: r.width - 2, height: list_h };
                let vis = list.height as usize;
                cv.top = cv.top.max((cv.sel + 1).saturating_sub(vis)).min(cv.sel);
                for (row, &ei) in cv.view.iter().skip(cv.top).take(vis).enumerate() {
                    let e = &cv.entries[ei];
                    let y = list.y + row as u16;
                    let on = cv.top + row == cv.sel;
                    let lr = Rect { x: list.x, y, width: list.width, height: 1 };
                    if on {
                        fill(b, lr, t.sel);
                        put(b, lr.x, y, 1, "▌", t.s(t.accent));
                    }
                    app.pointer.hits.push((lr, Hit::CellRow(cv.top + row)));
                    let ind = (e.indent * 2).min(18) as u16;
                    let kx = lr.x + 2 + ind;
                    let right = lr.right().saturating_sub(2);
                    if kx < right {
                        let kst = if on { t.bold(t.accent) } else { t.s(t.accent) };
                        let vst = if e.is_container {
                            t.s(t.faint)
                        } else if e.is_string {
                            t.s(t.string)
                        } else {
                            t.s(t.num)
                        };
                        let after_k = put(b, kx, y, right.saturating_sub(kx), &e.key, kst);
                        if after_k + 2 < right {
                            let after_col = put(b, after_k, y, 2, ": ", t.s(t.dim));
                            let rem = right.saturating_sub(after_col) as usize;
                            put(b, after_col, y, rem as u16, &util::fit(&e.val, rem), vst);
                        }
                    }
                }
                if cv.view.is_empty() {
                    put(b, list.x + 2, list.y, list.width - 4, "No matching paths", t.s(t.dim));
                }
                scrollbar(b, Rect { x: r.x, width: r.width, ..list }, &t, cv.top, cv.view.len());

                // Live BigQuery SQL extraction preview bar
                let sql_y = r.bottom() - 4;
                let sql_r = Rect { x: r.x + 2, y: sql_y, width: r.width - 4, height: 1 };
                fill(b, sql_r, t.panel);
                if let Some(e) = cv.selected() {
                    let sx = put(b, sql_r.x + 1, sql_y, 5, "SQL ", t.bold(t.good));
                    let rem = sql_r.right().saturating_sub(sx + 1) as usize;
                    put(b, sx, sql_y, rem as u16, &util::fit(&e.sql_expr, rem), t.s(t.text));
                }

                // Action pills footer (with 1-row bottom card padding)
                let fy = r.bottom() - 2;
                let mut bx = r.x + 2;
                let btns: &[(&str, Style, Hit)] = &[
                    (" c Copy SQL ", t.bold(t.bg).bg(t.good), Hit::CellCopySql),
                    (" v Copy value ", t.s(t.text).bg(t.panel), Hit::CellCopyVal),
                    (" y Copy all ", t.s(t.text).bg(t.panel), Hit::CellCopyAll),
                    (" / Search ", t.s(t.dim).bg(t.panel), Hit::CellSearch),
                    (" Esc Close ", t.s(t.dim).bg(t.panel), Hit::Press(KeyCode::Esc, KeyModifiers::NONE)),
                ];
                for (lbl, st, hit) in btns {
                    let bw = width(lbl) as u16;
                    if bx + bw <= r.right().saturating_sub(2) {
                        put(b, bx, fy, bw, lbl, *st);
                        app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, hit.clone()));
                        bx += bw + 1;
                    }
                }
                caret
            } else {
                let w = (area.width * 7 / 10).max(50);
                let wrapped = if cv.sql { vec![] } else { wrap(&cv.text, w as usize - 5) };
                let n = if cv.sql { cv.text.lines().count() } else { wrapped.len() };
                let r = card(b, area, &t, w, (n as u16).saturating_add(6).min(area.height * 8 / 10));
                app.pointer.hits.push((r, Hit::Card));
                let inner = Rect { x: r.x + 2, y: r.y + 2, width: r.width - 4, height: r.height.saturating_sub(5) };
                put(b, r.x + 2, r.y + 1, r.width - 4, &cv.title, t.bold(t.accent));
                let cc = cv.text.chars().count();
                put_right(b, r.x + 2, r.right() - 2, r.y + 1, &format!("{} character{}", util::count(cc as u64), if cc == 1 { "" } else { "s" }), t.s(t.faint));
                cv.top = cv.top.min(n.saturating_sub(inner.height as usize));
                if cv.sql {
                    sql_block(b, inner, &t, &cv.text, cv.top);
                } else {
                    for (i, l) in wrapped.iter().skip(cv.top).take(inner.height as usize).enumerate() {
                        put(b, inner.x, inner.y + i as u16, inner.width, l, t.s(t.text));
                    }
                }
                if cv.text.is_empty() && app.ai.work.is_some() {
                    put(b, inner.x, inner.y, inner.width, &format!("{} thinking", spin()), t.s(t.dim));
                }
                scrollbar(b, Rect { width: r.width, x: r.x, ..inner }, &t, cv.top, n);
                let fy = r.bottom() - 2;
                let mut bx = r.x + 2;
                for (lbl, hit) in [(" y Copy ", Hit::CellCopyAll), (" Esc Close ", Hit::Press(KeyCode::Esc, KeyModifiers::NONE))] {
                    let bw = width(lbl) as u16;
                    if bx + bw <= r.right().saturating_sub(2) {
                        put(b, bx, fy, bw, lbl, t.s(t.text).bg(t.panel));
                        app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, hit));
                        bx += bw + 1;
                    }
                }
                if bx + 12 < r.right().saturating_sub(2) {
                    put(b, bx + 1, fy, r.right().saturating_sub(bx + 3), "j/k or wheel to scroll", t.s(t.dim));
                }
                None
            }
        }
        Overlay::CopyAs { sel } => {
            let fmts = crate::app::facet::COPY_AS_FORMATS;
            let r = card(b, area, &t, 70, (fmts.len() as u16) + 6);
            app.pointer.hits.push((r, Hit::Card));
            let rows_n = app.grid().map_or(0, |g| g.top().targets().len());
            put(b, r.x + 2, r.y + 1, r.width - 4, "Copy results as…", t.bold(t.text));
            put_right(b, r.x + 2, r.right() - 2, r.y + 1, &format!("{} rows", util::count(rows_n as u64)), t.s(t.dim));
            for (i, &(_, key, name, desc)) in fmts.iter().enumerate() {
                let y = r.y + 3 + i as u16;
                let on = i == *sel;
                let lr = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                if on {
                    fill(b, lr, t.sel);
                    put(b, lr.x, y, 1, "▌", t.s(t.accent));
                }
                app.pointer.hits.push((lr, Hit::CopyAsItem(i)));
                let badge = format!(" {} ", key);
                put(b, lr.x + 2, y, 3, &badge, if on { t.bold(t.bg).bg(t.accent) } else { t.bold(t.accent).bg(t.panel) });
                let nx = put(b, lr.x + 7, y, 22, name, if on { t.bold(t.text) } else { t.s(t.text) });
                let rem = lr.right().saturating_sub(nx + 2) as usize;
                put(b, nx + 2, y, rem as u16, &util::fit(desc, rem), t.s(if on { t.dim } else { t.faint }));
            }
            put(b, r.x + 2, r.bottom() - 2, r.width - 4, "Press letter (m/i/u/c/j/t) or 1-6 or click · Esc close", t.s(t.dim));
            None
        }
        Overlay::Facet(st) => {
            let w = area.width.saturating_sub(8).clamp(48, 92).min(area.width.saturating_sub(2));
            let h = (st.entries.len() as u16 + 8).max(14).min(area.height.saturating_sub(4).min(28));
            let r = card(b, area, &t, w, h);
            app.pointer.hits.push((r, Hit::Card));
            let title_s = format!("Filter values · {}", st.col_name);
            put(b, r.x + 2, r.y + 1, r.width - 4, &title_s, t.bold(t.text));
            let checked = st.checked_count();
            let stats = format!("{checked} selected · {} distinct", util::count(st.total_distinct as u64));
            put_right(b, r.x + 2, r.right() - 2, r.y + 1, &stats, t.s(if checked > 0 { t.good } else { t.dim }));

            // Fuzzy search bar
            put(b, r.x + 2, r.y + 2, 1, "›", t.bold(t.accent));
            let caret = field(b, Rect { x: r.x + 4, y: r.y + 2, width: r.width - 6, height: 1 }, &t, &st.filter, true, &mut app.pointer.hits);

            // Checkbox rows
            let list = Rect { x: r.x + 1, y: r.y + 4, width: r.width - 2, height: r.height.saturating_sub(7).max(2) };
            let vis = list.height as usize;
            st.top = st.top.max((st.sel + 1).saturating_sub(vis)).min(st.sel);
            let max_c = st.entries.iter().map(|e| e.count).max().unwrap_or(1).max(1);
            for (row, &ei) in st.view.iter().skip(st.top).take(vis).enumerate() {
                let e = &st.entries[ei];
                let y = list.y + row as u16;
                let on = st.top + row == st.sel;
                let lr = Rect { x: list.x, y, width: list.width, height: 1 };
                if on {
                    fill(b, lr, t.sel);
                    put(b, lr.x, y, 1, "▌", t.s(t.accent));
                }
                app.pointer.hits.push((lr, Hit::FacetItem(st.top + row)));
                let chk = if e.checked { "[✓]" } else { "[ ]" };
                put(b, lr.x + 2, y, 3, chk, t.bold(if e.checked { t.good } else { t.faint }));
                let pct = if st.total_rows == 0 { 0.0 } else { e.count as f64 / st.total_rows as f64 * 100.0 };
                let bar_n = ((e.count * 8) / max_c).max(usize::from(e.count > 0));
                let bar = format!("{}{}", "▪".repeat(bar_n), " ".repeat(8 - bar_n));
                let right_txt = format!("{} ({pct:>4.1}%)  {bar}", util::count(e.count as u64));
                let rx = put_right(b, lr.x + 14, lr.right() - 2, y, &right_txt, t.s(t.dim));
                let val_w = rx.saturating_sub(lr.x + 8) as usize;
                let (lbl, vst) = match &e.value {
                    Some(v) => (util::fit(v, val_w), if on { t.bold(t.text) } else { t.s(t.text) }),
                    None => ("NULL".into(), t.s(t.faint)),
                };
                put(b, lr.x + 6, y, val_w as u16, &lbl, vst);
            }
            if st.view.is_empty() {
                put(b, list.x + 3, list.y, list.width - 4, "No values match", t.s(t.dim));
            }
            scrollbar(b, Rect { x: r.x, width: r.width, ..list }, &t, st.top, st.view.len());

            // Action footer
            let fy = r.bottom() - 2;
            let apply_lbl = if checked > 0 {
                format!(" Enter · Apply {checked} selected ")
            } else {
                " Space · Toggle values ".into()
            };
            let aw = width(&apply_lbl) as u16;
            let ast = if checked > 0 { t.bold(t.bg).bg(t.good) } else { t.s(t.dim).bg(t.panel) };
            put(b, r.x + 2, fy, aw, &apply_lbl, ast);
            app.pointer.hits.push((Rect { x: r.x + 2, y: fy, width: aw, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            let mut bx = r.x + 2 + aw + 1;
            for (lbl, hit) in [
                (" Ctrl+A All ", Hit::FacetAll),
                (" Ctrl+N None ", Hit::FacetNone),
                (" Esc Cancel ", Hit::Press(KeyCode::Esc, KeyModifiers::NONE)),
            ] {
                let bw = width(lbl) as u16;
                if bx + bw <= r.right().saturating_sub(2) {
                    put(b, bx, fy, bw, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, hit));
                    bx += bw + 1;
                }
            }
            Some(caret)
        }
        Overlay::Help { top, filter } => help(b, area, app, &t, top, filter),
        Overlay::SaveTable(s) => save_table(b, area, app, &t, s),
        Overlay::ScriptJobs(s) => {
            script_jobs(b, area, app, &t, s);
            None
        }
        Overlay::WidgetStudio(s) => dashboard::draw_studio(b, area, app, &t, s),
        Overlay::DashFilter(df) => dashboard::draw_filter(b, area, app, &t, df),
        Overlay::AiDash(st) => ai_studio::draw_ai_dash(b, area, app, &t, st),
        Overlay::AiSetup(st) => ai_studio::draw_ai_setup(b, area, app, &t, st),
        Overlay::Setup(st) => setup::draw(b, area, app, &t, st),
        Overlay::Vault(v) => {
            draw_vault(b, area, app, &t, v);
            None
        }
    };
    if app.overlay.is_none() {
        app.overlay = Some(o);
    }
    caret
}

fn picker(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, p: &mut Picker) -> Option<(u16, u16)> {
    let (name, hint) = match p.kind {
        PickKind::Anything => ("Find anything", "> commands   @ tables   . columns   / saved .sql   # past queries"),
        PickKind::Commands | PickKind::Keys | PickKind::Next => ("Commands", ""),
        PickKind::Projects => ("Switch project", "The active project is billed for queries"),
        PickKind::Tables => ("Find table", "Enter: open   Alt+Enter: insert name   Ctrl+Y: copy"),
        PickKind::History => ("Query history", "Enter open  Ctrl+B bqx only  Tab all projects  Ctrl+S star  Ctrl+Y copy  Ctrl+D forget  Alt+Enter new tab"),
        PickKind::Tabs => ("Switch tab", "Press a number to jump"),
        PickKind::Versus => ("Compare this query with", "Matched by dimensions, in BigQuery. Any number of rows"),
        PickKind::VerifyRefactor => ("Verify refactor against", "Runs both queries in parallel and compares cost, latency & rows"),
        PickKind::Compare => ("Compare with", "Earlier results of this tab, and other tabs"),
        PickKind::Columns | PickKind::Fields | PickKind::Datasets => ("Go to column", ""),
        PickKind::Files => ("Saved SQL files", "Enter: open   Alt+Enter: new tab   Space q S saves the active query"),
        PickKind::Dashboards => ("Mini-dashboards", "Enter: open or create   Ctrl+D: delete dashboard file"),
        PickKind::Workspaces => ("Workspaces (tab groups)", "Enter: switch or create   Ctrl+R: rename   Ctrl+D: delete"),
        PickKind::Notes => ("Notes about tables and terms", "Enter: open in $EDITOR. The AI gets the ones that fit a question"),
        PickKind::Themes => ("Theme", ""),
    };
    let hist = p.kind == PickKind::History;
    let (w, h) = match p.kind {
        PickKind::History => (area.width.saturating_sub(8).min(170), area.height.saturating_sub(4)),
        PickKind::Tables | PickKind::Versus | PickKind::VerifyRefactor | PickKind::Notes => (110, 24),
        PickKind::Themes => (34, 11),
        PickKind::Workspaces => (78, (p.total() as u16 + 7).clamp(10, 18)),
        PickKind::Anything => (100, area.height * 7 / 10),
        _ => (76, 22),
    };
    let r = card(b, area, t, w, h);
    app.pointer.hits.push((r, Hit::Card));
    let scope = if hist && app.hist_all { " · all projects" } else { "" };
    let hdr_end = put(b, r.x + 2, r.y + 1, r.width - 4, &format!("{name}{scope}"), t.bold(t.text));
    let cnt_x = put_right(b, r.x + 2, r.right() - 2, r.y + 1, &format!("{} / {}", p.view.len(), p.total()), t.s(t.faint));
    if hist {
        let blbl = if app.hist_bqx_only { " ✦ bqx only (Ctrl+B) " } else { " all sources (Ctrl+B) " };
        let bw = width(blbl) as u16;
        if cnt_x > hdr_end + bw + 4 {
            let bx = cnt_x.saturating_sub(bw + 2);
            let bst = if app.hist_bqx_only { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.panel) };
            put(b, bx, r.y + 1, bw, blbl, bst);
            app.pointer.hits.push((Rect { x: bx, y: r.y + 1, width: bw, height: 1 }, Hit::Press(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        }
    }
    put(b, r.x + 2, r.y + 2, 1, "›", t.bold(t.accent));
    let caret = field(b, Rect { x: r.x + 4, y: r.y + 2, width: r.width - 6, height: 1 }, t, &p.input, true, &mut app.pointer.hits);
    let foot = if hint.is_empty() {
        u16::from(r.height >= 8)
    } else if r.height >= 9 {
        3
    } else {
        1
    };
    let mut list = Rect { x: r.x, y: r.y + 4, width: r.width, height: r.height.saturating_sub(4 + foot) };
    let wide = hist && r.width > 100;
    let mut preview = Rect::default();
    if hist {
        if wide {
            list.width = r.width / 2;
            preview = Rect { x: list.right() + 1, y: r.y + 4, width: r.width - list.width - 3, height: list.height };
        } else {
            let ph = list.height / 2;
            list.height -= ph;
            preview = Rect { x: r.x + 2, y: list.bottom() + 1, width: r.width - 4, height: ph.saturating_sub(1) };
        }
    }
    let n = list.height as usize;
    p.page = n.max(1);
    p.top = p.top.max((p.sel + 1).saturating_sub(p.page)).min(p.sel);
    let mut before = p.top.checked_sub(1).and_then(|i| p.view.get(i)).map(|&r| app.pick_item(p, r));
    for (row, &i) in p.view.iter().skip(p.top).take(n).enumerate() {
        let above = before.replace(app.pick_item(p, i));
        let Some(it) = &before else { continue };
        let y = list.y + row as u16;
        let line = Rect { y, height: 1, ..list };
        let on = p.top + row == p.sel;
        if on {
            fill(b, line, t.sel);
            put(b, line.x, y, 1, "▌", t.s(t.accent));
        }
        app.pointer.hits.push((line, Hit::PickItem(p.top + row)));
        let ic = match it.icon {
            "★" => t.warn,
            "✗" => t.bad,
            "↺" => t.good,
            "›" => t.faint,
            "◆" | "▸" => t.accent,
            _ => t.accent2,
        };
        put(b, line.x + 2, y, 1, it.icon, t.s(ic));
        let rx = put_right(b, line.x + 4, line.right() - 2, y, &it.right, t.s(if matches!(it.kind, PickKind::Commands | PickKind::Keys | PickKind::Next) { t.accent } else { t.dim }));
        let room = rx.saturating_sub(line.x + 6);
        if it.kind == PickKind::History {
            let above = above.as_ref().filter(|a| a.kind == PickKind::History);
            let same = above.filter(|a| crate::sql::shape(&a.label) == crate::sql::shape(&it.label));
            // The same query with other values shows just those values.
            if let Some(v) = same.and_then(|a| crate::sql::variation(&a.label, &it.label)) {
                put(b, line.x + 4, y, 2, "↳", t.s(t.faint));
                let s = util::fit(&v, room.saturating_sub(2) as usize);
                sql_line(b, line.x + 6, y, room.saturating_sub(2), t, &s, &crate::sql::lex(&s), 0, s.len(), 0);
                continue;
            }
            let s = util::fit(&it.label, room as usize);
            let toks = crate::sql::lex(&s);
            sql_line(b, line.x + 4, y, room, t, &s, &toks, 0, s.len(), 0);
        } else {
            let e = put(b, line.x + 4, y, room, &util::fit(&it.label, room as usize), if on { t.bold(t.text) } else { t.s(t.text) });
            if !matches!(it.kind, PickKind::Tables | PickKind::Datasets) && e + 4 < rx {
                put(b, e + 2, y, rx - e - 4, &util::fit(&it.detail, (rx - e - 4) as usize), t.s(if on || it.kind == PickKind::Fields { t.dim } else { t.faint }));
            }
        }
    }
    if p.view.is_empty() {
        put(b, list.x + 4, list.y, list.width - 4, "Nothing matches", t.s(t.dim));
    }
    scrollbar(b, list, t, p.top, p.view.len());
    if let Some(Row::Past(i)) = p.current().filter(|_| hist)
        && let Some(h) = app.history.get(i)
    {
        let x = preview.x + 1;
        let w = preview.width.saturating_sub(1);
        if wide {
            for y in preview.y..preview.bottom() {
                put(b, preview.x - 1, y, 1, "│", t.s(t.border));
            }
        }
        let cost = util::cost(h.bytes.max(0) as u64, app.cfg.usd_per_tib);
        let mut facts = format!("{} · {}", util::local_time(h.at), util::duration(h.ms));
        if h.bytes > 0 {
            facts += &format!(" · {} · {}", util::bytes(h.bytes as u64), util::usd(cost));
        }
        if h.rows >= 0 {
            facts += &format!(" · {} rows", util::count(h.rows as u64));
        }
        if h.runs > 1 {
            facts += &format!(" · run {}×", h.runs);
        }
        put(b, x, preview.y, w, &facts, t.s(t.dim));
        let src_tag = if h.from_bqx { " · via bqx" } else { " · external / scheduled" };
        let proj_end = put(b, x, preview.y + 1, w, &h.project, t.s(t.faint));
        if proj_end + width(src_tag) as u16 <= x + w {
            put(b, proj_end, preview.y + 1, (x + w).saturating_sub(proj_end), src_tag, t.s(if h.from_bqx { t.accent2 } else { t.faint }));
        }
        let mut y = preview.y + 3;
        if let Some(e) = &h.error {
            for l in wrap(e, w as usize - 1).iter().take(3) {
                put(b, x, y, w, l, t.s(t.bad));
                y += 1;
            }
            y += 1;
        }
        sql_block(b, Rect { x, y, width: w, height: preview.bottom().saturating_sub(y) }, t, &crate::sql::readable(&h.sql, w as usize), 0);
    }
    if p.kind == PickKind::Anything {
        let fy = if r.height >= 9 { r.bottom() - 2 } else { r.bottom() - 1 };
        let active_prefix = p.input.text.chars().next().filter(|c| matches!(c, '>' | '@' | '.' | '/' | '#'));
        let scopes: &[(Option<char>, &str, &str)] = &[
            (None, "", "All"),
            (Some('>'), ">", "commands"),
            (Some('@'), "@", "tables"),
            (Some('.'), ".", "columns"),
            (Some('/'), "/", "saved .sql"),
            (Some('#'), "#", "past queries"),
        ];
        let mut sx = r.x + 2;
        let sright = r.right().saturating_sub(2);
        for &(ch, sym, lbl) in scopes {
            let on = active_prefix == ch;
            let text = if sym.is_empty() { format!(" {lbl} ") } else { format!(" {sym} {lbl} ") };
            let sw = width(&text) as u16;
            if sx + sw > sright {
                break;
            }
            if on {
                put(b, sx, fy, sw, &text, t.bold(t.pill_fg).bg(t.accent));
            } else if sym.is_empty() {
                put(b, sx, fy, sw, &text, t.s(t.dim).bg(t.panel));
            } else {
                let mut cx = put(b, sx, fy, 1, " ", Style::new().bg(t.panel));
                cx = put(b, cx, fy, width(sym) as u16, sym, t.bold(t.accent).bg(t.panel));
                put(b, cx, fy, sw.saturating_sub(1 + width(sym) as u16), &format!(" {lbl} "), t.s(t.dim).bg(t.panel));
            }
            sx += sw + 1;
        }
    } else if !hint.is_empty() {
        let fy = if r.height >= 9 { r.bottom() - 2 } else { r.bottom() - 1 };
        put(b, r.x + 2, fy, r.width - 4, hint, t.s(t.dim));
    }
    Some(caret)
}

fn help(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, top: &mut usize, filter: &Input) -> Option<(u16, u16)> {
    let r = card(b, area, t, 136, area.height.saturating_sub(4));
    app.pointer.hits.push((r, Hit::Card));
    let title_s = "Keyboard shortcuts · Start here or type to search";
    put(b, r.x + 2, r.y + 1, r.width - 4, title_s, t.bold(t.text));
    put(b, r.x + 2, r.y + 2, 1, "›", t.bold(t.accent));
    let caret = field(b, Rect { x: r.x + 4, y: r.y + 2, width: r.width - 6, height: 1 }, t, filter, true, &mut app.pointer.hits);
    if filter.text.is_empty() {
        put(b, r.x + 4, r.y + 2, r.width - 6, "Type to filter shortcuts (e.g. chart, export, dashboard, vim)…", t.s(t.faint));
    }

    const CORE: &[(&str, &str)] = &[
        ("Ctrl+Enter / F5", "Run statement or selection"),
        ("Ctrl+K", "Command palette (commands, tables, SQL)"),
        ("Ctrl+E", "Explore projects, datasets, and tables"),
        ("Ctrl+R", "Search past queries"),
        ("Esc", "Toggle between SQL editor & Results"),
        ("Right-click / ⋯", "Context menu for item under cursor"),
        ("Space", "Guided leader menu (outside text entry)"),
        ("F1 / ?", "Open or close this searchable cheat sheet"),
    ];
    let is_core_dup = |k: &str| {
        matches!(k, "Ctrl+Enter / F5" | "Ctrl+K / Ctrl+Shift+P" | "Ctrl+E" | "Ctrl+R" | "F1 / ?" | "right click")
    };
    let cur_group = match (app.focus, &app.tabs[app.active].kind) {
        (Focus::Explorer, _) => "Explorer",
        (Focus::Editor, _) => "Query",
        (_, TabKind::Query(q)) if q.bottom == crate::app::state::BottomView::Ai => "AI chat",
        (_, TabKind::Table(t)) if t.page != crate::app::state::TablePage::Preview => "Table",
        (_, TabKind::Jobs(_)) => "Jobs",
        (_, TabKind::Dashboard(d)) if d.zoomed.is_none() => "Dashboard",
        (_, k) if k.grid().is_some_and(|g| g.sheets.last().is_some_and(|s| s.chart.is_some())) => "Chart",
        _ => "Grid",
    };

    let q = filter.text.trim().to_lowercase();
    let matches_q = |g: &str, k: &str, d: &str| {
        q.is_empty()
            || q.split_whitespace().all(|w| util::contains_ci(g, w) || util::contains_ci(k, w) || util::contains_ci(d, w))
    };

    let mut groups: Vec<(String, Vec<(&str, &str)>)> = vec![];
    if q.is_empty() {
        groups.push(("Start Here (Core 8)".into(), CORE.to_vec()));
    }
    let all = SPECS
        .iter()
        .filter(|s| !s.key.is_empty())
        .map(|s| (s.group, s.key, s.name))
        .chain(EXTRA_KEYS.iter().copied())
        .chain([
            ("Dashboard", "r / R", "Refresh all widgets / refresh selected widget"),
            ("Dashboard", "+ / e", "Add widget / edit widget in Widget Studio"),
            ("Dashboard", "f", "Edit shared date range & @param filters"),
            ("Dashboard", "Enter", "Zoom selected widget into full grid/chart"),
            ("Dashboard", "v / w", "Cycle widget view / toggle Half or Full width"),
            ("Dashboard", "{ / } / d", "Reorder widget / remove widget"),
        ]);
    for (g, k, d) in all {
        if q.is_empty() && is_core_dup(k) {
            continue;
        }
        if !matches_q(g, k, d) {
            continue;
        }
        let label = if g == cur_group && q.is_empty() { format!("{g} (current pane)") } else { g.to_string() };
        match groups.iter_mut().find(|x| x.0 == label) {
            Some(x) => x.1.push((k, d)),
            None => groups.push((label, vec![(k, d)])),
        }
    }
    // Keep "Start Here" first, then the current pane's shortcuts, then everything else.
    if q.is_empty() {
        let cur_label = format!("{cur_group} (current pane)");
        if let Some(pos) = groups.iter().position(|x| x.0 == cur_label)
            && pos > 1
        {
            let cur = groups.remove(pos);
            groups.insert(1, cur);
        }
    }

    let cols = if r.width > 100 { 2 } else { 1 };
    let mut out: Vec<Vec<(String, &str, bool)>> = vec![vec![]; cols];
    for (g, v) in &groups {
        let c = out.iter_mut().min_by_key(|c| c.len()).unwrap();
        c.push((g.clone(), "", true));
        c.extend(v.iter().map(|(k, d)| ((*k).to_string(), *d, false)));
        c.push((String::new(), "", false));
    }
    let h = r.height.saturating_sub(7) as usize;
    let longest = out.iter().map(Vec::len).max().unwrap_or(0);
    *top = (*top).min(longest.saturating_sub(h));
    let cw = (r.width - 4) / cols as u16;
    if groups.is_empty() {
        put(b, r.x + 4, r.y + 4, r.width - 6, "No matching shortcuts", t.s(t.dim));
    } else {
        for (c, lines) in out.iter().enumerate() {
            let x = r.x + 2 + c as u16 * cw;
            for (i, (k, d, head)) in lines.iter().skip(*top).take(h).enumerate() {
                let y = r.y + 4 + i as u16;
                if *head {
                    put(b, x, y, cw, k, t.bold(if k.starts_with("Start Here") { t.good } else { t.accent2 }));
                } else {
                    let kw = 22u16.min(cw.saturating_sub(10));
                    put(b, x, y, kw, k, t.s(t.accent));
                    let desc_w = cw.saturating_sub(kw + 2);
                    put(b, x + kw + 1, y, desc_w, &util::fit(d, desc_w.saturating_sub(1) as usize), t.s(t.text));
                }
            }
        }
    }
    scrollbar(b, Rect { y: r.y + 4, height: h as u16, ..r }, t, *top, longest);
    put(b, r.x + 2, r.bottom() - 2, r.width - 4, concat!("Type to filter   ↑/↓ scroll   Esc clear/close   Ctrl+K finds any command   bqx ", env!("BQX_VERSION")), t.s(t.dim));
    Some(caret)
}

/// Dialog for materializing the current query or result slice into a BigQuery table.
fn save_table(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, s: &crate::app::materialize::SaveTable) -> Option<(u16, u16)> {
    use crate::bq::client::WriteDisposition;
    let r = card(b, area, t, 82, 11);
    app.pointer.hits.push((r, Hit::Card));
    let (x, right) = (r.x + 2, r.right() - 2);
    let heading = if s.source_file.is_some() { "Upload local file to BigQuery table" } else { "Save results to BigQuery table" };
    let e = put(b, x, r.y + 1, r.width - 4, heading, t.bold(t.text));
    let usd = app.cfg.usd_per_tib;
    let (price, pst) = if let Some(p) = &s.source_file {
        let sz = std::fs::metadata(p).map(|m| util::bytes(m.len())).unwrap_or_default();
        (format!("free load · {sz}"), t.bold(t.good))
    } else {
        match &s.price {
            None => (format!("{} pricing", spin()), t.s(t.dim)),
            Some(Err(_)) => ("cannot price".into(), t.s(t.bad)),
            Some(Ok(0)) => ("free".into(), t.bold(t.good)),
            Some(Ok(n)) => {
                let billed = (*n).max(10 << 20);
                let c = util::cost(billed, usd);
                (format!("scans {} · {}", util::bytes(billed), util::usd(c)), t.bold(if c > app.cfg.confirm_above_usd { t.warn } else { t.good }))
            }
        }
    };
    put_right(b, e + 2, right, r.y + 1, &price, pst);

    let mut cx = x;
    for (i, d) in WriteDisposition::ALL.iter().enumerate() {
        let on = *d == s.disp;
        let bg = if on && *d == WriteDisposition::Truncate { t.warn } else if on { t.accent } else { t.panel };
        let st = if on { t.bold(t.bg).bg(bg) } else { t.s(t.dim).bg(t.panel) };
        let lbl = format!(" {} ", d.label());
        app.pointer.hits.push((Rect { x: cx, y: r.y + 3, width: width(&lbl) as u16, height: 1 }, Hit::Format(i)));
        cx = put(b, cx, r.y + 3, 18, &lbl, st) + 1;
    }
    put(b, cx + 1, r.y + 3, 12, "Tab", t.s(t.faint));

    put(b, x, r.y + 5, r.width - 4, "Destination (dataset.table or project.dataset.table):", t.s(t.dim));
    let caret = field(b, Rect { x, y: r.y + 6, width: r.width - 4, height: 1 }, t, &s.dest, true, &mut app.pointer.hits);

    if let Some(note) = &s.note {
        let st = if s.armed { t.bold(t.warn) } else { t.s(t.bad) };
        put(b, x, r.y + 8, r.width - 4, &util::fit(note, (r.width - 4) as usize), st);
    } else if let Some(Err(e)) = &s.price {
        put(b, x, r.y + 8, r.width - 4, &util::fit(e, (r.width - 4) as usize), t.s(t.bad));
    } else {
        put(b, x, r.y + 8, r.width - 4, "Writes directly inside BigQuery (no 8 GiB anonymous-table cap)", t.s(t.faint));
    }
    put(b, x, r.bottom() - 2, r.width - 4, "Enter: write table   Tab: mode   Esc: cancel", t.s(t.dim));
    app.pointer.hits.push((Rect { x, y: r.bottom() - 2, width: 18, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
    Some(caret)
}

/// Lists child statements of a multi-statement BigQuery SCRIPT with SQL preview.
fn script_jobs(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, s: &mut crate::app::script::ScriptJobs) {
    let w = area.width.saturating_sub(8).min(140);
    let h = area.height.saturating_sub(4).min(34);
    let r = card(b, area, t, w, h);
    app.pointer.hits.push((r, Hit::Card));
    let (x, right) = (r.x + 2, r.right() - 2);
    put(b, x, r.y + 1, r.width - 4, &s.title, t.bold(t.text));
    if s.loading {
        put(b, x, r.y + 3, r.width - 4, &format!("{} loading child statements…", spin()), t.s(t.dim));
        put(b, x, r.bottom() - 2, r.width - 4, "Esc: close", t.s(t.dim));
        return;
    }
    if s.jobs.is_empty() {
        put(b, x, r.y + 3, r.width - 4, "No child statements were reported for this job", t.s(t.dim));
        put(b, x, r.bottom() - 2, r.width - 4, "Esc: close", t.s(t.dim));
        return;
    }
    let body_h = r.height.saturating_sub(6);
    let list_h = (body_h * 3 / 5).max(4);
    let preview_y = r.y + 3 + list_h + 1;
    let preview_h = r.bottom().saturating_sub(preview_y + 2);
    let page = list_h as usize;
    s.sel = s.sel.min(s.jobs.len() - 1);
    s.top = s.top.max((s.sel + 1).saturating_sub(page)).min(s.sel);
    let usd = app.cfg.usd_per_tib;
    for (row, (i, j)) in s.jobs.iter().enumerate().skip(s.top).take(page).enumerate() {
        let y = r.y + 3 + row as u16;
        let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
        if i == s.sel {
            fill(b, line, t.sel);
            put(b, line.x, y, 1, "▌", t.s(t.accent));
        }
        app.pointer.hits.push((line, Hit::PickItem(i)));
        let (ic, ic_col) = if j.error.is_some() { ("✗", t.bad) } else if j.running() { ("…", t.warn) } else { ("✓", t.good) };
        let cost = if j.cache_hit {
            "cached".into()
        } else if j.billed > 0 {
            format!("{} · {}", util::bytes(j.billed as u64), util::usd(util::cost(j.billed as u64, usd)))
        } else {
            "free".into()
        };
        let meta = format!("{} · {cost}", util::duration(j.elapsed()));
        let rx = put_right(b, x + 20, right, y, &meta, t.s(t.dim));
        let kind = j.statement.to_lowercase().replace('_', " ");
        let head = format!("#{:>2}  {:<14}", i + 1, util::fit(&kind, 14));
        put(b, x, y, 2, ic, t.s(ic_col));
        let sx = put(b, x + 2, y, 20, &head, t.s(t.accent2));
        let room = rx.saturating_sub(sx + 2);
        let one = util::one_line(crate::sql::skip_comments(&j.sql), room as usize);
        let toks = crate::sql::lex(&one);
        sql_line(b, sx + 1, y, room, t, &one, &toks, 0, one.len(), 0);
    }
    scrollbar(b, Rect { x: r.x, y: r.y + 3, width: r.width, height: list_h }, t, s.top, s.jobs.len());
    if preview_h > 0 && let Some(cur) = s.jobs.get(s.sel) {
        for px in x..right {
            put(b, px, preview_y - 1, 1, "─", t.s(t.border));
        }
        if let Some(err) = &cur.error {
            put(b, x, preview_y, right - x, &util::one_line(err, (right - x) as usize), t.s(t.bad));
            if preview_h > 1 {
                sql_block(b, Rect { x, y: preview_y + 1, width: right - x, height: preview_h - 1 }, t, &cur.sql, 0);
            }
        } else {
            sql_block(b, Rect { x, y: preview_y, width: right - x, height: preview_h }, t, &cur.sql, 0);
        }
    }
    put(b, x, r.bottom() - 2, r.width - 4, "Enter: load statement results   e: open SQL in new tab   y: copy SQL   i: copy job ID   Esc: close", t.s(t.dim));
}

/// Renders the BigQuery Savings Vault & 12-week GitHub-style query activity heatmap (`Space u $`).
fn draw_vault(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, v: &crate::store::VaultStats) {
    let w = area.width.saturating_sub(6).clamp(50, 92).min(area.width.saturating_sub(2));
    let h = 23u16.min(area.height.saturating_sub(2));
    if w < 46 || h < 14 {
        return;
    }
    let r = card(b, area, t, w, h);
    for cx in r.left()..r.right() {
        if r.y < b.area.bottom() && cx < b.area.right() {
            b[(cx, r.y)].set_fg(t.good);
        }
    }
    app.pointer.hits.push((r, Hit::Card));
    let (x, right) = (r.x + 2, r.right() - 2);
    let inner_w = right.saturating_sub(x);

    // Header
    put(b, x, r.y + 1, inner_w, "✦ BigQuery Savings Vault & Activity", t.bold(t.text));
    put_right(b, x + 20, right, r.y + 1, "local SQLite · $0", t.s(t.faint));

    // Hero Emerald Shimmer Banner
    let banner = Rect { x, y: r.y + 3, width: inner_w, height: 3 };
    fill(b, banner, t.panel);
    for by in banner.y..banner.bottom() {
        put(b, banner.x, by, 1, "▌", t.s(t.good).bg(t.panel));
    }
    let usd = util::cost(v.saved_bytes, app.cfg.usd_per_tib);
    let hero = if v.saved_bytes > 0 {
        format!("{} saved  ·  {}", util::bytes(v.saved_bytes), util::usd(usd))
    } else {
        "0 B saved yet — try Alt+P or Ask AI to cut scan costs".into()
    };
    put(b, banner.x + 2, banner.y + 1, banner.width.saturating_sub(4), &hero, t.bold(t.good).bg(t.panel));
    let sub = format!(
        "{} optimization{} · {} write{} guarded",
        v.saved_events,
        if v.saved_events == 1 { "" } else { "s" },
        v.blocked_writes,
        if v.blocked_writes == 1 { "" } else { "s" }
    );
    if banner.width > width(&hero) as u16 + width(&sub) as u16 + 6 {
        put_right(b, banner.x + 4, banner.right().saturating_sub(2), banner.y + 1, &sub, t.s(t.dim).bg(t.panel));
    }
    let shimmer = app.fx.left(|w| *w == crate::ui::fx::What::Shimmer(0));
    if shimmer > 0.0 && app.cfg.animations {
        crate::ui::fx::emerald_shimmer(b, banner, t.good, shimmer);
    }

    // 4-metric KPI strip
    let ky = r.y + 7;
    let ok_pct = if v.total_runs == 0 { 100.0 } else { v.ok_runs as f64 / v.total_runs as f64 * 100.0 };
    let kpis = [
        ("QUERIES RUN", util::count(v.total_runs), t.text),
        ("SUCCESS RATE", format!("{ok_pct:.0}%"), t.good),
        ("ZERO-ERR STREAK", format!("{} in a row", v.zero_error_streak), t.accent2),
        ("TOTAL SCANNED", util::bytes(v.scanned_bytes), t.dim),
    ];
    let col_w = inner_w / 4;
    for (i, (lbl, val, col)) in kpis.iter().enumerate() {
        let kx = x + i as u16 * col_w;
        put(b, kx, ky, col_w.saturating_sub(1), lbl, t.s(t.faint));
        put(b, kx, ky + 1, col_w.saturating_sub(1), val, t.bold(*col));
    }

    // Left: 12-week GitHub-style Activity Heatmap (7 rows × 12 weeks)
    // Right: Top Queried Tables
    let hy = r.y + 10;
    if hy + 8 < r.bottom() {
        put(b, x, hy, 36, "LAST 12 WEEKS ACTIVITY", t.bold(t.accent2));
        let max_d = v.days.iter().copied().max().unwrap_or(1).max(1);
        let day_labels = ["Mon", "", "Wed", "", "Fri", "", "Sun"];
        for (row, lbl) in day_labels.iter().enumerate() {
            let yy = hy + 1 + row as u16;
            put(b, x, yy, 3, lbl, t.s(t.faint));
            for wk in 0..12usize {
                let idx = wk * 7 + row;
                let cnt = *v.days.get(idx).unwrap_or(&0);
                let (glyph, col) = if cnt == 0 {
                    ("▪ ", t.border)
                } else {
                    let frac = cnt as f32 / max_d as f32;
                    let c = if t.blends() {
                        crate::ui::fx::mix(t.panel, t.good, 0.35 + frac * 0.65)
                    } else {
                        t.good
                    };
                    ("■ ", c)
                };
                put(b, x + 5 + wk as u16 * 2, yy, 2, glyph, t.s(col));
            }
        }
        // Legend row
        let ly = hy + 8;
        if ly + 2 < r.bottom() {
            let mut lx = put(b, x + 5, ly, 6, "Less ", t.s(t.faint));
            for lvl in [0.0f32, 0.35, 0.65, 1.0] {
                let col = if lvl == 0.0 {
                    t.border
                } else if t.blends() {
                    crate::ui::fx::mix(t.panel, t.good, lvl)
                } else {
                    t.good
                };
                lx = put(b, lx, ly, 2, if lvl == 0.0 { "▪ " } else { "■ " }, t.s(col));
            }
            put(b, lx, ly, 6, "More", t.s(t.faint));
        }

        // Right column: Top Tables (if width permits)
        let tx = x + 33;
        let tw = right.saturating_sub(tx);
        if tw >= 22 {
            put(b, tx, hy, tw, "MOST QUERIED TABLES", t.bold(t.accent));
            if v.top_tables.is_empty() {
                put(b, tx, hy + 2, tw, "Run queries to populate", t.s(t.faint));
            } else {
                let top_n = v.top_tables[0].1.max(1);
                for (i, (name, cnt)) in v.top_tables.iter().enumerate() {
                    let ty = hy + 1 + i as u16 * 2;
                    if ty + 1 >= r.bottom().saturating_sub(2) {
                        break;
                    }
                    let short = name.rsplit('.').next().unwrap_or(name);
                    let cnt_s = format!("{cnt}×");
                    let cx = put_right(b, tx + 8, right, ty, &cnt_s, t.s(t.dim));
                    put(b, tx, ty, cx.saturating_sub(tx + 1), &util::fit(short, cx.saturating_sub(tx + 1) as usize), t.s(t.text));
                    let bar_w = tw.saturating_sub(2) as usize;
                    let fill_n = ((cnt * bar_w) / top_n).max(1).min(bar_w);
                    let bar = format!("{}{}", "━".repeat(fill_n), "─".repeat(bar_w - fill_n));
                    put(b, tx, ty + 1, bar_w as u16, &bar, t.s(t.accent2));
                }
            }
        }
    }

    // Footer pills (with 1-row bottom card padding)
    let fy = r.bottom() - 2;
    let copy_lbl = " y Copy Markdown ";
    let cw = width(copy_lbl) as u16;
    put(b, x, fy, cw, copy_lbl, t.s(t.text).bg(t.panel));
    app.pointer.hits.push((Rect { x, y: fy, width: cw, height: 1 }, Hit::Press(KeyCode::Char('y'), KeyModifiers::NONE)));
    let close_lbl = " Esc Close ";
    let clw = width(close_lbl) as u16;
    put(b, x + cw + 2, fy, clw, close_lbl, t.s(t.dim).bg(t.panel));
    app.pointer.hits.push((Rect { x: x + cw + 2, y: fy, width: clw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
}
