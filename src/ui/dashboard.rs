//! Responsive rendering for disposable mini-dashboards, the Widget Studio
//! live preview environment, and shared filter dropdowns.
use super::*;
use crate::app::dashboard::{DashFilterOverlay, DashboardTab, FilterMode, StudioFocus, WidgetRun, WidgetStudio};
use crate::dashboard::{self, CardWidth, DATE_PRESETS, WidgetDef, WidgetKind};
use crate::util::{self, width};
use ratatui::crossterm::event::{KeyCode, KeyModifiers};

const SPARK: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// Draws a `TabKind::Dashboard` tab: either a zoomed widget grid/chart, or
/// the responsive header + KPI strip + scrollable bento grid.
pub fn draw(b: &mut Buffer, area: Rect, app: &mut App) {
    let t = app.theme;
    fill(b, area, t.bg);
    if matches!(&app.tabs[app.active].kind, TabKind::Dashboard(d) if d.zoomed.is_some()) {
        fill(b, area, t.panel);
        let name = match &app.tabs[app.active].kind {
            TabKind::Dashboard(d) => d.zoomed.and_then(|i| d.def.widgets.get(i)).map_or("WIDGET".into(), |w| w.title.to_uppercase()),
            _ => "WIDGET".into(),
        };
        app.pointer.hits.push((area, Hit::ResultsPane));
        grid::draw(b, area, app, &name, true);
        return;
    }

    let usd = app.cfg.usd_per_tib;
    let limit = app.cfg.confirm_above_usd;
    let hover = app.pointer.hover.filter(|_| app.overlay.is_none());
    let mut hits = vec![];
    let TabKind::Dashboard(d) = &mut app.tabs[app.active].kind else { return };

    // 1. Responsive header bar with 1-row top breathing room below the tab strip.
    let top_pad = u16::from(area.height > 10);
    let two_rows = area.width < 120;
    let hdr_h = if two_rows { 2 } else { 1 };
    let hdr = Rect { y: area.y + top_pad, height: hdr_h.min(area.height.saturating_sub(top_pad)), ..area };
    header(b, hdr, &t, d, usd, limit, two_rows, &mut hits);

    if area.height <= top_pad + hdr_h + 1 {
        app.pointer.hits.extend(hits);
        return;
    }

    // 2. Body: responsive KPI strip + responsive 1/2/3-column bento grid.
    let body = Rect { y: area.y + top_pad + hdr_h + 1, height: area.height.saturating_sub(top_pad + hdr_h + 1), ..area };
    d.view_h = body.height as usize;

    if d.def.widgets.is_empty() {
        fill(b, body, t.panel);
        let cy = body.y + body.height / 2;
        let msg = "Empty mini-dashboard. Add a widget, build with AI, or pin any query result (Space D p).";
        let x = body.x + body.width.saturating_sub(width(msg) as u16) / 2;
        put(b, x, cy.saturating_sub(1), body.width.saturating_sub(2), msg, t.s(t.dim));
        if cy + 1 < body.bottom() {
            let b1 = " + Add Widget ";
            let b2 = " ✦ Build with AI ";
            let total_w = (width(b1) + 2 + width(b2)) as u16;
            let bx = body.x + body.width.saturating_sub(total_w) / 2;
            let w1 = width(b1) as u16;
            let w2 = width(b2) as u16;
            put(b, bx, cy + 1, w1, b1, t.bold(t.bg).bg(t.accent));
            hits.push((Rect { x: bx, y: cy + 1, width: w1, height: 1 }, Hit::Press(KeyCode::Char('+'), KeyModifiers::NONE)));
            put(b, bx + w1 + 2, cy + 1, w2, b2, t.bold(t.bg).bg(t.accent2));
            hits.push((Rect { x: bx + w1 + 2, y: cy + 1, width: w2, height: 1 }, Hit::Press(KeyCode::Char('a'), KeyModifiers::NONE)));
        }
        app.pointer.hits.extend(hits);
        return;
    }

    // Separate top KPI tiles from bento charts/tables while keeping original indices.
    let tiles: Vec<usize> = (0..d.def.widgets.len()).filter(|&i| d.def.widgets[i].kind == WidgetKind::Tile).collect();
    let cards: Vec<usize> = (0..d.def.widgets.len()).filter(|&i| d.def.widgets[i].kind != WidgetKind::Tile).collect();

    // Virtual vertical layout in rows, then clip/scroll into `body`.
    let inner_w = body.width.saturating_sub(1); // leave 1 col for scrollbar
    let mut items: Vec<(usize, Rect)> = vec![];
    let mut vy = 0usize;

    // Top KPI Strip: auto-flow 1..6 tiles per row based on width.
    if !tiles.is_empty() {
        let per_row = ((inner_w as usize) / 24).max(1).min(tiles.len().min(6));
        let tile_h = if body.height >= 16 { 5usize } else { 4usize };
        for chunk in tiles.chunks(per_row) {
            let cols = chunk.len();
            let gap = 1u16;
            let cw = inner_w.saturating_sub(gap * (cols as u16 - 1)) / cols as u16;
            for (ci, &wi) in chunk.iter().enumerate() {
                let x = body.x + ci as u16 * (cw + gap);
                let w = if ci + 1 == cols { body.x + inner_w - x } else { cw };
                items.push((wi, Rect { x, y: vy as u16, width: w, height: tile_h as u16 }));
            }
            vy += tile_h + 1;
        }
    }

    // Main Bento Grid: 1 col (<95), 2 cols (95..179), up to 3 cols (>=180).
    let max_cols = if inner_w < 95 { 1 } else if inner_w >= 180 && cards.len() >= 3 { 3 } else { 2 };
    let card_h = (body.height.saturating_sub(if tiles.is_empty() { 0 } else { 6 })).clamp(9, 15) as usize;
    let mut row_buf: Vec<usize> = vec![];
    let flush_row = |row: &mut Vec<usize>, vy: &mut usize, items: &mut Vec<(usize, Rect)>| {
        if row.is_empty() {
            return;
        }
        let cols = row.len();
        let gap = 1u16;
        let cw = inner_w.saturating_sub(gap * (cols as u16 - 1)) / cols as u16;
        for (ci, &wi) in row.iter().enumerate() {
            let x = body.x + ci as u16 * (cw + gap);
            let w = if ci + 1 == cols { body.x + inner_w - x } else { cw };
            items.push((wi, Rect { x, y: *vy as u16, width: w, height: card_h as u16 }));
        }
        *vy += card_h + 1;
        row.clear();
    };
    for wi in cards {
        let full = d.def.widgets[wi].width == CardWidth::Full || max_cols == 1;
        if full {
            flush_row(&mut row_buf, &mut vy, &mut items);
            items.push((wi, Rect { x: body.x, y: vy as u16, width: inner_w, height: card_h as u16 }));
            vy += card_h + 1;
        } else {
            row_buf.push(wi);
            if row_buf.len() >= max_cols {
                flush_row(&mut row_buf, &mut vy, &mut items);
            }
        }
    }
    flush_row(&mut row_buf, &mut vy, &mut items);

    d.content_h = vy;
    d.scroll = d.scroll.min(d.content_h.saturating_sub(d.view_h));
    let scroll = d.scroll;
    let sel = d.sel;

    let total_w = d.def.widgets.len();
    let filter_names: Vec<String> = d.def.filters.iter().map(|f| f.name.clone()).collect();
    for (wi, vr) in items {
        let top = vr.y as usize;
        let bot = top + vr.height as usize;
        if bot <= scroll || top >= scroll + body.height as usize {
            continue;
        }
        // Only render cards whose top fits cleanly or clips safely into `body`.
        let sy = body.y + top.saturating_sub(scroll) as u16;
        let clip_top = scroll.saturating_sub(top) as u16;
        let avail_h = (body.bottom().saturating_sub(sy)).min(vr.height.saturating_sub(clip_top));
        if avail_h < 3 || vr.width < 12 {
            continue;
        }
        let cr = Rect { x: vr.x, y: sy, width: vr.width, height: avail_h };
        let focused = wi == sel;
        let hovered_card = hover.is_some_and(|(hx, hy)| cr.contains((hx, hy).into()));
        hits.push((cr, Hit::DashWidget(wi)));
        draw_card(b, cr, &t, wi, total_w, &filter_names, &d.def.widgets[wi], &mut d.widgets[wi], focused, hovered_card, hover, &mut hits);
    }
    scrollbar(b, body, &t, d.scroll, d.content_h);
    app.pointer.hits.extend(hits);
}

