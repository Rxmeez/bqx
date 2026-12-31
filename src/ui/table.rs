use super::*;
use crate::bq::types::{Field, TableInfo};

pub fn draw(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme;
    fill(b, r, t.panel);
    app.pointer.hits.push((r, Hit::ResultsPane));
    let focused = app.focus == Focus::Results && app.overlay.is_none();
    let TabKind::Table(tab) = &app.tab().kind else { return };
    let (tr, page) = (tab.r.clone(), tab.page);
    let info = app.cat.infos.get(&tr).cloned();
    let name = format!("{}.{}", tr.dataset, tr.table);
    let x = title(b, r, &t, &name, focused);
    if let Some(i) = &info {
        let s = if i.previewable() { format!("{} rows · {}", util::count(i.rows), util::bytes(i.bytes)) } else { i.kind.to_lowercase().replace('_', " ") };
        put(b, x, r.y, r.width.saturating_sub(x - r.x), &s, t.s(t.dim));
    }
    put_right(b, x, r.right() - 1, r.y, &tr.project, t.s(t.faint));
    let mut x = r.x + 2;
    for (i, (p, n)) in [(TablePage::Schema, "Schema"), (TablePage::Preview, "Preview"), (TablePage::Details, "Details"), (TablePage::Lineage, "Lineage")].into_iter().enumerate() {
        let on = p == page;
        let l = format!(" {} {n} ", i + 1);
        let st = if on { t.bold(t.bg).bg(t.accent) } else { t.s(t.dim).bg(t.raised) };
        app.pointer.hits.push((Rect { x, y: r.y + 1, width: width(&l) as u16, height: 1 }, Hit::TablePage(p)));
        x = put(b, x, r.y + 1, 20, &l, st) + 1;
    }
    // Clickable quick actions right-aligned on the tab bar.
    let mut rx = r.right().saturating_sub(1);
    let pills: &[(&str, &str, char)] = if page == TablePage::Schema {
        &[("Filter", "/", '/'), ("Copy name", "y", 'y'), ("▶ Query", "s", 's')]
    } else {
        &[("Copy name", "y", 'y'), ("▶ Query", "s", 's')]
    };
    for &(lbl, k, ch) in pills {
        let pw = (width(lbl) + width(k) + 3) as u16;
        if rx < x + pw + 2 {
            break;
        }
        let px = rx - pw;
        let bg = if ch == 's' { t.accent } else { t.raised };
        let fg = if ch == 's' { t.bold(t.bg).bg(bg) } else { t.s(t.text).bg(bg) };
        let kf = if ch == 's' { t.s(t.bg).bg(bg) } else { t.s(t.accent).bg(bg) };
        let e = put(b, px, r.y + 1, pw, &format!(" {lbl} "), fg);
        let e = put(b, e, r.y + 1, rx.saturating_sub(e), k, kf);
        put(b, e, r.y + 1, 1, " ", fg);
        app.pointer.hits.push((Rect { x: px, y: r.y + 1, width: pw, height: 1 }, Hit::PaneKey(Focus::Results, ch)));
        rx = px.saturating_sub(1);
    }
    let body = Rect { y: r.y + 3, height: r.height.saturating_sub(3), ..r };
    let TabKind::Table(tab) = &app.tab().kind else { return };
    let err = tab.error.clone();
    if page == TablePage::Preview {
        if tab.grid.is_some() {
            grid::draw(b, body, app, "FREE PREVIEW", true);
        } else {
            let m = err.unwrap_or_else(|| format!("{} loading rows", spin()));
            put(b, body.x + 2, body.y, body.width - 3, &m, t.s(t.dim));
        }
        return;
    }
    let Some(i) = info else {
        let m = err.unwrap_or_else(|| format!("{} loading schema", spin()));
        for (n, l) in wrap(&m, body.width as usize - 4).iter().enumerate() {
            put(b, body.x + 2, body.y + n as u16, body.width - 3, l, t.s(t.dim));
        }
        return;
    };
    match page {
        TablePage::Schema => schema(b, body, app, &t, &i),
        TablePage::Lineage => lineage(b, body, app, &t),
        _ => details(b, body, app, &t, &i),
    }
}

