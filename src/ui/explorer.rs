use super::*;
use crate::bq::types::TableInfo;

pub fn draw(b: &mut Buffer, r: Rect, app: &mut App) {
    let t = app.theme.clone();
    let focused = app.focus == Focus::Explorer && app.overlay.is_none();
    fill(b, r, t.panel);
    app.hits.push((r, Hit::ExplorerPane));
    let x = title(b, r, &t, "EXPLORER", focused);
    if !app.explorer.loading.is_empty() {
        put(b, x - 1, r.y, 1, spin(), t.s(t.accent));
    }
    let mut y = r.y + 1;
    let e = &app.explorer;
    if e.filtering || !e.filter.is_empty() {
        let bar = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
        fill(b, bar, t.raised);
        let cur = if e.filtering { "▏" } else { "" };
        let end = runs(b, bar.x, y, bar.right(), &[(" / ", t.s(t.accent)), (&e.filter, t.s(t.text)), (cur, t.s(t.accent))]);
        if !e.filtering || end + 6 < bar.right() {
            put_right(b, end, bar.right() - 1, y, &e.nodes.len().to_string(), t.s(t.faint));
        }
        y += 1;
    }
    let info = match e.nodes.get(e.sel) {
        Some(Node::Table(tr, ..)) => app.cat.infos.get(&app.cat.concrete(tr)).cloned(),
        _ => None,
    };
    let peek = if focused && r.height > 24 { 13 } else { 0 };
    let h = (r.bottom() - y).saturating_sub(peek) as usize;
    let e = &mut app.explorer;
    e.page = h.max(1);
    e.top = e.top.clamp((e.sel + 1).saturating_sub(h), e.sel);
    if e.nodes.len() <= h {
        e.top = 0;
    }
    let flat = !e.filter.is_empty();
    for (row, i) in (e.top..e.nodes.len().min(e.top + h)).enumerate() {
        let yy = y + row as u16;
        let line = Rect { x: r.x, y: yy, width: r.width, height: 1 };
        let sel = i == e.sel;
        if sel {
            fill(b, line, if focused { t.sel } else { t.line });
        }
        app.hits.push((line, Hit::Explorer(i)));
        let right = r.right() - 1;
        let arrow = |open: bool| if open { "▾ " } else { "▸ " };
        match &e.nodes[i] {
            Node::Project(p) => {
                let cur = *p == app.project;
                let st = if cur { t.bold(t.text) } else { t.s(t.dim) };
                let x = runs(b, r.x + 1, yy, right, &[(arrow(e.open.contains(p)), t.s(t.faint)), ("◆ ", t.s(if cur { t.accent } else { t.faint })), (p, st)]);
                if e.loading.contains(p) {
                    put(b, x + 1, yy, 1, spin(), t.s(t.accent));
                }
            }
            Node::Dataset(p, d) => {
                let k = format!("{p}.{d}");
                let n = app.cat.tables.get(&(p.clone(), d.clone())).map(|v| v.len().to_string()).unwrap_or_default();
                let nx = put_right(b, r.x, right, yy, &n, t.s(t.faint));
                let d = util::fit_mid(d, nx.saturating_sub(r.x + 6) as usize);
                let end = runs(b, r.x + 3, yy, nx - 1, &[(arrow(e.open.contains(&k)), t.s(t.faint)), (&d, t.s(t.text))]);
                if e.loading.contains(&k) {
                    put(b, end + 1, yy, 1, spin(), t.s(t.accent));
                } else if flat && *p != app.project {
                    put(b, end + 2, yy, nx.saturating_sub(end + 3), &util::fit(p, nx.saturating_sub(end + 3) as usize), t.s(t.faint));
                }
            }
            Node::Group(k, name, n) => {
                // "Most used" starts unfolded, so its key means closed.
                let open = e.open.contains(k) != (k == "used");
                let nx = put_right(b, r.x, right, yy, &n.to_string(), t.s(t.faint));
                runs(b, r.x + 1, yy, nx - 1, &[(arrow(open), t.s(t.faint)), (if k == "used" { "★ " } else { "◇ " }, t.s(if k == "used" { t.warn } else { t.faint })), (name, t.s(t.dim))]);
            }
            Node::Table(tr, item, flat) => {
                let (flat, kind) = (*flat, &item.kind);
                let (icon, c) = match kind.as_str() {
                    k if k.contains("VIEW") => ("◫ ", t.ty),
                    "EXTERNAL" => ("⇱ ", t.warn),
                    "MODEL" => ("✦ ", t.kw),
                    _ => ("▦ ", t.func),
                };
                let tag = if item.bytes > 0 { util::bytes(item.bytes as u64) } else { item.partition.as_deref().map(str::to_lowercase).unwrap_or_default() };
                let nx = put_right(b, r.x, right, yy, &tag, t.s(if sel { t.dim } else { t.faint }));
                let x = if !flat { r.x + 7 } else if e.filter.is_empty() { r.x + 3 } else { r.x + 1 };
                // The table comes first, so narrow panes cut the dataset instead.
                let ds = format!("  {}", tr.dataset);
                let nst = if sel { t.bold(t.text) } else { t.s(t.text) };
                runs(b, x, yy, nx.saturating_sub(1), &[(icon, t.s(c)), (&util::fit_mid(&tr.table, nx.saturating_sub(x + 3) as usize), nst), (if flat { &ds } else { "" }, t.s(if sel { t.dim } else { t.faint }))]);
            }
            Node::Note(m) => _ = put(b, r.x + 5, yy, r.width.saturating_sub(6), &util::fit(m, r.width as usize - 6), t.s(t.faint)),
        }
    }
    scrollbar(b, Rect { y, height: h as u16, ..r }, &t, e.top, e.nodes.len());
    if e.nodes.len() > h {
        app.hits.push((Rect { x: r.right() - 1, y, width: 1, height: h as u16 }, Hit::Bar(Pane::Explorer)));
    }
    let e = &app.explorer;
    if e.nodes.is_empty() && flat {
        put(b, r.x + 2, y, r.width - 2, "Nothing matches", t.s(t.dim));
    }
    if peek > 0 {
        let p = Rect { y: r.bottom() - peek, height: peek, ..r };
        for x in p.x + 1..p.right() - 1 {
            put(b, x, p.y, 1, "─", t.s(t.border));
        }
        if let Some(i) = info {
            quick_look(b, Rect { x: p.x + 2, y: p.y + 1, width: p.width - 3, height: peek - 1 }, &t, &i);
        } else if let Some(Node::Dataset(pr, d)) = app.explorer.nodes.get(app.explorer.sel) {
            // Names too long for the tree are readable in full here.
            let w = p.width.saturating_sub(4) as usize;
            let mut yy = p.y + 1;
            let mut line = |s: &str, st: Style| {
                for part in s.chars().collect::<Vec<_>>().chunks(w.max(1)) {
                    if yy < p.bottom() {
                        put(b, p.x + 2, yy, w as u16, &part.iter().collect::<String>(), st);
                        yy += 1;
                    }
                }
            };
            line(d, t.bold(t.text));
            line(pr, t.s(t.dim));
            if let Some(x) = app.cat.datasets.get(pr).and_then(|v| v.iter().find(|x| x.id == *d)) {
                line(&x.location, t.s(t.faint));
            }
            if let Some(n) = app.cat.tables.get(&(pr.clone(), d.clone())).map(|v| crate::catalog::fold_shards(v).len()) {
                line(&format!("{} table{}", util::count(n as u64), if n == 1 { "" } else { "s" }), t.s(t.dim));
            }
        } else {
            put(b, p.x + 2, p.y + 1, p.width - 3, "Move to a table to see its columns", t.s(t.faint));
        }
    }
}