#[allow(clippy::too_many_arguments)]
fn header(b: &mut Buffer, r: Rect, t: &Theme, d: &DashboardTab, usd: f64, limit: f64, two_rows: bool, hits: &mut Vec<(Rect, Hit)>) {
    fill(b, r, t.panel);
    let y0 = r.y;
    let right = r.right().saturating_sub(1);

    // Right side of Row 1: Refresh button + combined cost + updated age.
    let (bytes, unknown, pending) = d.total_dry();
    let running = d.any_running();
    let stale = d.any_stale();
    let btn_label = if running {
        format!(" {} Refreshing ", spin())
    } else if r.width < 70 {
        " ↻ ".into()
    } else if stale {
        " ↻ Refresh* ".into()
    } else {
        " ↻ Refresh ".into()
    };
    let btn_bg = if running { t.raised } else if stale { t.warn } else { t.accent };
    let btn_fg = if running { t.accent } else { t.bg };
    let bx = put_right(b, r.x + 10, right, y0, &btn_label, t.bold(btn_fg).bg(btn_bg));
    hits.push((Rect { x: bx, y: y0, width: right.saturating_sub(bx), height: 1 }, Hit::DashRefresh));
    let mut rx = bx.saturating_sub(1);
    if r.width >= 90 {
        let ai_lbl = " ✦ AI ";
        let aw = width(ai_lbl) as u16;
        if rx > r.x + aw + 14 {
            let ax = put_right(b, r.x + 10, rx, y0, ai_lbl, t.s(t.accent2).bg(t.raised));
            hits.push((Rect { x: ax, y: y0, width: aw, height: 1 }, Hit::Press(KeyCode::Char('a'), KeyModifiers::NONE)));
            rx = ax.saturating_sub(1);
        }
        if r.width >= 104 {
            let add_w_lbl = " + Widget ";
            let ww = width(add_w_lbl) as u16;
            if rx > r.x + ww + 16 {
                let wx = put_right(b, r.x + 10, rx, y0, add_w_lbl, t.s(t.text).bg(t.raised));
                hits.push((Rect { x: wx, y: y0, width: ww, height: 1 }, Hit::Press(KeyCode::Char('+'), KeyModifiers::NONE)));
                rx = wx.saturating_sub(1);
            }
            if r.width >= 122 && !d.def.widgets.is_empty() {
                let md_lbl = " ≡ MD ";
                let mw = width(md_lbl) as u16;
                if rx > r.x + mw + 18 {
                    let mx = put_right(b, r.x + 10, rx, y0, md_lbl, t.s(t.dim).bg(t.raised));
                    hits.push((Rect { x: mx, y: y0, width: mw, height: 1 }, Hit::Do(crate::app::action::Action::DashCopyMarkdown)));
                    rx = mx.saturating_sub(2);
                } else {
                    rx = rx.saturating_sub(1);
                }
            } else {
                rx = rx.saturating_sub(1);
            }
        } else {
            rx = rx.saturating_sub(1);
        }
    } else {
        rx = bx.saturating_sub(2);
    }

    let cost_txt = if d.def.widgets.is_empty() {
        String::new()
    } else if pending {
        format!("{} pricing", spin())
    } else if unknown {
        "$ ?".into()
    } else {
        let billed = bytes.max(10 << 20);
        let c = util::cost(billed, usd);
        if r.width < 80 {
            util::usd(c)
        } else {
            format!("{}w · {} · {}", d.def.widgets.len(), util::bytes(bytes), util::usd(c))
        }
    };
    if !cost_txt.is_empty() {
        let cst = if unknown || util::cost(bytes, usd) > limit { t.warn } else { t.dim };
        rx = put_right(b, r.x + 10, rx, y0, &cost_txt, t.s(cst)).saturating_sub(2);
    }
    let last = d.last_updated();
    if last > 0 && r.width >= 100 {
        rx = put_right(b, r.x + 10, rx, y0, &format!("updated {}", util::ago(last)), t.s(t.faint)).saturating_sub(2);
    }

    // Left side of Row 1: dashboard title.
    let mut x = title(b, Rect { width: rx.saturating_sub(r.x), ..r }, t, &d.def.name.to_uppercase(), true);

    // Filter pills: on Row 1 when wide, else Row 2!
    let (fy, mut fx, fmax) = if two_rows && r.height >= 2 { (r.y + 1, r.x + 2, right) } else { (y0, x + 1, rx) };
    let date_pill = format!(" Date: {} ▾ ", dashboard::date_range_label(&d.def.date_range));
    let dw = (width(&date_pill) as u16).min(fmax.saturating_sub(fx));
    if dw > 4 {
        put(b, fx, fy, dw, &date_pill, t.s(t.accent2).bg(t.raised));
        hits.push((Rect { x: fx, y: fy, width: dw, height: 1 }, Hit::DashDate));
        fx += dw + 1;
    }
    for (i, f) in d.def.filters.iter().enumerate() {
        let val = if f.value.is_empty() { "All" } else { &f.value };
        let pill = format!(" @{}: {} ▾ ", f.name, util::fit(val, 14));
        let pw = width(&pill) as u16;
        if fx + pw + 11 > fmax {
            let rem = d.def.filters.len() - i;
            let more = format!(" +{rem} ");
            let mw = width(&more) as u16;
            if fx + mw <= fmax {
                put(b, fx, fy, mw, &more, t.s(t.dim).bg(t.raised));
                hits.push((Rect { x: fx, y: fy, width: mw, height: 1 }, Hit::DashFilter(i)));
            }
            break;
        }
        put(b, fx, fy, pw, &pill, t.s(if f.value.is_empty() { t.dim } else { t.text }).bg(t.raised));
        hits.push((Rect { x: fx, y: fy, width: pw, height: 1 }, Hit::DashFilter(i)));
        fx += pw + 1;
    }
    let add_lbl = " + Filter ";
    let aw = width(add_lbl) as u16;
    if fx + aw <= fmax {
        put(b, fx, fy, aw, add_lbl, t.s(t.faint).bg(t.raised));
        hits.push((Rect { x: fx, y: fy, width: aw, height: 1 }, Hit::DashAddFilter));
    }
    let _ = &mut x;
}