fn lineage(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme) {
    let TabKind::Table(tab) = &app.tab().kind else { return };
    if tab.lineage_loading {
        put(b, r.x + 2, r.y, r.width.saturating_sub(4), &format!("{} scanning views & last 14d jobs for lineage…", spin()), t.s(t.accent));
        return;
    }
    let Some(res) = &tab.lineage else {
        put(b, r.x + 2, r.y, r.width.saturating_sub(4), "Press 4 to load lineage", t.s(t.dim));
        return;
    };
    let lin = match res {
        Ok(l) => l,
        Err(e) => {
            put(b, r.x + 2, r.y, r.width.saturating_sub(4), &util::fit(e, r.width.saturating_sub(4) as usize), t.s(t.bad));
            return;
        }
    };
    let (x, w) = (r.x + 2, r.width.saturating_sub(4));
    let mut y = r.y;
    if !lin.upstream_tables.is_empty() && y < r.bottom() {
        put(b, x, y, w, &format!("UPSTREAM TABLES ({})", lin.upstream_tables.len()), t.bold(t.accent2));
        y += 1;
        for u in lin.upstream_tables.iter().take(6) {
            if y >= r.bottom() {
                break;
            }
            put(b, x + 2, y, w.saturating_sub(2), &util::fit(u, w.saturating_sub(2) as usize), t.s(t.text));
            y += 1;
        }
        y += 1;
    }
    if y < r.bottom() {
        put(b, x, y, w, &format!("DOWNSTREAM VIEWS IN DATASET ({})", lin.downstream_views.len()), t.bold(t.accent));
        y += 1;
        if lin.downstream_views.is_empty() && y < r.bottom() {
            put(b, x + 2, y, w.saturating_sub(2), "None found in this dataset", t.s(t.faint));
            y += 1;
        } else {
            for v in lin.downstream_views.iter().take(8) {
                if y >= r.bottom() {
                    break;
                }
                put(b, x + 2, y, w.saturating_sub(2), &util::fit(&v.table, w.saturating_sub(2) as usize), t.s(t.text));
                y += 1;
            }
        }
        y += 1;
    }
    if y < r.bottom() {
        put(b, x, y, w, &format!("FREQUENT QUERIES (LAST 14D · {})", lin.frequent_queries.len()), t.bold(t.warn));
        y += 1;
        if lin.frequent_queries.is_empty() && y < r.bottom() {
            put(b, x + 2, y, w.saturating_sub(2), "No recent jobs found referencing this table", t.s(t.faint));
        } else {
            for q in &lin.frequent_queries {
                if y >= r.bottom() {
                    break;
                }
                let line = format!("{:>3}×  {:>8}  {}", q.runs, util::bytes(q.bytes_billed), q.sample_sql);
                put(b, x + 2, y, w.saturating_sub(2), &util::fit(&line, w.saturating_sub(2) as usize), t.s(t.text));
                y += 1;
            }
        }
    }
}

fn flatten<'a>(f: &'a [Field], depth: usize, path: &str, out: &mut Vec<(usize, String, &'a Field)>) {
    for x in f {
        let p = if path.is_empty() { x.name.clone() } else { format!("{path}.{}", x.name) };
        out.push((depth, p.clone(), x));
        flatten(&x.fields, depth + 1, &p, out);
    }
}

fn schema(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, i: &TableInfo) {
    let mut rows = vec![];
    flatten(&i.fields, 0, "", &mut rows);
    let TabKind::Table(tab) = &mut app.tab().kind else { return };
    let mut r = r;
    if tab.filtering || !tab.filter.is_empty() {
        let f = tab.filter.to_lowercase();
        rows.retain(|(_, p, f2)| util::contains_ci(p, &f) || util::contains_ci(&f2.description, &f));
        let bar = Rect { x: r.x + 2, width: r.width.saturating_sub(4).min(50), height: 1, y: r.y };
        fill(b, bar, t.raised);
        runs(b, bar.x, bar.y, bar.right(), &[(" / ", t.s(t.accent)), (&tab.filter, t.s(t.text)), (if tab.filtering { "▏" } else { "" }, t.s(t.accent))]);
        r.y += 1;
        r.height = r.height.saturating_sub(1);
    }
    let nw = rows.iter().map(|(d, _, f)| d * 2 + width(&f.name)).max().unwrap_or(10).clamp(10, 44) as u16 + 2;
    let tw = rows.iter().map(|x| width(&x.2.type_label())).max().unwrap_or(8).clamp(8, 24) as u16 + 2;
    let h = r.height.saturating_sub(1) as usize;
    tab.sel = tab.sel.min(rows.len().saturating_sub(1));
    tab.top = tab.top.max((tab.sel + 1).saturating_sub(h)).min(tab.sel);
    let x0 = r.x + 2;
    fill(b, Rect { height: 1, ..r }, t.raised);
    for (x, s) in [(x0, "column"), (x0 + nw, "type"), (x0 + nw + tw, "notes")] {
        put(b, x, r.y, 20, s, t.bold(t.dim));
    }
    put_right(b, r.x, r.right() - 1, r.y, &format!("{} columns", rows.len()), t.s(t.faint));
    let mut col_hits = vec![];
    for (n, (d, path, f)) in rows.iter().enumerate().skip(tab.top).take(h) {
        let y = r.y + 1 + (n - tab.top) as u16;
        if n == tab.sel {
            fill(b, Rect { y, height: 1, ..r }, t.line);
            put(b, r.x, y, 1, "▌", t.s(t.accent));
        }
        col_hits.push((Rect { x: r.x, y, width: r.width.saturating_sub(1), height: 1 }, Hit::TableCol(n, path.clone())));
        let pad = "  ".repeat(*d);
        put(b, x0, y, nw - 1, &format!("{pad}{}", util::fit(&f.name, (nw as usize - 2).saturating_sub(pad.len()))), t.s(if *d > 0 { t.dim } else { t.text }));
        put(b, x0 + nw, y, tw - 1, &f.type_label().to_lowercase(), t.s(t.ty));
        let mut x = x0 + nw + tw;
        let mut tag = |b: &mut Buffer, s: &str, c| {
            if x + 3 < r.right() {
                x = put(b, x, y, r.right() - x - 1, s, t.s(c)) + 2;
            }
        };
        if i.primary_key.contains(path) {
            tag(b, "primary key", t.good);
        }
        if i.partition.as_ref().is_some_and(|p| p.0 == *path) {
            tag(b, "partition", t.warn);
        }
        if let Some(k) = i.clustering.iter().position(|c| c == path) {
            tag(b, &format!("cluster {}", k + 1), t.accent2);
        }
        if f.required {
            tag(b, "required", t.faint);
        }
        tag(b, &util::one_line(&f.description, 200), t.dim);
    }
    scrollbar(b, Rect { y: r.y + 1, height: h as u16, ..r }, t, tab.top, rows.len());
    app.pointer.hits.extend(col_hits);
}

