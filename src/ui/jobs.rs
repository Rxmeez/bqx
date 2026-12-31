use super::*;
use crate::bq::types::Job;

pub fn draw(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme;
    fill(b, r, t.panel);
    app.pointer.hits.push((r, Hit::ResultsPane));
    let focused = app.focus == Focus::Results && app.overlay.is_none();
    let usd = app.cfg.usd_per_tib;
    let zoom = app.layout.zoom;
    let mut hits = vec![];
    let TabKind::Jobs(j) = &mut app.tab().kind else { return };
    let x = title(b, r, &t, "JOBS", focused);
    let chip = |on: bool| if on { t.bold(t.bg).bg(t.accent) } else { t.s(t.dim).bg(t.raised) };
    let only = match j.only {
        JobFilter::All => " all ▾ ",
        JobFilter::Failed => " failed ▾ ",
        JobFilter::Running => " running ▾ ",
    };
    let mut cx = x;
    let mx = cx;
    cx = put(b, cx, r.y, r.right().saturating_sub(cx), " mine ", chip(!j.everyone));
    if j.everyone {
        hits.push((Rect { x: mx, y: r.y, width: cx.saturating_sub(mx), height: 1 }, Hit::PaneKey(Focus::Results, 'm')));
    }
    let ex = cx;
    cx = put(b, cx, r.y, r.right().saturating_sub(cx), " everyone ", chip(j.everyone));
    if !j.everyone {
        hits.push((Rect { x: ex, y: r.y, width: cx.saturating_sub(ex), height: 1 }, Hit::PaneKey(Focus::Results, 'm')));
    }
    cx += 1;
    let fx = cx;
    cx = put(b, cx, r.y, r.right().saturating_sub(cx), only, chip(j.only != JobFilter::All));
    hits.push((Rect { x: fx, y: r.y, width: cx.saturating_sub(fx), height: 1 }, Hit::PaneKey(Focus::Results, 'f')));
    cx += 1;
    let ox = cx;
    let bqx_lbl = if j.bqx_only { " ✦ bqx only " } else { " bqx only " };
    let bqx_st = if j.bqx_only { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
    cx = put(b, cx, r.y, r.right().saturating_sub(cx), bqx_lbl, bqx_st);
    hits.push((Rect { x: ox, y: r.y, width: cx.saturating_sub(ox), height: 1 }, Hit::PaneKey(Focus::Results, 'o')));
    cx += 1;
    if j.filtering || !j.filter.is_empty() {
        let sx = cx;
        cx = runs(b, cx, r.y, r.right(), &[(" / ", t.s(t.accent).bg(t.raised)), (&j.filter, t.s(t.text).bg(t.raised)), (if j.filtering { "▏ " } else { " " }, t.s(t.accent).bg(t.raised))]);
        hits.push((Rect { x: sx, y: r.y, width: cx.saturating_sub(sx), height: 1 }, Hit::PaneKey(Focus::Results, '/')));
        cx += 1;
    } else if r.width >= 90 {
        let sx = cx;
        cx = put(b, cx, r.y, r.right().saturating_sub(cx), " / Search ", t.s(t.faint).bg(t.raised));
        hits.push((Rect { x: sx, y: r.y, width: cx.saturating_sub(sx), height: 1 }, Hit::PaneKey(Focus::Results, '/')));
        cx += 1;
    }
    let mut x = cx;
    if j.loading {
        put(b, x, r.y, 1, spin(), t.s(t.accent));
        x += 2;
    }
    // Totals over what is listed.
    let billed: i64 = j.view.iter().map(|&i| j.jobs[i].billed).sum();
    let failed = j.view.iter().filter(|&&i| j.jobs[i].error.is_some()).count();
    let more = if j.next.is_some() { "+" } else { "" };
    let own = j.hidden();
    if own > 0 && r.width > 115 {
        let bx = x;
        x = runs(b, x, r.y, r.right(), &[(&format!("{own} by bqx hidden "), t.s(t.faint)), ("b", t.s(t.accent)), (" ", Style::new())]);
        hits.push((Rect { x: bx, y: r.y, width: x.saturating_sub(bx), height: 1 }, Hit::PaneKey(Focus::Results, 'b')));
    }
    let sum = format!("{}{more} jobs · {failed} failed · {} · {}", j.view.len(), util::bytes(billed as u64), util::usd(util::cost(billed as u64, usd)));
    put_right(b, x + 2, r.right() - 1, r.y, &sum, t.s(t.dim));

    let body = Rect { y: r.y + 2, height: r.height.saturating_sub(2), ..r };
    if let Some(e) = &j.error {
        let e = if j.everyone && e.contains("Access Denied") { format!("{e}\n\nSeeing everyone's jobs needs the bigquery.jobs.listAll permission. Press m for your own.") } else { e.clone() };
        for (n, l) in wrap(&e, body.width as usize - 4).iter().enumerate() {
            put(b, body.x + 2, body.y + 1 + n as u16, body.width - 3, l, t.s(t.bad));
        }
        app.pointer.hits.extend(hits);
        return;
    }
    let list_h = if zoom { body.height } else { (body.height * 55 / 100).max(4) };
    let list = Rect { height: list_h, ..body };
    fill(b, Rect { height: 1, ..list }, t.raised);
    let who = j.everyone && r.width > 90;
    // Columns: status, started, [user], duration, bytes, cost, query.
    let mut xs = vec![(list.x + 4, "started", 10u16)];
    let mut cx = list.x + 14;
    if who {
        xs.push((cx, "user", 18));
        cx += 19;
    }
    for (n, w) in [("duration", 9), ("billed", 10), ("cost", 8)] {
        xs.push((cx, n, w));
        cx += w + 1;
    }
    for (i, (x, n, w)) in xs.iter().enumerate() {
        if i == 0 || (who && i == 1) { put(b, *x, list.y, *w, n, t.bold(t.dim)) } else { put_right(b, *x, x + w, list.y, n, t.bold(t.dim)) };
    }
    put(b, cx + 1, list.y, 20, "query", t.bold(t.dim));
    let h = list.height.saturating_sub(1) as usize;
    j.page = h.max(1);
    j.top = j.top.max((j.sel + 1).saturating_sub(h)).min(j.sel);
    for (row, &i) in j.view.iter().skip(j.top).take(h).enumerate() {
        let job = &j.jobs[i];
        let y = list.y + 1 + row as u16;
        let n = j.top + row;
        let line = Rect { y, height: 1, ..list };
        if n == j.sel {
            fill(b, line, if focused { t.sel } else { t.line });
        }
        hits.push((line, Hit::Job(n)));
        let (icon, c) = status(job, &t);
        put(b, list.x + 2, y, 1, icon, t.s(c));
        let mut it = xs.iter();
        let mut col = || *it.next().unwrap();
        let (x, _, w) = col();
        put(b, x, y, w, &util::ago(job.created), t.s(t.dim));
        if who {
            let (x, _, w) = col();
            put(b, x, y, w, &util::fit(job.user.split('@').next().unwrap_or(""), w as usize), t.s(t.accent2));
        }
        let (x, _, w) = col();
        let slow = job.elapsed() > 60_000;
        put_right(b, x, x + w, y, &util::duration(job.elapsed()), t.s(if slow { t.warn } else { t.text }));
        let (x, _, w) = col();
        let bytes = if job.cache_hit { "cached".into() } else { util::bytes(job.billed as u64) };
        put_right(b, x, x + w, y, &bytes, t.s(if job.billed == 0 { t.faint } else { t.text }));
        let (x, _, w) = col();
        let c = util::cost(job.billed as u64, usd);
        put_right(b, x, x + w, y, &util::usd(c), t.s(if job.billed == 0 { t.faint } else { t.cost(c) }));
        let room = list.right().saturating_sub(cx + 2);
        let mut qx = cx + 1;
        let mut qroom = room;
        if job.from_bqx && qroom > 14 {
            let tag = "bqx ";
            qx = put(b, qx, y, 4, tag, t.bold(t.accent2));
            qroom = qroom.saturating_sub(4);
        }
        let q = if job.sql.is_empty() { job.kind.to_lowercase() } else { util::one_line(crate::sql::skip_comments(&job.sql), qroom as usize) };
        let toks = crate::sql::lex(&q);
        sql_line(b, qx, y, qroom, &t, &q, &toks, 0, q.len(), 0);
    }
    scrollbar(b, Rect { y: list.y + 1, height: h as u16, ..list }, &t, j.top, j.view.len());
    if j.view.is_empty() && !j.loading {
        put(b, list.x + 4, list.y + 2, 40, "No jobs here", t.s(t.dim));
    }
    if !zoom && let Some(cur) = j.current() {
        let d = Rect { y: list.bottom(), height: body.bottom() - list.bottom(), ..body };
        for x in d.x + 1..d.right() - 1 {
            put(b, x, d.y, 1, "─", t.s(t.border));
        }
        let full = j.detail.as_ref().filter(|x| x.id == cur.id).unwrap_or(cur);
        let inner = Rect { x: d.x + 2, y: d.y + 1, width: d.width.saturating_sub(3), height: d.height.saturating_sub(1) };
        let mut y = inner.y;
        if let Some(e) = &full.error {
            for l in wrap(e, inner.width as usize - 2).iter().take(3) {
                put(b, inner.x, y, inner.width, &format!("✗ {l}"), t.s(t.bad));
                y += 1;
            }
        }
        let area = Rect { y, height: inner.bottom().saturating_sub(y), ..inner };
        // Query on the left and its plan on the right when there is room.
        if area.width > 110 {
            let half = area.width / 2;
            sql_block(b, Rect { width: half - 2, ..area }, &t, &crate::sql::readable(&full.sql, half as usize - 2), j.scroll);
            grid::plan(b, Rect { x: area.x + half, width: area.width - half, ..area }, &t, full, usd, j.scroll);
        } else {
            sql_block(b, area, &t, &crate::sql::readable(&full.sql, area.width as usize), j.scroll);
        }
    }
    app.pointer.hits.extend(hits);
}

fn status(j: &Job, t: &Theme) -> (&'static str, Color) {
    if j.running() {
        (spin(), t.warn)
    } else if j.error.is_some() {
        ("✗", t.bad)
    } else {
        ("✓", t.good)
    }
}