#[allow(clippy::too_many_arguments)]
fn draw_card(
    b: &mut Buffer,
    r: Rect,
    t: &Theme,
    wi: usize,
    total_w: usize,
    filter_names: &[String],
    def: &WidgetDef,
    run: &mut WidgetRun,
    focused: bool,
    hovered_card: bool,
    hover: Option<(u16, u16)>,
    hits: &mut Vec<(Rect, Hit)>,
) {
    fill(b, r, t.panel);
    let alert_msg = run.frame.as_deref().and_then(|f| dashboard::evaluate_alert(def, f));
    // Top accent edge marks the focused card clearly without heavy box borders.
    let top_col = if alert_msg.is_some() { t.bad } else if focused { t.accent } else if run.stale { t.warn } else { t.border };
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(top_col).bg(t.panel));
    }
    let (x, right) = (r.x + 2, r.right().saturating_sub(1));
    let mut rx = right;
    // Quick-action toolbar on focused or hovered cards so mouse users never need to memorize keys.
    if (focused || hovered_card) && r.width >= 34 {
        let mut acts: Vec<(&str, DashCardAct)> = vec![
            (" ↗ ", DashCardAct::Zoom),
            (" ✎ ", DashCardAct::Edit),
            (" ↻ ", DashCardAct::Refresh),
        ];
        if total_w > 1 && wi + 1 < total_w {
            acts.push((" ▶ ", DashCardAct::MoveRight));
        }
        if total_w > 1 && wi > 0 {
            acts.push((" ◀ ", DashCardAct::MoveLeft));
        }
        for (lbl, act) in acts {
            let aw = width(lbl) as u16;
            if rx <= x + aw + 10 {
                break;
            }
            let ax = put_right(b, x + 8, rx, r.y + 1, lbl, t.s(t.dim).bg(t.raised));
            hits.push((Rect { x: ax, y: r.y + 1, width: aw, height: 1 }, Hit::DashCardAct(wi, act)));
            rx = ax.saturating_sub(1);
        }
    }
    let badge = if run.running {
        (format!("{} running", spin()), t.accent)
    } else if run.error.is_some() {
        ("error".into(), t.bad)
    } else if let Some(msg) = &alert_msg {
        (format!("! {msg}"), t.bad)
    } else if run.stale {
        ("stale".into(), t.warn)
    } else if let Some(f) = &run.frame {
        let part = (f.len as u64) < run.total;
        match def.kind {
            // Its numbers are not those of the whole answer.
            WidgetKind::Chart | WidgetKind::Tile if part => (format!("first {} of {} rows only", util::count(f.len as u64), util::short_count(run.total)), t.warn),
            WidgetKind::Table => (format!("{} rows", util::count(run.total.max(f.len as u64))), t.faint),
            _ => (String::new(), t.faint),
        }
    } else {
        ("not run".into(), t.faint)
    };
    let bx = if badge.0.is_empty() || rx <= x + 12 { rx } else { put_right(b, x + 6, rx, r.y + 1, &badge.0, t.s(badge.1)).saturating_sub(1) };
    put(b, r.x + 1, r.y + 1, 1, if focused { "▌" } else { " " }, t.s(t.accent));
    put(b, x, r.y + 1, bx.saturating_sub(x), &util::fit(&def.title, bx.saturating_sub(x) as usize), if focused { t.bold(t.text) } else { t.s(t.text) });

    let body = Rect { x: r.x + 1, y: r.y + 2, width: r.width.saturating_sub(2), height: r.height.saturating_sub(2) };
    if body.height == 0 || body.width < 6 {
        return;
    }
    if let Some(err) = &run.error {
        let copy_row = body.height >= 2;
        let max_lines = if copy_row { (body.height - 1) as usize } else { body.height as usize };
        for (i, l) in wrap(err, body.width.saturating_sub(2) as usize).iter().take(max_lines).enumerate() {
            put(b, body.x + 1, body.y + i as u16, body.width - 2, l, t.s(t.bad));
        }
        if copy_row {
            let btn = " Copy error ";
            let bw = width(btn) as u16;
            if body.width > bw + 2 {
                let cx = put_right(b, body.x + 1, body.right().saturating_sub(1), body.bottom() - 1, btn, t.s(t.text).bg(t.raised));
                hits.push((Rect { x: cx, y: body.bottom() - 1, width: bw, height: 1 }, Hit::CopyText(err.clone())));
            }
        }
        return;
    }
    let Some(frame) = &run.frame else {
        put(b, body.x + 1, body.y, body.width - 1, if run.running { "Running in BigQuery…" } else { "Press r to refresh" }, t.s(t.faint));
        return;
    };
    match def.kind {
        WidgetKind::Tile => draw_tile_body(b, body, t, frame),
        WidgetKind::Chart => {
            if let Some(cs) = &mut run.chart_sheet {
                let before = hits.len();
                chart::draw_sheet(b, body, t, cs, hover, focused, true, hits);
                // Rebind clicked category bars whose X column matches a dashboard `@filter`
                // into 1-click cross-filter hit targets.
                if let Some(ch) = &cs.chart
                    && ch.times.is_empty()
                    && let Some(fname) = filter_names.iter().find(|n| n.eq_ignore_ascii_case(&ch.names.0))
                {
                    for (_, hit) in &mut hits[before..] {
                        if let Hit::Point(p) = *hit
                            && let Some(&row_idx) = cs.rows.get(p)
                            && !cs.frame.cols[0].is_null(row_idx as usize)
                        {
                            *hit = Hit::DashCrossFilter(wi, fname.clone(), cs.frame.text(0, row_idx as usize));
                        }
                    }
                }
            } else {
                draw_table_body_interactive(b, body, t, frame, Some((wi, filter_names, hover, hits)));
            }
        }
        WidgetKind::Table => draw_table_body_interactive(b, body, t, frame, Some((wi, filter_names, hover, hits))),
    }
}