/// Size, freshness and first columns of the table under the cursor.
pub fn quick_look(b: &mut Buffer, r: Rect, t: &Theme, i: &TableInfo) {
    let mut y = r.y;
    let stat = if i.previewable() { format!("{} rows · {}", util::short_count(i.rows), util::bytes(i.bytes)) } else { i.kind.to_lowercase().replace('_', " ") };
    let x = put(b, r.x, y, r.width, &stat, t.bold(t.text));
    put_right(b, x + 1, r.right(), y, &util::ago(i.modified), t.s(t.dim));
    y += 1;
    if let Some((c, g)) = &i.partition {
        runs(b, r.x, y, r.right(), &[("by ", t.s(t.dim)), (c, t.s(t.warn)), (" ", t.s(t.dim)), (&g.to_lowercase(), t.s(t.dim))]);
        y += 1;
    }
    let left = (r.bottom() - y) as usize;
    for (n, f) in i.fields.iter().enumerate().take(left) {
        if n + 1 == left && i.fields.len() > left {
            put(b, r.x, y, r.width, &format!("+{} more", i.fields.len() - n), t.s(t.faint));
            break;
        }
        let ty = f.type_label().to_lowercase();
        let x = put_right(b, r.x, r.right(), y, &util::fit(&ty, r.width as usize / 2), t.s(t.ty));
        put(b, r.x, y, (x - r.x).saturating_sub(1), &util::fit(&f.name, (x - r.x).saturating_sub(1) as usize), t.s(t.text));
        y += 1;
    }
}
