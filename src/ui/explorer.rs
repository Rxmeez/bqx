use super::*;
use crate::bq::types::TableInfo;

/// The explorer over the page: the tree with room for full names, and what
/// is under the cursor beside it.
pub fn float(b: &mut Buffer, body: Rect, app: &mut App) {
    let t = app.theme;
    app.pointer.hits.push((body, Hit::Outside));
    let w = body.width.saturating_sub(if body.width < 90 { 2 } else { 8 }).min(150);
    let h = body.height.saturating_sub(if body.height < 30 { 1 } else { 4 });
    let r = Rect { x: body.x + (body.width - w) / 2, y: body.y + (body.height - h) / 2, width: w, height: h };
    // A dark rim and a bright edge set it apart from the page.
    let rim = Rect { x: r.x - 1, y: r.y, width: r.width + 2, height: r.height + 1 }.intersection(body);
    fill(b, rim, t.bg);
    for x in rim.x..rim.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent).bg(t.bg));
    }
    let r = Rect { y: r.y + 1, height: r.height - 1, ..r };
    fill(b, r, t.panel);
    if w < 76 {
        return draw(b, r, app, true);
    }
    let lw = (w * 11 / 20).min(84);
    draw(b, Rect { width: lw, ..r }, app, false);
    let side = Rect { x: r.x + lw, width: w - lw, ..r };
    fill(b, side, t.raised);
    app.pointer.hits.push((side, Hit::ExplorerPane));
    detail(b, Rect { x: side.x + 2, y: side.y + 1, width: side.width.saturating_sub(4), height: side.height.saturating_sub(2) }, &t, app);
}