pub fn draw_tile_body(b: &mut Buffer, r: Rect, t: &Theme, frame: &crate::grid::frame::Frame) {
    let kpi = dashboard::extract_kpi(frame);
    let x = r.x + 1;
    let w = r.width.saturating_sub(2);
    let e = put(b, x, r.y, w, &util::fit(&kpi.value, w as usize), t.bold(t.text));
    if let Some((delta, dir)) = &kpi.delta {
        let col = match dir {
            1 => t.good,
            -1 => t.bad,
            _ => t.dim,
        };
        if e + 2 < r.right() {
            put(b, e + 2, r.y, r.right().saturating_sub(e + 2), &util::fit(delta, r.right().saturating_sub(e + 2) as usize), t.bold(col));
        }
    }
    if r.height >= 2 && !kpi.spark.is_empty() {
        let lo = kpi.spark.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = kpi.spark.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let span = (hi - lo).max(1e-12);
        let line: String = dashboard::thin(kpi.spark, w as usize)
            .into_iter()
            .map(|v| {
                let idx = (((v - lo) / span) * 7.0).round().clamp(0.0, 7.0) as usize;
                SPARK[idx]
            })
            .collect();
        put(b, x, r.y + 1, w, &line, t.s(t.accent));
    } else if r.height >= 2 && !kpi.subtitle.is_empty() {
        put(b, x, r.y + 1, w, &util::fit(&kpi.subtitle, w as usize), t.s(t.faint));
    }
}

pub fn draw_table_body(b: &mut Buffer, r: Rect, t: &Theme, frame: &crate::grid::frame::Frame) {
    draw_table_body_interactive(b, r, t, frame, None);
}

type CrossCtx<'a> = (usize, &'a [String], Option<(u16, u16)>, &'a mut Vec<(Rect, Hit)>);