fn details(b: &mut Buffer, r: Rect, app: &mut App, t: &Theme, i: &TableInfo) {
    let usd = app.cfg.usd_per_tib;
    let used = app.cat.usage.get(&i.r).copied().unwrap_or(0);
    let mut v: Vec<(&str, String)> = vec![("table", i.r.full()), ("kind", i.kind.to_lowercase().replace('_', " ")), ("location", i.location.clone())];
    if i.previewable() {
        v.push(("rows", util::count(i.rows)));
        v.push(("size", format!("{} logical{}", util::bytes(i.bytes), if i.physical_bytes > 0 { format!(", {} physical", util::bytes(i.physical_bytes)) } else { String::new() })));
        if i.long_term_bytes > 0 {
            v.push(("long term", util::bytes(i.long_term_bytes)));
        }
        v.push(("full scan", format!("{} at on-demand rates", util::usd(util::cost(i.bytes, usd)))));
    }
    if let Some((c, g)) = &i.partition {
        let n = if i.partitions > 0 { format!(", {} partitions", util::count(i.partitions)) } else { String::new() };
        v.push(("partition", format!("{c} by {}{n}{}", g.to_lowercase(), if i.require_filter { ", filter required" } else { "" })));
    }
    if !i.clustering.is_empty() {
        v.push(("cluster", i.clustering.join(", ")));
    }
    if i.streaming_rows > 0 {
        v.push(("streaming", format!("about {} rows in the buffer", util::count(i.streaming_rows))));
    }
    v.push(("created", util::local_time(i.created)));
    v.push(("modified", format!("{} ({})", util::local_time(i.modified), util::ago(i.modified))));
    if i.expires > 0 {
        v.push(("expires", util::local_time(i.expires)));
    }
    v.push(("your use", format!("{used} past queries")));
    for (k, x) in &i.labels {
        v.push(("label", format!("{k} = {x}")));
    }
    let TabKind::Table(tab) = &mut app.tab().kind else { return };
    let w = r.width.saturating_sub(16) as usize;
    let mut lines: Vec<(String, String)> = v.into_iter().map(|(k, x)| (k.to_string(), x)).collect();
    for (n, l) in wrap(&i.description, w).into_iter().filter(|_| !i.description.is_empty()).enumerate() {
        lines.push((if n == 0 { "about".into() } else { String::new() }, l));
    }
    let extra = i.view_sql.as_ref().map_or(0, |s| s.lines().count() + 2);
    tab.sel = tab.sel.min((lines.len() + extra).saturating_sub(r.height as usize));
    let mut y = r.y;
    for (k, x) in lines.iter().skip(tab.sel) {
        if y >= r.bottom() {
            return;
        }
        put(b, r.x + 2, y, 11, k, t.s(t.dim));
        put(b, r.x + 14, y, w as u16, x, t.s(t.text));
        y += 1;
    }
    if let Some(s) = &i.view_sql {
        let skip = tab.sel.saturating_sub(lines.len());
        if skip == 0 && y + 1 < r.bottom() {
            runs(b, r.x + 2, y + 1, r.right(), &[("view query  ", t.bold(t.text)), ("v opens it in a tab", t.s(t.faint))]);
            y += 2;
        }
        let area = Rect { x: r.x + 2, y, width: r.width - 3, height: r.bottom().saturating_sub(y) };
        sql_block(b, area, t, s, skip.saturating_sub(2));
    }
}