/// Everything known about the row under the cursor, and what to do with it.
fn detail(b: &mut Buffer, r: Rect, t: &Theme, app: &mut App) {
    let e = &app.explorer;
    let Some(node) = e.nodes.get(e.sel).cloned() else {
        // Names are only known for projects that were opened once.
        let mut seen = std::collections::HashSet::new();
        let rest: Vec<&String> = app.cat.projects.iter().chain(&app.cfg.extra_projects).filter(|p| !app.cat.datasets.contains_key(*p) && seen.insert(*p)).collect();
        if !e.filter.is_empty() && !rest.is_empty() {
            put(b, r.x, r.y, r.width, "Not searched, as they were never opened:", t.s(t.dim));
            for (i, p) in rest.iter().enumerate().take(r.height.saturating_sub(2) as usize) {
                put(b, r.x, r.y + 1 + i as u16, r.width, p, t.s(t.text));
            }
        }
        return;
    };
    let mut y = r.y;
    let name = |b: &mut Buffer, y: &mut u16, s: &str, st: Style| {
        for part in s.chars().collect::<Vec<_>>().chunks(r.width.max(1) as usize).take(3) {
            put(b, r.x, *y, r.width, &part.iter().collect::<String>(), st);
            *y += 1;
        }
    };
    let foot = r.bottom().saturating_sub(1);
    let plural = |n: usize, w: &str| format!("{} {w}{}", util::count(n as u64), if n == 1 { "" } else { "s" });
    let acts: &[(&str, &str)] = match &node {
        Node::Table(tr, item, _) => {
            name(b, &mut y, &tr.table, t.bold(t.text));
            name(b, &mut y, &format!("{}.{}", tr.project, tr.dataset), t.s(t.dim));
            y += 1;
            match app.cat.infos.get(&app.cat.concrete(tr)) {
                Some(i) => quick_look(b, Rect { y, height: foot.saturating_sub(y + 1), ..r }, t, i),
                None => _ = put(b, r.x, y, r.width, &item.kind.to_lowercase().replace('_', " "), t.s(t.faint)),
            }
            &[("Enter", "open"), ("s", "query"), ("p", "preview"), ("t", "insert")]
        }
        Node::Dataset(p, d) => {
            name(b, &mut y, d, t.bold(t.text));
            name(b, &mut y, p, t.s(t.dim));
            if let Some(x) = app.cat.datasets.get(p).and_then(|v| v.iter().find(|x| x.id == *d)) {
                name(b, &mut y, &x.location, t.s(t.faint));
            }
            y += 1;
            if let Some(v) = app.cat.tables.get(&(p.clone(), d.clone())) {
                let ts = crate::catalog::fold_shards(v);
                let size: i64 = v.iter().map(|x| x.bytes.max(0)).sum();
                let s = if size > 0 { format!("{} · {}", plural(ts.len(), "table"), util::bytes(size as u64)) } else { plural(ts.len(), "table") };
                put(b, r.x, y, r.width, &s, t.s(t.text));
                y += 1;
                for x in ts.iter().take(foot.saturating_sub(y + 1) as usize) {
                    let tag = if x.bytes > 0 { util::bytes(x.bytes as u64) } else { String::new() };
                    let e = put_right(b, r.x, r.right(), y, &tag, t.s(t.faint));
                    let w = e.saturating_sub(r.x + 1);
                    put(b, r.x, y, w, &util::fit_mid(&x.id, w as usize), t.s(t.dim));
                    y += 1;
                }
            }
            &[("Enter", "open or close"), ("y", "copy name"), ("u", "use project")]
        }
        Node::Project(p) => {
            name(b, &mut y, p, t.bold(t.text));
            if *p == app.project {
                name(b, &mut y, "current project", t.s(t.accent));
            }
            if let Some(v) = app.cat.datasets.get(p) {
                name(b, &mut y, &plural(v.len(), "dataset"), t.s(t.dim));
                y += 1;
                let room = foot.saturating_sub(y + 1) as usize;
                for (n, x) in v.iter().enumerate().take(room) {
                    if n + 1 == room && v.len() > room {
                        put(b, r.x, y, r.width, &format!("+{} more", v.len() - n), t.s(t.faint));
                        break;
                    }
                    let tag = app.cat.tables.get(&(p.clone(), x.id.clone())).map_or(x.location.clone(), |t| plural(t.len(), "table"));
                    let e = put_right(b, r.x, r.right(), y, &tag, t.s(t.faint));
                    let w = e.saturating_sub(r.x + 1);
                    put(b, r.x, y, w, &util::fit_mid(&x.id, w as usize), t.s(t.text));
                    y += 1;
                }
            } else {
                name(b, &mut y, "Enter lists its datasets, for free", t.s(t.faint));
            }
            &[("Enter", "open or close"), ("u", "use project"), ("y", "copy name")]
        }
        Node::Group(_, n, k) => {
            name(b, &mut y, n, t.bold(t.text));
            name(b, &mut y, &plural(*k, "item"), t.s(t.dim));
            &[("Enter", "open or close")]
        }
        Node::Note(m) => {
            name(b, &mut y, m, t.s(t.dim));
            &[]
        }
    };
    let mut x = r.x;
    for (k, what) in acts {
        let w = (width(k) + width(what) + 3) as u16;
        if x + w > r.right() {
            break;
        }
        runs(b, x, foot, r.right(), &[(k, t.bold(t.accent)), (" ", Style::new()), (what, t.s(t.dim))]);
        let key = if *k == "Enter" { KeyCode::Enter } else { KeyCode::Char(k.chars().next().unwrap_or(' ')) };
        app.pointer.hits.push((Rect { x, y: foot, width: w - 2, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
        x += w;
    }
}

/// The tree. `look` adds details of the current row below it.
pub fn draw(b: &mut Buffer, r: Rect, app: &mut App, look: bool) {
    let t = app.theme;
    let focused = app.focus == Focus::Explorer && app.overlay.is_none();
    fill(b, r, t.panel);
    app.pointer.hits.push((r, Hit::ExplorerPane));
    let x = title(b, r, &t, "EXPLORER", focused);
    if !app.explorer.loading.is_empty() {
        put(b, x - 1, r.y, 1, spin(), t.s(t.accent));
    }
    let mut y = r.y + 1;
    let e = &app.explorer;
    if r.height >= 8 && r.width >= 16 {
        let bar = Rect { x: r.x + 1, y, width: r.width.saturating_sub(2), height: 1 };
        fill(b, bar, t.raised);
        if e.filtering || !e.filter.is_empty() {
            let cur = if e.filtering { "▏" } else { "" };
            let end = runs(b, bar.x, y, bar.right(), &[(" / ", t.s(t.accent)), (&e.filter, t.s(t.text)), (cur, t.s(t.accent))]);
            if !e.filtering || end + 6 < bar.right() {
                put_right(b, end, bar.right() - 1, y, &e.nodes.len().to_string(), t.s(t.faint));
            }
        } else {
            runs(b, bar.x, y, bar.right(), &[(" / ", t.s(t.accent)), ("Filter tables…", t.s(t.faint))]);
        }
        app.pointer.hits.push((bar, Hit::PaneKey(Focus::Explorer, '/')));
        y += if r.height >= 14 { 2 } else { 1 };
    }
    let info = match e.nodes.get(e.sel) {
        Some(Node::Table(tr, ..)) => app.cat.infos.get(&app.cat.concrete(tr)).cloned(),
        _ => None,
    };
    let peek = if look && focused && r.height > 24 { 13 } else { 0 };
    let h = (r.bottom() - y).saturating_sub(peek) as usize;
    let e = &mut app.explorer;
    e.page = h.max(1);
    e.top = e.top.max((e.sel + 1).saturating_sub(h)).min(e.sel);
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
        app.pointer.hits.push((line, Hit::Explorer(i)));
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
                let x = if !flat { r.x + 7 } else if e.filter.is_empty() { r.x + 3 } else { r.x + 1 };
                // The table comes first, so narrow panes cut the dataset instead,
                // and the kind of partition before either.
                let room = right.saturating_sub(x + 3) as usize;
                // Another project is what tells equal names apart; the size gives way to it.
                let other = flat && tr.project != app.project;
                let need = width(&tr.table) + if other { width(&tr.dataset) + width(&tr.project) + 5 } else { 0 };
                let tag = if (item.bytes <= 0 || other) && need + width(&tag) + 1 > room { String::new() } else { tag };
                let nx = put_right(b, r.x, right, yy, &tag, t.s(if sel { t.dim } else { t.faint }));
                let ds = if other {
                    let left = (nx.saturating_sub(x + 3) as usize).saturating_sub(width(&tr.table) + width(&tr.dataset) + 5);
                    format!("  {} · {}", tr.dataset, util::fit_mid(&tr.project, left.max(6)))
                } else {
                    let left = (nx.saturating_sub(x + 3) as usize).saturating_sub(width(&tr.table) + 3);
                    if left < 4 { String::new() } else { format!("  {}", util::fit(&tr.dataset, left)) }
                };
                let nst = if sel { t.bold(t.text) } else { t.s(t.text) };
                runs(b, x, yy, nx.saturating_sub(1), &[(icon, t.s(c)), (&util::fit_mid(&tr.table, nx.saturating_sub(x + 3) as usize), nst), (if flat { &ds } else { "" }, t.s(if sel { t.dim } else { t.faint }))]);
            }
            Node::Note(m) => _ = put(b, r.x + 5, yy, r.width.saturating_sub(6), &util::fit(m, r.width as usize - 6), t.s(t.faint)),
        }
    }
    scrollbar(b, Rect { y, height: h as u16, ..r }, &t, e.top, e.nodes.len());
    if e.nodes.len() > h {
        app.pointer.hits.push((Rect { x: r.right() - 1, y, width: 1, height: h as u16 }, Hit::Bar(Pane::Explorer)));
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
    let left = r.bottom().saturating_sub(y) as usize;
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