fn draw_table_body_interactive(b: &mut Buffer, r: Rect, t: &Theme, frame: &crate::grid::frame::Frame, mut cross: Option<CrossCtx<'_>>) {
    if frame.cols.is_empty() || r.height < 2 {
        return;
    }
    let max_cols = frame.cols.len().min((r.width as usize / 10).max(1));
    let cw = (r.width.saturating_sub(2) / max_cols as u16).max(6);
    // Header row
    for (c, field) in frame.fields.iter().enumerate().take(max_cols) {
        let cx = r.x + 1 + c as u16 * cw;
        put(b, cx, r.y, cw.saturating_sub(1), &util::fit(&field.name, cw.saturating_sub(1) as usize), t.bold(t.dim));
    }
    let mut buf = String::new();
    for row in 0..frame.len.min(r.height.saturating_sub(1) as usize) {
        let y = r.y + 1 + row as u16;
        for c in 0..max_cols {
            let cx = r.x + 1 + c as u16 * cw;
            let null = frame.cols[c].is_null(row);
            let mut st = if null { t.s(t.faint) } else if frame.fields[c].ty.numeric() { t.s(t.num) } else { t.s(t.text) };
            let max_w = cw.saturating_sub(1);
            if null {
                put(b, cx, y, max_w, "null", st);
            } else {
                buf.clear();
                frame.cols[c].write(row, &mut buf);
                if let Some((wi, fnames, hover, hits)) = cross.as_mut()
                    && let Some(fname) = fnames.iter().find(|n| n.eq_ignore_ascii_case(&frame.fields[c].name))
                {
                    let cell_r = Rect { x: cx, y, width: max_w, height: 1 };
                    if hover.is_some_and(|(hx, hy)| cell_r.contains((hx, hy).into())) {
                        st = t.bold(t.accent2).add_modifier(Modifier::UNDERLINED);
                    }
                    hits.push((cell_r, Hit::DashCrossFilter(*wi, fname.clone(), buf.clone())));
                }
                util::fit_in_place(&mut buf, max_w as usize);
                put(b, cx, y, max_w, &buf, st);
            }
        }
    }
}

// ---- Widget Studio Overlay (Responsive Side-by-Side / Stacked) ---------

