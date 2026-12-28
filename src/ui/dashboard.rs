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
        let msg = "Empty mini-dashboard. Add a widget, build with AI, or pin any query result (Space d P).";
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
        let per_row = ((inner_w as usize) / 24).clamp(1, tiles.len().min(6));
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
                let md_lbl = " ⎘ MD ";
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
            (" ⤢ ", DashCardAct::Zoom),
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
        if def.kind == WidgetKind::Table { (format!("{} rows", util::count(f.len as u64)), t.faint) } else { (String::new(), t.faint) }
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
        let max_pts = (w as usize).min(kpi.spark.len());
        let step = kpi.spark.len() as f64 / max_pts.max(1) as f64;
        let line: String = (0..max_pts)
            .map(|i| {
                let v = kpi.spark[((i as f64 * step) as usize).min(kpi.spark.len() - 1)];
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
    let inner = Rect { x: r.x + 2, y: r.y + 3, width: r.width - 4, height: r.height.saturating_sub(5) };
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
            fill(b, Rect { x: vx, y, width: vw, height: 1 }, t.panel);
            put(b, vx, y, vw, &util::fit(&inp.text, vw as usize), t.s(t.text));
            caret = Some((vx + (width(&inp.text[..inp.cur]) as u16).min(vw.saturating_sub(1)), y));
            continue;
        }
        let val = studio_row_value(s, row);
        put(b, vx, y, vw, &util::fit(&val, vw as usize), t.s(t.text));
    }

    // SQL box below controls on the left pane
    let sql_y = left.y + ctrl_h + 1;
    if sql_y + 2 <= left.bottom() {
        let sql_on = s.focus == StudioFocus::Sql;
        let hdr = if sql_on { "▌ SQL (Tab: controls · F5: run)" } else { "  SQL (Tab or e to edit · F5: run)" };
        put(b, left.x, sql_y, left.width, hdr, t.s(if sql_on { t.accent } else { t.dim }));
        if sql_on {
            let pos = format!("{}:{}", s.ed.line_of(s.ed.cur) + 1, s.ed.col_of(s.ed.cur) + 1);
            put_right(b, left.x + 12, left.right(), sql_y, &pos, t.s(t.faint));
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
                }
                if i == 0 && gw >= 3 {
                    put_right(b, sr.x, sr.x + gw - 1, y, &(n + 1).to_string(), t.s(if lit && sql_on { t.text } else { t.faint }));
                }
                sql_line(b, body.x, y, body.width, t, s.ed.text(), s.ed.toks(), l.start, l.end, 0);
                let xs = |p: usize| (body.x as usize + width(&s.ed.text()[l.start..p.max(l.start)])).min(body.right() as usize) as u16;
                if let Some(sel_r) = &sel
                    && sel_r.start <= l.end
                    && sel_r.end >= l.start
                {
                    let (x0, x1) = (xs(sel_r.start.max(l.start)), xs(sel_r.end.min(l.end)));
                    b.set_style(Rect { x: x0, y, width: x1.saturating_sub(x0), height: 1 }, Style::new().bg(t.sel));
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
    put(b, x, r.bottom() - 1, right.saturating_sub(x), &util::fit(foot, right.saturating_sub(x) as usize), t.s(t.dim));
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
                fill(b, Rect { x: x + 9, y: cy, width: inner_w - 9, height: 1 }, t.panel);
                put(b, x + 9, cy, inner_w - 9, &o.custom_input.text, t.s(t.text));
                caret = Some((x + 9 + width(&o.custom_input.text[..o.custom_input.cur]) as u16, cy));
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
                fill(b, Rect { x, y: r.y + 4, width: inner_w, height: 1 }, t.panel);
                put(b, x, r.y + 4, inner_w, &o.custom_input.text, t.s(t.text));
                caret = Some((x + width(&o.custom_input.text[..o.custom_input.cur]) as u16, r.y + 4));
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
            let fields = [
                ("Name (@param):", o.new_name.text.as_str(), o.new_field == 0),
                ("Type (←/→):", ty_str, o.new_field == 1),
                ("Dropdown SQL (opt):", o.new_sql.text.as_str(), o.new_field == 2),
            ];
            for (i, (lbl, val, on)) in fields.iter().enumerate() {
                let y = r.y + 3 + i as u16 * 2;
                let row_r = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
                app.pointer.hits.push((row_r, Hit::DashFilterRow(i)));
                put(b, x, y, 20, lbl, t.s(if *on { t.accent } else { t.dim }));
                let fx = x + 21;
                let fw = inner_w.saturating_sub(21);
                fill(b, Rect { x: fx, y, width: fw, height: 1 }, if *on { t.panel } else { t.raised });
                put(b, fx, y, fw, &util::fit(val, fw as usize), t.s(t.text));
                if *on && i != 1 {
                    let cur = if i == 0 { o.new_name.cur } else { o.new_sql.cur };
                    caret = Some((fx + (width(&val[..cur]) as u16).min(fw.saturating_sub(1)), y));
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

// ---- Phase 2: AI Mini-Dashboard & Blueprint Preview Overlay ------------

pub fn draw_ai_dash(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, st: &mut crate::app::ai_dash::AiDashState) -> Option<(u16, u16)> {
    use crate::app::ai_dash::AiDashPhase;
    let w = area.width.saturating_sub(6).clamp(56, 110);
    let h = match st.phase {
        AiDashPhase::Prompt => 13,
        AiDashPhase::Planning => 17,
        AiDashPhase::Blueprint | AiDashPhase::Revising | AiDashPhase::EditingWidget => 26,
        AiDashPhase::Generating => (11 + st.progress.len() as u16 * 2).clamp(16, 24),
    }
    .min(area.height.saturating_sub(2));
    let r = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    let (x, right) = (r.x + 2, r.right() - 2);
    let inner_w = right.saturating_sub(x);
    let heading = if st.append_to_active { "✦ AI Dashboard · Add Widgets" } else { "✦ AI Mini-Dashboard Builder" };
    put(b, x, r.y + 1, inner_w, heading, t.bold(t.text));

    // Clickable provider switcher pill in the top-right corner.
    let prov = app.ai.client.provider();
    let prov_lbl = if app.cfg.ai.enabled {
        format!(" {} {} · {} · Ctrl+P ", prov.icon(), prov.badge(), app.ai.client.effort().id())
    } else {
        " ⊘ No AI · Ctrl+P ".into()
    };
    let px = put_right(b, x + 24, right, r.y + 1, &prov_lbl, t.s(t.accent2).bg(t.panel));
    app.pointer.hits.push((Rect { x: px, y: r.y + 1, width: right.saturating_sub(px), height: 1 }, Hit::Press(KeyCode::Char('p'), KeyModifiers::CONTROL)));

    let mut caret = None;
    match st.phase {
        AiDashPhase::Prompt => {
            put(b, x, r.y + 3, inner_w, "Describe what you want to monitor (tables & schemas are grounded automatically):", t.s(t.dim));
            let fr = Rect { x, y: r.y + 5, width: inner_w, height: 1 };
            fill(b, fr, t.panel);
            let before = width(&st.prompt.text[..st.prompt.cur]);
            let skip = (before + 1).saturating_sub(fr.width as usize);
            let shown: String = st.prompt.text.chars().scan(0, |cw, ch| {
                let at = *cw;
                *cw += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                Some((at, ch))
            }).filter(|p| p.0 >= skip).map(|p| p.1).collect();
            if shown.is_empty() {
                put(b, fr.x, fr.y, fr.width, "e.g. Track daily orders & revenue by status, conversion rate, and top recent days", t.s(t.faint));
            } else {
                put(b, fr.x, fr.y, fr.width, &shown, t.s(t.text));
            }
            caret = Some((fr.x + (before - skip.min(before)) as u16, fr.y));
            put(b, x, r.y + 7, inner_w, "Step 1: Blueprint Preview (edit cards before writing SQL)   Step 2: Free BigQuery dry-run check", t.s(t.faint));
            if let Some(e) = &st.error {
                put(b, x, r.y + 9, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let go_lbl = " Enter · Plan Blueprint ";
            let gx = put(b, x, r.bottom() - 2, inner_w, go_lbl, t.bold(t.bg).bg(t.accent));
            app.pointer.hits.push((Rect { x, y: r.bottom() - 2, width: gx.saturating_sub(x), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            put_right(b, gx + 2, right, r.bottom() - 2, "Ctrl+P switch AI   Esc close", t.s(t.dim));
        }
        AiDashPhase::Planning => {
            let brand = super::logos::brand_color(Some(prov), t);
            let elapsed = st.since.map_or(0.0, |s| s.elapsed().as_secs_f64());
            let mut y = r.y + 3;
            let stats = if st.plan_chars > 0 {
                format!("{elapsed:.1}s · {} chars", util::count(st.plan_chars as u64))
            } else {
                format!("{elapsed:.1}s")
            };
            let rx = put_right(b, x + 20, right, y, &stats, t.s(t.dim)).saturating_sub(2);
            put(b, x, y, rx.saturating_sub(x), &format!("Prompt: {}", util::fit(&st.prompt.text, rx.saturating_sub(x + 8) as usize)), t.s(t.dim));
            y += 2;

            // Live step checklist for grounding + blueprint design.
            for (label, done) in st.plan_steps.iter().rev().take(3).collect::<Vec<_>>().into_iter().rev() {
                if y >= r.bottom().saturating_sub(3) {
                    break;
                }
                let (icon, ic, tc) = if *done {
                    ("✓", t.s(t.good), t.s(t.dim))
                } else {
                    (spin(), t.bold(brand), t.bold(t.text))
                };
                runs(b, x, y, right, &[(icon, ic), (" ", Style::new()), (label, tc)]);
                y += 1;
            }
            if st.plan_steps.is_empty() && y < r.bottom().saturating_sub(3) {
                put(b, x, y, inner_w, &format!("{} {}", spin(), st.step_msg), t.bold(brand));
                y += 1;
            }

            // Rolling thinking viewport (folds to `✓ Thought for X.Xs` once JSON begins streaming).
            if y < r.bottom().saturating_sub(3) {
                y += 1;
                let max_th = r.bottom().saturating_sub(y + 3).min(3);
                y = draw_thinking_box(b, x, y, inner_w, max_th, t, &st.thinking, st.thought_ms, st.think_since, st.plan_chars > 0);
            }
            if y + 1 < r.bottom().saturating_sub(2) {
                pulse_bar(b, x, y + 1, inner_w.min(48), t, brand, app.cfg.animations);
            }

            let cancel_lbl = " Esc Cancel ";
            let cw = width(cancel_lbl) as u16;
            let cx = put_right(b, x + 20, right, r.bottom() - 2, cancel_lbl, t.s(t.text).bg(t.panel));
            app.pointer.hits.push((Rect { x: cx, y: r.bottom() - 2, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            put(b, x, r.bottom() - 2, cx.saturating_sub(x + 2), "Building editable Blueprint Preview (no SQL run yet)", t.s(t.faint));
        }
        AiDashPhase::Blueprint | AiDashPhase::Revising | AiDashPhase::EditingWidget => {
            if let Some(bp) = &st.blueprint {
                let mut y = r.y + 3;
                // Board summary line
                let filters_s = if bp.filters.is_empty() {
                    "none".into()
                } else {
                    bp.filters.iter().map(|f| format!("@{}", f.name)).collect::<Vec<_>>().join(", ")
                };
                let mut cx = put(b, x, y, inner_w, &bp.name, t.bold(t.accent2));
                cx = put(b, cx + 2, y, right.saturating_sub(cx + 2), &format!(" Date: {} ", dashboard::date_range_label(&bp.date_range)), t.s(t.text).bg(t.panel));
                put(b, cx + 2, y, right.saturating_sub(cx + 2), &format!("Filters: {filters_s}"), t.s(t.dim));
                y += 1;
                if !st.tables.is_empty() {
                    let tnames = st.tables.iter().take(4).map(|tr| tr.table.as_str()).collect::<Vec<_>>().join(", ");
                    put(b, x, y, inner_w, &format!("Grounded tables: {tnames}"), t.s(t.faint));
                    y += 1;
                }
                y += 1;

                // Widget cards list
                let bottom_reserve = match st.phase {
                    AiDashPhase::EditingWidget => 7,
                    AiDashPhase::Revising => 6,
                    _ => 4,
                };
                let max_y = r.bottom().saturating_sub(bottom_reserve);
                for (i, wdef) in bp.widgets.iter().enumerate() {
                    if y + 1 >= max_y {
                        break;
                    }
                    let on = i == st.sel;
                    let row1 = Rect { x, y, width: inner_w, height: 2 };
                    if on {
                        fill(b, row1, t.sel);
                    }
                    app.pointer.hits.push((row1, Hit::AiDashWidget(i)));
                    let chk = if wdef.enabled { "[✓]" } else { "[ ]" };
                    let kind_tag = format!(" {} ", wdef.kind.to_uppercase());
                    let width_tag = format!(" {} ", if wdef.width.eq_ignore_ascii_case("full") { "FULL" } else { "HALF" });
                    let kcol = match wdef.kind.to_ascii_lowercase().as_str() {
                        "tile" | "kpi" => t.good,
                        "table" => t.warn,
                        _ => t.accent,
                    };
                    let mut wx = put(b, x + 1, y, 4, chk, t.s(if wdef.enabled { t.good } else { t.faint }));
                    wx = put(b, wx + 1, y, 9, &kind_tag, t.bold(t.bg).bg(kcol));
                    wx = put(b, wx + 1, y, 8, &width_tag, t.s(t.dim).bg(t.panel));
                    put(b, wx + 2, y, right.saturating_sub(wx + 2), &util::fit(&wdef.title, right.saturating_sub(wx + 2) as usize), t.bold(if wdef.enabled { t.text } else { t.faint }));
                    put(b, x + 5, y + 1, inner_w.saturating_sub(5), &util::fit(&wdef.goal, inner_w.saturating_sub(5) as usize), t.s(t.dim));
                    y += 3;
                }
            }
            if st.phase == AiDashPhase::EditingWidget {
                let ey = r.bottom() - 6;
                put(b, x, ey, inner_w, "Edit selected widget (Tab switch field · Enter save · Esc cancel):", t.s(t.accent));
                let lw = 7u16;
                let fw = inner_w.saturating_sub(lw + 1);
                for (fi, (lbl, inp)) in [("Title:", &st.edit_title), ("Goal:", &st.edit_goal)].iter().enumerate() {
                    let row_y = ey + 1 + fi as u16;
                    let active = st.edit_field == fi;
                    put(b, x, row_y, lw, lbl, if active { t.bold(t.accent) } else { t.s(t.dim) });
                    let fr = Rect { x: x + lw + 1, y: row_y, width: fw, height: 1 };
                    fill(b, fr, if active { t.panel } else { t.raised });
                    put(b, fr.x, fr.y, fr.width, &util::fit(&inp.text, fr.width as usize), t.s(t.text));
                    if active {
                        caret = Some((fr.x + (width(&inp.text[..inp.cur]) as u16).min(fr.width.saturating_sub(1)), fr.y));
                    }
                }
            } else if st.phase == AiDashPhase::Revising {
                let ry = r.bottom() - 5;
                put(b, x, ry, inner_w, "Tweak blueprint (Enter to revise · Esc to cancel):", t.s(t.accent));
                let fr = Rect { x, y: ry + 1, width: inner_w, height: 1 };
                fill(b, fr, t.panel);
                put(b, fr.x, fr.y, fr.width, &util::fit(&st.revise.text, fr.width as usize), t.s(t.text));
                caret = Some((fr.x + (width(&st.revise.text[..st.revise.cur]) as u16).min(fr.width.saturating_sub(1)), fr.y));
            }
            if let Some(e) = &st.error {
                put(b, x, r.bottom() - 3, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let go_lbl = " ▶ Enter · Generate SQL & Dry-Run ";
            let gx = put(b, x, r.bottom() - 2, inner_w, go_lbl, t.bold(t.bg).bg(t.good));
            app.pointer.hits.push((Rect { x, y: r.bottom() - 2, width: gx.saturating_sub(x), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            let mut bx = right;
            for (lbl, key) in [
                (" e Edit ", KeyCode::Char('e')),
                (" r Revise ", KeyCode::Char('r')),
                (" d Dates ", KeyCode::Char('d')),
                (" w Width ", KeyCode::Char('w')),
                (" v View ", KeyCode::Char('v')),
                (" Space Toggle ", KeyCode::Char(' ')),
            ] {
                let bw = width(lbl) as u16;
                if bx >= gx + 2 + bw {
                    let px = put_right(b, gx + 2, bx, r.bottom() - 2, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: px, y: r.bottom() - 2, width: bw, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
                    bx = px.saturating_sub(1);
                }
            }
        }
        AiDashPhase::Generating => {
            let brand = super::logos::brand_color(Some(prov), t);
            let total_w = st.progress.len().max(1);
            let done_w = st.progress.iter().filter(|w| w.done).count();
            let est_bytes: u64 = st.progress.iter().filter_map(|w| w.bytes).sum();
            let elapsed = st.since.map_or(0.0, |s| s.elapsed().as_secs_f64());

            // Overall progress bar row: [██████░░░░░░] 3/5 verified · 12.4 MB · 8.1s
            let bar_w = 14usize;
            let filled = (done_w * bar_w) / total_w;
            let bar_fill = "█".repeat(filled);
            let bar_rest = "░".repeat(bar_w - filled);
            let bytes_s = if est_bytes > 0 { format!(" · {}", util::bytes(est_bytes)) } else { String::new() };
            let summary = format!(" {done_w}/{total_w} verified{bytes_s} · {elapsed:.1}s");
            runs(
                b,
                x,
                r.y + 3,
                right,
                &[
                    ("[", t.s(t.dim)),
                    (&bar_fill, t.s(t.good)),
                    (&bar_rest, t.s(t.border)),
                    ("]", t.s(t.dim)),
                    (&summary, t.bold(t.text)),
                ],
            );

            // Per-widget live status rows + streaming SQL / thinking preview under active widget.
            let mut y = r.y + 5;
            let max_y = r.bottom().saturating_sub(3);
            for wp in &st.progress {
                if y >= max_y {
                    break;
                }
                let active = !wp.done && wp.step != "queued";
                let (icon, col) = if wp.done && !wp.failed {
                    ("✓", t.good)
                } else if wp.failed {
                    ("!", t.warn)
                } else if wp.step == "queued" {
                    ("·", t.faint)
                } else {
                    (spin(), brand)
                };
                let mut right_parts = vec![];
                if let Some(ms) = wp.took_ms {
                    right_parts.push(format!("{:.1}s", ms as f64 / 1000.0));
                } else if let Some(s) = wp.started {
                    right_parts.push(format!("{:.1}s", s.elapsed().as_secs_f64()));
                }
                if let Some(bytes) = wp.bytes {
                    right_parts.push(util::bytes(bytes));
                }
                let right_s = right_parts.join(" · ");
                let rx = if right_s.is_empty() { right } else { put_right(b, x + 22, right, y, &right_s, t.s(t.dim)).saturating_sub(2) };
                let mut wx = put(b, x, y, 2, icon, t.bold(col));
                wx = put(b, wx + 1, y, rx.saturating_sub(wx + 1), &wp.title, if active { t.bold(t.text) } else { t.s(t.text) });
                let attempt_s = if wp.attempt > 1 && !wp.done { format!(" (attempt {})", wp.attempt) } else { String::new() };
                let step_lbl = format!("{}{attempt_s}", wp.step);
                put(b, wx + 2, y, rx.saturating_sub(wx + 2), &step_lbl, t.s(col));
                y += 1;

                // Show live 1–2 line SQL or thinking preview directly under the active widget.
                if active && y < max_y {
                    let sql_preview = crate::ai::partial_sql(&wp.draft);
                    if !sql_preview.is_empty() {
                        let lines: Vec<&str> = sql_preview.lines().filter(|l| !l.trim().is_empty()).collect();
                        let take = (max_y - y).min(2) as usize;
                        let skip = lines.len().saturating_sub(take);
                        for (li, line) in lines.into_iter().skip(skip).enumerate() {
                            if y >= max_y {
                                break;
                            }
                            let trimmed = util::fit(line, inner_w.saturating_sub(4) as usize);
                            put(b, x + 2, y, 1, "│", t.s(t.border));
                            let end_x = put(b, x + 4, y, inner_w.saturating_sub(5), &trimmed, t.s(t.dim));
                            if li + 1 == take && end_x < right {
                                put(b, end_x, y, 1, "▍", t.bold(brand));
                            }
                            y += 1;
                        }
                    } else if !st.thinking.is_empty() {
                        let last_th = st.thinking.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                        if !last_th.is_empty() {
                            put(b, x + 2, y, 1, "│", t.s(t.border));
                            let snippet = format!("◈ {}", util::fit(last_th, inner_w.saturating_sub(8) as usize));
                            put(b, x + 4, y, inner_w.saturating_sub(5), &snippet, t.s(t.dim).add_modifier(Modifier::ITALIC));
                            y += 1;
                        }
                    }
                }
            }

            let cancel_lbl = " Esc Cancel ";
            let cw = width(cancel_lbl) as u16;
            let cx = put_right(b, x + 20, right, r.bottom() - 2, cancel_lbl, t.s(t.text).bg(t.panel));
            app.pointer.hits.push((Rect { x: cx, y: r.bottom() - 2, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            put(b, x, r.bottom() - 2, cx.saturating_sub(x + 2), "Every widget is verified with a $0 BigQuery dry-run before opening", t.s(t.faint));
        }
    }
    caret
}

// ---- Two-Pane AI Connection Studio (Logos, No AI, Model & Effort) ------

fn brand_meta(p: Option<crate::ai::Provider>, t: &Theme) -> (&'static str, &'static str, Color) {
    use crate::ai::Provider;
    let col = super::logos::brand_color(p, t);
    match p {
        None => ("No AI (Off)", "100% manual BigQuery · zero AI calls or probes", col),
        Some(Provider::Ollama) => ("Ollama (Local)", "Runs locally · zero schemas or SQL leave localhost", col),
        Some(Provider::ClaudeCli) => ("Claude · Claude Code", "Uses your Claude Pro/Max login via `claude` CLI", col),
        Some(Provider::CodexCli) => ("OpenAI Codex", "Uses your ChatGPT Plus/Pro login via `codex` CLI", col),
        Some(Provider::Antigravity) => ("Google Antigravity", "Uses your Google account via `agy` CLI (Neon, Helium, Carbon)", col),
        Some(Provider::Anthropic) => ("Anthropic API", "Direct HTTPS to api.anthropic.com (ANTHROPIC_API_KEY)", col),
        Some(Provider::OpenAi) => ("OpenAI-Compatible API", "OpenAI API, LM Studio, llama.cpp, vLLM, or OpenRouter", col),
    }
}

pub fn draw_ai_setup(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, st: &mut crate::app::ai_dash::AiSetupState) -> Option<(u16, u16)> {
    use crate::ai::{ALL_EFFORTS, ALL_PROVIDERS, Provider, ProviderStatus};
    use crate::app::ai_dash::{AiSetupFocus, AiTestState};

    let w = area.width.saturating_sub(6).clamp(76, 124);
    let h = 30u16.min(area.height.saturating_sub(2));
    if w < 56 || h < 16 {
        return None;
    }
    let r = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    let (x, right) = (r.x + 2, r.right() - 2);
    put(b, x, r.y + 1, right.saturating_sub(x), "✦ AI Provider, Model & Effort", t.bold(t.text));
    let sel_status = st.status_for(&app.ai.detected);
    let needs_login = sel_status == Some(ProviderStatus::NeedsLogin);
    let (apply_lbl, apply_bg) = if needs_login {
        (" → Enter · Sign in ", t.warn)
    } else if st.provider().is_none() {
        (" ✓ Enter · Turn AI Off ", t.good)
    } else {
        (" ✓ Enter · Apply & Verify ", t.good)
    };
    let ax = put_right(b, x + 26, right, r.y + 1, apply_lbl, t.bold(t.bg).bg(apply_bg));
    app.pointer.hits.push((Rect { x: ax, y: r.y + 1, width: right.saturating_sub(ax), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));

    // Two-pane layout: left provider rail, right pixel logo + model + effort controls.
    let inner = Rect { x, y: r.y + 3, width: right.saturating_sub(x), height: h.saturating_sub(6) };
    let lw = (inner.width * 36 / 100).clamp(28, 38);
    let left = Rect { width: lw, ..inner };
    let rp = Rect { x: inner.x + lw + 2, width: inner.width.saturating_sub(lw + 2), ..inner };

    // Left rail: No AI (index 0) + 6 Providers (index 1..=6).
    let active_enabled = app.cfg.ai.enabled;
    let active_prov = app.ai.client.provider();
    let probing = app.ai.detected.is_empty();
    put(b, left.x, left.y, left.width, "PROVIDERS", t.bold(if st.focus == AiSetupFocus::Providers { t.accent } else { t.dim }));

    let total_rows = 1 + ALL_PROVIDERS.len();
    for idx in 0..total_rows {
        let y = left.y + 2 + idx as u16 * 2;
        if y >= left.bottom() {
            break;
        }
        let selected = st.sel == idx;
        let row_r = Rect { x: left.x, y, width: left.width, height: 1 };
        if selected {
            fill(b, row_r, t.sel);
        }
        app.pointer.hits.push((row_r, Hit::AiSetupProvider(idx)));

        let prov = idx.checked_sub(1).and_then(|i| ALL_PROVIDERS.get(i).copied());
        let is_active = match prov {
            None => !active_enabled,
            Some(p) => active_enabled && p == active_prov,
        };
        let det = prov.and_then(|p| app.ai.detected.iter().find(|d| d.provider == p));
        let brand_col = super::logos::brand_color(prov, t);
        let icon = prov.map_or("⊘", Provider::icon);
        let name = match prov {
            None => "No AI (Off)",
            Some(Provider::Ollama) => "Ollama (Local)",
            Some(Provider::ClaudeCli) => "Claude Code",
            Some(Provider::CodexCli) => "OpenAI Codex",
            Some(Provider::Antigravity) => "Antigravity (agy)",
            Some(Provider::Anthropic) => "Anthropic API",
            Some(Provider::OpenAi) => "OpenAI-Compatible",
        };
        let tag = match (prov, det) {
            (None, _) if is_active => ("● active", t.good),
            (None, _) => ("off", t.faint),
            (_, None) if probing => ("…", t.faint),
            (_, Some(d)) if d.status == ProviderStatus::NeedsLogin => ("! login", t.warn),
            (_, Some(d)) if d.status == ProviderStatus::Ready && is_active => ("● active", t.good),
            (_, Some(d)) if d.status == ProviderStatus::Ready => ("✓", t.good),
            (_, _) if is_active => ("● setup", t.warn),
            _ => ("·", t.faint),
        };
        let rx = put_right(b, left.x + 12, left.right().saturating_sub(1), y, tag.0, t.s(tag.1));
        put(b, left.x + 1, y, 2, icon, t.bold(brand_col));
        put(b, left.x + 4, y, rx.saturating_sub(left.x + 5), name, if selected { t.bold(t.text) } else { t.s(t.text) });
    }

    // Right pane: High-res pixel logo + truthful auth/test controls + Model & Effort selectors.
    fill(b, rp, t.panel);
    let sel_prov = st.provider();
    let (title_str, subtitle, brand_col) = brand_meta(sel_prov, t);
    for px in rp.x..rp.right() {
        put(b, px, rp.y, 1, "▔", t.s(brand_col).bg(t.panel));
    }
    let rx0 = rp.x + 2;
    let rw = rp.width.saturating_sub(4);
    let logo_r = Rect { x: rx0, y: rp.y + 1, width: super::logos::LOGO_W.min(rw), height: super::logos::LOGO_H.min(rp.height.saturating_sub(2)) };
    super::logos::draw(b, logo_r, sel_prov, t.panel, t);

    let tx = rx0 + super::logos::LOGO_W + 3;
    let tw = rp.right().saturating_sub(tx + 2);
    put(b, tx, rp.y + 2, tw, title_str, t.bold(t.text));
    for (i, l) in wrap(subtitle, tw as usize).iter().take(2).enumerate() {
        put(b, tx, rp.y + 4 + i as u16, tw, l, t.s(t.dim));
    }

    let mut caret = None;
    let mut y = rp.y + super::logos::LOGO_H + 2;
    if let Some(p) = sel_prov {
        // Truthful live auth status badge + actionable Sign in / Test buttons beside the logo.
        let det = app.ai.detected.iter().find(|d| d.provider == p);
        let (badge, bcol, status_txt) = match det {
            Some(d) => match d.status {
                ProviderStatus::Ready => ("✓ Ready", t.good, d.detail.clone()),
                ProviderStatus::NeedsLogin => ("! Sign in", t.warn, d.detail.clone()),
                ProviderStatus::Unavailable => ("✗ Setup", t.bad, d.detail.clone()),
            },
            None => (spin(), t.accent, "Checking CLI sign-in & credentials…".into()),
        };
        let bx = put(b, tx, rp.y + 6, 12, badge, t.bold(bcol));
        put(b, bx + 1, rp.y + 6, rp.right().saturating_sub(bx + 3), &util::fit(&status_txt, tw.saturating_sub(11) as usize), t.s(t.dim));

        // Action pills right below status: `Sign in` (for CLIs needing login) and `Test connection`.
        let mut act_x = tx;
        if needs_login
            && let Some(cmd) = p.login_cmd()
        {
            let lbl = format!(" s  Sign in ({}) ", cmd.join(" "));
            let lw = width(&lbl) as u16;
            if act_x + lw <= rp.right() - 2 {
                put(b, act_x, rp.y + 8, lw, &lbl, t.bold(t.bg).bg(t.warn));
                app.pointer.hits.push((Rect { x: act_x, y: rp.y + 8, width: lw, height: 1 }, Hit::AiSetupSignIn));
            }
        } else if det.is_some_and(|d| d.status == ProviderStatus::Ready) {
            let tlbl = match &st.test_state {
                AiTestState::Running(_, t0) => format!(" {} Testing {:.1}s ", spin(), t0.elapsed().as_secs_f64()),
                _ => " ▷ t  Test connection ".into(),
            };
            let tw_btn = width(&tlbl) as u16;
            if act_x + tw_btn <= rp.right() - 2 {
                let tst = match &st.test_state {
                    AiTestState::Running(..) => t.bold(t.accent).bg(t.raised),
                    _ => t.bold(t.text).bg(t.raised),
                };
                put(b, act_x, rp.y + 8, tw_btn, &tlbl, tst);
                app.pointer.hits.push((Rect { x: act_x, y: rp.y + 8, width: tw_btn, height: 1 }, Hit::AiSetupTest));
                act_x += tw_btn + 2;
            }
            if p.login_cmd().is_some() {
                let rlbl = " s  Re-auth ";
                let rw_btn = width(rlbl) as u16;
                if act_x + rw_btn <= rp.right() - 2 {
                    put(b, act_x, rp.y + 8, rw_btn, rlbl, t.s(t.dim).bg(t.raised));
                    app.pointer.hits.push((Rect { x: act_x, y: rp.y + 8, width: rw_btn, height: 1 }, Hit::AiSetupSignIn));
                }
            }
        }

        // Live test result banner (between logo and model selector).
        match &st.test_state {
            AiTestState::Ok(msg) => {
                put(b, rx0, y, rw, &util::fit(&format!("✓ {msg}"), rw as usize), t.bold(t.good));
                y += 2;
            }
            AiTestState::Err(msg) => {
                put(b, rx0, y, rw, &util::fit(&format!("✗ {msg}"), rw as usize), t.bold(t.bad));
                y += 2;
            }
            AiTestState::Running(_, t0) => {
                let m = format!("{} Running live end-to-end check on {} ({:.1}s)…", spin(), p.badge(), t0.elapsed().as_secs_f64());
                put(b, rx0, y, rw, &util::fit(&m, rw as usize), t.s(t.accent2));
                y += 2;
            }
            AiTestState::Idle => {}
        }

        // Model selector section
        let m_focus = st.focus == AiSetupFocus::Model || st.editing_model;
        let m_hdr = if st.editing_model { "▌ MODEL  (type custom model · Enter apply · Esc back)" } else { "MODEL  (←/→ or click · / custom)" };
        put(b, rx0, y, rw, m_hdr, t.bold(if m_focus { t.accent } else { t.dim }));
        y += 1;
        if st.editing_model {
            let fr = Rect { x: rx0, y, width: rw, height: 1 };
            fill(b, fr, t.raised);
            put(b, fr.x, fr.y, fr.width, &util::fit(&st.custom_model.text, fr.width as usize), t.s(t.text));
            caret = Some((fr.x + (width(&st.custom_model.text[..st.custom_model.cur]) as u16).min(fr.width.saturating_sub(1)), fr.y));
            y += 3;
        } else {
            let models = st.models_for(&app.ai.detected, &app.ai.models, active_prov);
            let mut mx = rx0;
            let mut mrow = 0u16;
            for (i, m) in models.iter().take(8).enumerate() {
                let lbl = format!(" {m} ");
                let pw = width(&lbl) as u16;
                if mx + pw > rx0 + rw && mx > rx0 {
                    mx = rx0;
                    mrow += 1;
                    if mrow >= 2 {
                        break;
                    }
                }
                let on = i == st.model_idx;
                let pst = if on { t.bold(t.bg).bg(brand_col) } else { t.s(t.text).bg(t.raised) };
                put(b, mx, y + mrow, pw.min(rx0 + rw - mx), &lbl, pst);
                app.pointer.hits.push((Rect { x: mx, y: y + mrow, width: pw.min(rx0 + rw - mx), height: 1 }, Hit::AiSetupModel(i)));
                mx += pw + 1;
            }
            y += 3;
        }

        // Reasoning Effort selector section
        if y + 3 < rp.bottom() {
            let e_focus = st.focus == AiSetupFocus::Effort;
            put(b, rx0, y, rw, "REASONING EFFORT  (1-4 or click)", t.bold(if e_focus { t.accent } else { t.dim }));
            y += 1;
            let mut ex = rx0;
            for (i, eff) in ALL_EFFORTS.iter().enumerate() {
                let lbl = format!(" {} {} ", i + 1, eff.label());
                let pw = width(&lbl) as u16;
                let on = i == st.effort_idx;
                let est = if on { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
                put(b, ex, y, pw.min(rx0 + rw - ex), &lbl, est);
                app.pointer.hits.push((Rect { x: ex, y, width: pw.min(rx0 + rw - ex), height: 1 }, Hit::AiSetupEffort(i)));
                ex += pw + 1;
            }
            y += 1;
            let eff_note = match st.effort() {
                crate::ai::Effort::Low => "Fastest answers, minimal thinking — great for quick SQL",
                crate::ai::Effort::Medium => "Balanced speed and reasoning quality (recommended)",
                crate::ai::Effort::High => "Deep reasoning for multi-CTE SQL & multi-widget dashboards",
                crate::ai::Effort::Max => "Maximum thinking budget for the hardest analytical problems",
            };
            put(b, rx0, y, rw, &util::fit(eff_note, rw as usize), t.s(t.faint));
            y += 2;
        }

        // Ghost text note / toggle
        if y < rp.bottom() {
            if p.supports_ghost() {
                let g_lbl = format!("{} Inline ghost text autocomplete (g)", if st.ghost { "[✓]" } else { "[ ]" });
                let gw = width(&g_lbl) as u16;
                put(b, rx0, y, rw, &g_lbl, t.s(if st.ghost { t.good } else { t.dim }));
                app.pointer.hits.push((Rect { x: rx0, y, width: gw.min(rw), height: 1 }, Hit::AiSetupGhost));
            } else {
                put(b, rx0, y, rw, "Privacy: schemas & prompt only (never query result rows)", t.s(t.faint));
            }
        }
    } else {
        put(b, tx, rp.y + 6, tw, "● AI is completely disabled", t.bold(t.text));
        for line in [
            "• Zero network requests, zero CLI spawns, zero ghost text",
            "• BigQuery SQL, slicing, charts, exports & boards stay 100% ready",
            "• Click ⊘ No AI in the bottom bar anytime to reconnect",
        ] {
            if y < rp.bottom() {
                put(b, rx0, y, rw, &util::fit(line, rw as usize), t.s(t.dim));
                y += 1;
            }
        }
    }

    let foot = "↑↓ provider   ←→ model/effort   s sign in   t test   1-4 effort   / custom   Enter apply/sign in   Esc close";
    put(b, x, r.bottom() - 2, right.saturating_sub(x), &util::fit(foot, right.saturating_sub(x) as usize), t.s(t.dim));
    caret
}