pub fn draw_studio(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, s: &mut WidgetStudio) -> Option<(u16, u16)> {
    let w = area.width.saturating_sub(4).min(156);
    let h = area.height.saturating_sub(2).min(40);
    if w < 36 || h < 12 {
        return None;
    }
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    // Top bar
    let (x, right) = (r.x + 2, r.right() - 2);
    let heading = if s.edit_idx.is_some() { "Widget Studio · Edit" } else { "Widget Studio · Preview & Save" };
    put(b, x, r.y + 1, right.saturating_sub(x), heading, t.bold(t.text));
    let save_x = put_right(b, x + 20, right, r.y + 1, " Ctrl+S Save ", t.bold(t.bg).bg(t.good));
    app.pointer.hits.push((Rect { x: save_x, y: r.y + 1, width: right.saturating_sub(save_x), height: 1 }, Hit::Press(KeyCode::Char('s'), KeyModifiers::CONTROL)));
    let run_lbl = if s.running { format!(" {} Running ", spin()) } else { " F5 Run Preview ".into() };
    let run_x = put_right(b, x + 20, save_x.saturating_sub(1), r.y + 1, &run_lbl, t.bold(t.bg).bg(t.accent));
    app.pointer.hits.push((Rect { x: run_x, y: r.y + 1, width: save_x.saturating_sub(1).saturating_sub(run_x), height: 1 }, Hit::Press(KeyCode::F(5), KeyModifiers::NONE)));

    // Responsive split: side-by-side when wide (>=110), stacked top/bottom when narrow!
    let inner = Rect { x: r.x + 2, y: r.y + 3, width: r.width - 4, height: r.height.saturating_sub(6) };
    let (left, right_pane) = if r.width >= 110 {
        let lw = (inner.width * 44 / 100).clamp(40, 56);
        (
            Rect { width: lw, ..inner },
            Rect { x: inner.x + lw + 2, width: inner.width.saturating_sub(lw + 2), ..inner },
        )
    } else {
        let th = (inner.height / 2).max(7);
        (
            Rect { height: th, ..inner },
            Rect { y: inner.y + th + 1, height: inner.height.saturating_sub(th + 1), ..inner },
        )
    };

    let mut caret = None;
    let rows = s.control_rows();
    s.ctrl_sel = s.ctrl_sel.min(rows.len().saturating_sub(1));
    let ctrl_h = (rows.len() as u16 + 1).min(left.height);
    for (i, row) in rows.iter().enumerate() {
        let y = left.y + i as u16;
        if y >= left.y + ctrl_h {
            break;
        }
        let on = s.focus == StudioFocus::Controls && i == s.ctrl_sel;
        let line = Rect { x: left.x, y, width: left.width, height: 1 };
        if on {
            fill(b, line, t.sel);
        }
        app.pointer.hits.push((line, Hit::StudioRow(i)));
        let label = match *row {
            "dashboard" => "Dashboard",
            "title" => "Title",
            "view" => "View",
            "width" => "Width",
            "x" => "X axis",
            "y" => "Y value(s)",
            "split" => "Series split",
            "agg" => "Aggregate",
            "grain" => "Time grain",
            _ => row,
        };
        put(b, left.x + 1, y, 13, label, t.s(if on { t.accent } else { t.dim }));
        let vx = left.x + 14;
        let vw = left.right().saturating_sub(vx);
        if on && s.editing_text {
            let inp = if *row == "title" { &s.title } else { &s.new_dash_name };
            caret = Some(single_field(b, Rect { x: vx, y, width: vw, height: 1 }, t, inp, true, &mut app.pointer.hits));
            continue;
        }
        let val = studio_row_value(s, row);
        put(b, vx, y, vw, &util::fit(&val, vw as usize), t.s(t.text));
    }

    // SQL box below controls on the left pane
    let sql_y = left.y + ctrl_h + 1;
    if sql_y + 2 <= left.bottom() {
        let sql_on = s.focus == StudioFocus::Sql;
        let sql_mode_c = if sql_on && s.ed.vim.on { t.vim_mode(s.ed.vim.mode) } else { t.accent };
        let hdr = if sql_on { "▌ SQL (Tab: controls · F5: run)" } else { "  SQL (Tab or e to edit · F5: run)" };
        put(b, left.x, sql_y, left.width, hdr, t.s(if sql_on { sql_mode_c } else { t.dim }));
        if sql_on {
            let pos = format!("{}:{}", s.ed.line_of(s.ed.cur) + 1, s.ed.col_of(s.ed.cur) + 1);
            let mut rx = put_right(b, left.x + 12, left.right(), sql_y, &pos, t.s(t.faint));
            if s.ed.vim.on {
                let badge = format!(" {} ", s.ed.vim.label());
                let bw = width(&badge) as u16;
                if rx > left.x + 32 + bw {
                    rx = rx.saturating_sub(1);
                    put_right(b, left.x + 32, rx, sql_y, &badge, t.bold(t.bg).bg(sql_mode_c));
                }
            }
        }
        let sr = Rect { x: left.x, y: sql_y + 1, width: left.width, height: left.bottom().saturating_sub(sql_y + 1) };
        fill(b, sr, t.panel);
        if !sql_on {
            app.pointer.hits.push((sr, Hit::Press(KeyCode::Tab, KeyModifiers::NONE)));
        }
        let gw = (s.ed.line_count().to_string().len().max(2) as u16 + 2).min(sr.width.saturating_sub(4));
        let body = Rect { x: sr.x + gw, y: sr.y, width: sr.width.saturating_sub(gw + 1).max(1), height: sr.height };
        s.ed.scroll(body.height as usize, body.width as usize);
        let cur_line = s.ed.line_of(s.ed.cur);
        let sel = s.ed.selection();
        let mut y = body.y;
        let mut n = s.ed.top;
        while y < body.bottom() && n < s.ed.line_count() {
            let segs = s.ed.segments(n);
            let first = if n == s.ed.top { s.ed.skip } else { 0 };
            for (i, l) in segs.iter().enumerate().skip(first) {
                if y >= body.bottom() {
                    break;
                }
                let last = i + 1 == segs.len();
                let lit = n == cur_line;
                let on = lit && l.start <= s.ed.cur && (s.ed.cur < l.end || last);
                if lit && sql_on {
                    tint(b, Rect { x: sr.x, y, width: sr.width, height: 1 }, t.line);
                    if s.ed.vim.on {
                        put(b, sr.x, y, 1, "▎", t.s(sql_mode_c).bg(t.line));
                    }
                }
                if i == 0 && gw >= 3 {
                    let nst = if lit && sql_on && s.ed.vim.on {
                        t.bold(sql_mode_c)
                    } else if lit && sql_on {
                        t.s(t.text)
                    } else {
                        t.s(t.faint)
                    };
                    put_right(b, sr.x, sr.x + gw - 1, y, &(n + 1).to_string(), nst);
                }
                sql_line(b, body.x, y, body.width, t, s.ed.text(), s.ed.toks(), l.start, l.end, 0);
                let xs = |p: usize| (body.x as usize + width(&s.ed.text()[l.start..p.max(l.start)])).min(body.right() as usize) as u16;
                if let Some(sel_r) = &sel
                    && sel_r.start <= l.end
                    && sel_r.end >= l.start
                {
                    let (x0, x1) = (xs(sel_r.start.max(l.start)), xs(sel_r.end.min(l.end)));
                    let seg = Rect { x: x0, y, width: x1.saturating_sub(x0), height: 1 }.intersection(b.area);
                    b.set_style(seg, Style::new().bg(t.sel));
                }
                if on && sql_on {
                    caret = Some((xs(s.ed.cur).min(body.right().saturating_sub(1)), y));
                }
                y += 1;
            }
            n += 1;
        }
    }

    // Right / Bottom pane: LIVE PREVIEW!
    fill(b, right_pane, t.panel);
    for px in right_pane.x..right_pane.right() {
        put(b, px, right_pane.y, 1, "▔", t.s(t.accent2).bg(t.panel));
    }
    let kind_lbl = match (s.kind, s.bars) {
        (WidgetKind::Tile, _) => "KPI Tile",
        (WidgetKind::Chart, false) => "Line Chart",
        (WidgetKind::Chart, true) => "Bar Chart",
        (WidgetKind::Table, _) => "Table",
    };
    let preview_title = format!("LIVE PREVIEW · {kind_lbl}");
    put(b, right_pane.x + 2, right_pane.y + 1, right_pane.width.saturating_sub(4), &preview_title, t.bold(t.accent2));

    let pbody = Rect {
        x: right_pane.x + 1,
        y: right_pane.y + 3,
        width: right_pane.width.saturating_sub(2),
        height: right_pane.height.saturating_sub(3),
    };
    if let Some(err) = &s.error {
        let lines = wrap(err, pbody.width.saturating_sub(2) as usize);
        let copy_row = pbody.height >= 2;
        let max_lines = if copy_row { (pbody.height - 1) as usize } else { pbody.height as usize };
        let shown = lines.len().min(max_lines);
        for (i, l) in lines.iter().take(shown).enumerate() {
            put(b, pbody.x + 1, pbody.y + i as u16, pbody.width - 2, l, t.s(t.bad));
        }
        if copy_row {
            let cy = (pbody.y + shown as u16 + 1).min(pbody.bottom() - 1);
            let btn = " Copy error ";
            let bw = width(btn) as u16;
            if pbody.width > bw + 2 {
                put(b, pbody.x + 1, cy, bw, btn, t.s(t.text).bg(t.raised));
                app.pointer.hits.push((Rect { x: pbody.x + 1, y: cy, width: bw, height: 1 }, Hit::CopyText(err.clone())));
            }
        }
    } else if s.running {
        put(b, pbody.x + 1, pbody.y, pbody.width - 2, &format!("{} running preview query…", spin()), t.s(t.accent));
    } else if let Some(frame) = &s.frame {
        match s.kind {
            WidgetKind::Tile => {
                // Draw a realistic KPI card centered inside the preview pane!
                let kw = pbody.width.min(38);
                let kh = pbody.height.min(6);
                let kr = Rect { x: pbody.x + (pbody.width - kw) / 2, y: pbody.y + 1, width: kw, height: kh };
                fill(b, kr, t.raised);
                put(b, kr.x + 2, kr.y + 1, kr.width - 4, &util::fit(&s.title.text, (kr.width - 4) as usize), t.s(t.dim));
                draw_tile_body(b, Rect { x: kr.x + 1, y: kr.y + 2, width: kr.width - 2, height: kr.height.saturating_sub(2) }, t, frame);
            }
            WidgetKind::Chart => {
                if let Some(cs) = &mut s.preview {
                    let mut hits = vec![];
                    chart::draw_sheet(b, pbody, t, cs, None, true, true, &mut hits);
                } else {
                    put(b, pbody.x + 1, pbody.y, pbody.width - 2, "Pick a numeric Y column or switch to Table / Tile", t.s(t.dim));
                }
            }
            WidgetKind::Table => draw_table_body(b, pbody, t, frame),
        }
    } else {
        put(b, pbody.x + 1, pbody.y, pbody.width - 2, "Write SQL on the left and press F5 (or Ctrl+Enter) to preview", t.s(t.dim));
    }

    let foot = "←/→ change   Space multi-Y   v cycle view   Tab SQL/controls   F5 run preview   Ctrl+S save   Esc cancel";
    put(b, x, r.bottom() - 2, right.saturating_sub(x), &util::fit(foot, right.saturating_sub(x) as usize), t.s(t.dim));
    caret
}

fn studio_row_value(s: &WidgetStudio, row: &str) -> String {
    let col = |i: usize| s.frame.as_ref().and_then(|f| f.fields.get(i)).map_or_else(|| "–".into(), |c| format!("{} ({})", c.name, c.ty.sql().to_lowercase()));
    match row {
        "dashboard" => match s.dash_choices.get(s.dash_sel) {
            Some((None, _)) => format!("+ New: {}", s.new_dash_name.text),
            Some((Some(_), name)) => name.clone(),
            None => s.new_dash_name.text.clone(),
        },
        "title" => s.title.text.clone(),
        "view" => match (s.kind, s.bars) {
            (WidgetKind::Tile, _) => "● Tile   ○ Line   ○ Bar   ○ Table".into(),
            (WidgetKind::Chart, false) => "○ Tile   ● Line   ○ Bar   ○ Table".into(),
            (WidgetKind::Chart, true) => "○ Tile   ○ Line   ● Bar   ○ Table".into(),
            (WidgetKind::Table, _) => "○ Tile   ○ Line   ○ Bar   ● Table".into(),
        },
        "width" => if s.width == CardWidth::Half { "● Half   ○ Full".into() } else { "○ Half   ● Full".into() },
        "x" => col(s.x),
        "y" => {
            if let Some(f) = &s.frame {
                let nums: Vec<usize> = (0..f.fields.len()).filter(|&i| f.fields[i].ty.numeric() && !f.fields[i].repeated && i != s.x).collect();
                if nums.is_empty() {
                    "row count".into()
                } else {
                    nums.iter()
                        .take(5)
                        .map(|&i| format!("{} {}", if s.ys.contains(&i) { "[✓]" } else { "[ ]" }, f.fields[i].name))
                        .collect::<Vec<_>>()
                        .join("  ")
                }
            } else {
                "run preview first".into()
            }
        }
        "split" => if s.ys.len() > 1 { "disabled (multi-Y wide mode)".into() } else { s.split.map_or_else(|| "none".into(), col) },
        "agg" => s.agg.name().into(),
        "grain" => s.grain.map_or_else(|| "auto".into(), |g| g.name().into()),
        _ => String::new(),
    }
}

// ---- Shared Filter Overlay ---------------------------------------------

pub fn draw_filter(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, o: &DashFilterOverlay) -> Option<(u16, u16)> {
    let w = 74u16.min(area.width.saturating_sub(4));
    let h = 16u16.min(area.height.saturating_sub(4));
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 3, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));
    let (x, right) = (r.x + 2, r.right() - 2);
    let inner_w = right.saturating_sub(x);
    let mut caret = None;

    match o.mode {
        FilterMode::Date => {
            put(b, x, r.y + 1, inner_w, "Shared Filter · Date range (@start_date, @end_date, @days)", t.bold(t.text));
            for (i, (k, lbl)) in DATE_PRESETS.iter().enumerate() {
                let y = r.y + 3 + i as u16;
                let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                if i == o.sel && !o.editing {
                    fill(b, line, t.sel);
                }
                put(b, x, y, inner_w, &format!("{:<12} ({k})", lbl), t.s(t.text));
                app.pointer.hits.push((line, Hit::DashFilterRow(i)));
            }
            let cy = r.y + 3 + DATE_PRESETS.len() as u16;
            if o.editing {
                put(b, x, cy, 10, "Custom:", t.s(t.accent));
                caret = Some(single_field(
                    b,
                    Rect { x: x + 9, y: cy, width: inner_w - 9, height: 1 },
                    t,
                    &o.custom_input,
                    true,
                    &mut app.pointer.hits,
                ));
            } else {
                let line = Rect { x: r.x + 1, y: cy, width: r.width - 2, height: 1 };
                if o.sel == DATE_PRESETS.len() {
                    fill(b, line, t.sel);
                }
                put(b, x, cy, inner_w, "Custom range (YYYY-MM-DD..YYYY-MM-DD)…", t.s(t.dim));
                app.pointer.hits.push((line, Hit::DashFilterRow(DATE_PRESETS.len())));
            }
            let fy = r.bottom() - 2;
            let mut bx = x;
            for (lbl, key) in [
                (" Tab Next ", KeyCode::Tab),
                (" + Add @param ", KeyCode::Char('+')),
                (" Esc Close ", KeyCode::Esc),
            ] {
                let bw = width(lbl) as u16;
                if bx + bw <= right {
                    put(b, bx, fy, bw, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
                    bx += bw + 1;
                }
            }
        }
        FilterMode::Param(idx) => {
            let name = match &app.tabs[app.active].kind {
                TabKind::Dashboard(d) => d.def.filters.get(idx).map_or("param".into(), |f| format!("@{} ({})", f.name, f.ty)),
                _ => "param".into(),
            };
            put(b, x, r.y + 1, inner_w, &format!("Shared Filter · {name}"), t.bold(t.text));
            if o.editing {
                put(b, x, r.y + 3, inner_w, "Type value (leave empty for All):", t.s(t.dim));
                caret = Some(single_field(
                    b,
                    Rect { x, y: r.y + 4, width: inner_w, height: 1 },
                    t,
                    &o.custom_input,
                    true,
                    &mut app.pointer.hits,
                ));
            } else if o.loading_choices {
                put(b, x, r.y + 3, inner_w, &format!("{} loading dropdown values from BigQuery…", spin()), t.s(t.accent));
            } else {
                let max_h = r.height.saturating_sub(6) as usize;
                let top = o.sel.saturating_sub(max_h.saturating_sub(1));
                for (row, val) in o.choices.iter().enumerate().skip(top).take(max_h) {
                    let y = r.y + 3 + (row - top) as u16;
                    let line = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                    if row == o.sel {
                        fill(b, line, t.sel);
                    }
                    put(b, x, y, inner_w, if val.is_empty() { "All (empty)" } else { val }, t.s(if val.is_empty() { t.dim } else { t.text }));
                    app.pointer.hits.push((line, Hit::DashFilterRow(row)));
                }
            }
            if let Some(e) = &o.error {
                put(b, x, r.bottom() - 3, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let fy = r.bottom() - 2;
            let mut bx = x;
            for (lbl, key) in [
                (" e Type ", KeyCode::Char('e')),
                (" r Load SQL ", KeyCode::Char('r')),
                (" d Remove ", KeyCode::Char('d')),
                (" Tab Next ", KeyCode::Tab),
                (" Esc Close ", KeyCode::Esc),
            ] {
                let bw = width(lbl) as u16;
                if bx + bw <= right {
                    put(b, bx, fy, bw, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
                    bx += bw + 1;
                }
            }
        }
        FilterMode::AddNew => {
            put(b, x, r.y + 1, inner_w, "Add shared @param filter", t.bold(t.text));
            let ty_str = ["STRING", "INT64", "DATE", "BOOL"][o.new_ty];
            for (i, (lbl, on)) in [
                ("Name (@param):", o.new_field == 0),
                ("Type (←/→):", o.new_field == 1),
                ("Dropdown SQL (opt):", o.new_field == 2),
            ]
            .iter()
            .enumerate()
            {
                let y = r.y + 3 + i as u16 * 2;
                let row_r = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                app.pointer.hits.push((row_r, Hit::DashFilterRow(i)));
                put(b, x, y, 20, lbl, t.s(if *on { t.accent } else { t.dim }));
                let fx = x + 21;
                let fw = inner_w.saturating_sub(21);
                let fr = Rect { x: fx, y, width: fw, height: 1 };
                match i {
                    0 => {
                        let c = single_field(b, fr, t, &o.new_name, *on, &mut app.pointer.hits);
                        if *on {
                            caret = Some(c);
                        }
                    }
                    2 => {
                        let c = single_field(b, fr, t, &o.new_sql, *on, &mut app.pointer.hits);
                        if *on {
                            caret = Some(c);
                        }
                    }
                    _ => {
                        fill(b, fr, if *on { t.panel } else { t.raised });
                        put(b, fx, y, fw, &util::fit(ty_str, fw as usize), t.s(t.text));
                    }
                }
            }
            if let Some(e) = &o.error {
                put(b, x, r.bottom() - 3, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let fy = r.bottom() - 2;
            let add_btn = " Enter · Add filter ";
            let aw = width(add_btn) as u16;
            put(b, x, fy, aw, add_btn, t.bold(t.bg).bg(t.good));
            app.pointer.hits.push((Rect { x, y: fy, width: aw, height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            let cancel_btn = " Esc Cancel ";
            let cw = width(cancel_btn) as u16;
            if x + aw + 2 + cw <= right {
                put(b, x + aw + 2, fy, cw, cancel_btn, t.s(t.dim).bg(t.panel));
                app.pointer.hits.push((Rect { x: x + aw + 2, y: fy, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            }
        }
    }
    caret
}

