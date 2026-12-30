//! Context-aware completion: tables after FROM, columns of the relations in
//! scope elsewhere, and predicted join conditions after ON.
use super::lexer::{Kind as Tk, Token};
use super::scope::{Cols, Ctx, Rel, Target};
use super::{dict, is_ident, quote_path};
use crate::bq::types::{Field, TableRef, Ty};
use crate::catalog::Catalog;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Column,
    Table,
    View,
    Dataset,
    Cte,
    Function,
    Keyword,
    Join,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    /// `$0` marks where the cursor lands.
    pub insert: String,
    pub kind: ItemKind,
    pub detail: String,
    score: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Completion {
    pub range: (usize, usize),
    pub items: Vec<Item>,
    /// Schemas that would improve the list; the app fetches them.
    pub needs: Vec<TableRef>,
    /// Listings worth fetching, as `(project, dataset)`; without a dataset, the
    /// datasets of the project.
    pub needs_tables: Vec<(String, String)>,
}

/// Match quality of `typed` against `name`; `None` when it does not match.
fn quality(name: &str, typed: &str) -> Option<i32> {
    if typed.is_empty() {
        return Some(0);
    }
    let (n, t) = (name.to_ascii_lowercase(), typed.to_ascii_lowercase());
    if n == t {
        return Some(130);
    }
    if n.starts_with(&t) {
        return Some(100 - (n.len() - t.len()).min(30) as i32 / 3);
    }
    if let Some(i) = n.find(&t) {
        let edge = !n.as_bytes()[i - 1].is_ascii_alphanumeric();
        return Some(if edge { 70 } else { 40 });
    }
    // Subsequence, e.g. `ctid` for `customer_transaction_id`.
    let mut it = n.bytes();
    (t.len() > 1 && t.bytes().all(|c| it.any(|x| x == c))).then_some(12)
}

fn clause(c: &Ctx, at: usize, from: usize) -> Option<usize> {
    let mut d = 0;
    for i in (from..at).rev() {
        match c.t(i) {
            ")" => d += 1,
            "(" => d -= 1,
            _ => {}
        }
        if d > 0 || c.toks[i].kind != Tk::Keyword {
            continue;
        }
        let known = [
            "SELECT", "FROM", "JOIN", "ON", "WHERE", "BY", "HAVING", "QUALIFY", "USING", "LIMIT", "INTO", "UPDATE", "SET", "TABLE", "VIEW", "MERGE", "WHEN",
            "THEN", "ELSE", "AND", "OR",
        ];
        if known.iter().any(|k| c.is(i, k)) {
            return Some(i);
        }
    }
    None
}

pub fn complete(sql: &str, toks: &[Token], pos: usize, stmt: (usize, usize), cat: &Catalog, project: &str, manual: bool) -> Option<Completion> {
    let inside = toks.iter().find(|t| t.start < pos && pos <= t.end);
    let mut quoted = None;
    if let Some(t) = inside {
        let closed = t.end - t.start > 1 && matches!(sql.as_bytes()[t.end - 1], b'\'' | b'"' | b'`');
        match t.kind {
            Tk::Comment | Tk::Param | Tk::Template => return None,
            Tk::Str if pos < t.end || !closed => return None,
            Tk::Quoted if pos < t.end || !closed => quoted = Some((t.start, closed)),
            _ => {}
        }
    }
    let ctx = Ctx::new(sql, toks, (stmt.0, stmt.1.max(pos)), project);
    let b = sql.as_bytes();
    let mut start = pos;
    match quoted {
        Some((s, _)) => start = s + 1,
        None => {
            while start > stmt.0 && (is_ident(b[start - 1]) || matches!(b[start - 1], b'.' | b'`')) {
                start -= 1;
            }
        }
    }
    let place = |start: usize| {
        let at = ctx.toks.partition_point(|t| t.start < start.min(pos) && t.end <= start);
        let block = ctx.block(at);
        let cl = clause(&ctx, at, block.start);
        let prev = if at > 0 { ctx.t(at - 1) } else { "" };
        let word = cl.map_or(String::new(), |i| ctx.t(i).to_ascii_uppercase());
        let table = match word.as_str() {
            "FROM" => prev.eq_ignore_ascii_case("FROM") || prev == ",",
            "JOIN" | "INTO" | "UPDATE" | "TABLE" | "VIEW" | "MERGE" => cl == at.checked_sub(1),
            "USING" => cl == at.checked_sub(1) && !ctx.is(at, "("),
            _ => false,
        };
        (at, block, cl, prev, word, table)
    };
    let mut found = place(start);
    if quoted.is_none() {
        // Unquoted `my-project.dataset`: a name in a table position, a
        // subtraction anywhere else.
        let mut far = start;
        while far > stmt.0 && (is_ident(b[far - 1]) || matches!(b[far - 1], b'.' | b'-' | b'`')) {
            far -= 1;
        }
        let dashed = place(far);
        if far < start && dashed.5 {
            (start, found) = (far, dashed);
        } else if inside.is_some_and(|t| t.kind == Tk::Number) {
            return None;
        }
    }
    let (at, block, cl, prev, cl_word, table_ctx) = found;
    let typed = sql[start..pos].replace('`', "");
    let mut out = Completion { range: (start, pos), ..Default::default() };
    if let Some((s, closed)) = quoted {
        out.range = (s, if closed { toks.iter().find(|t| t.start == s).map_or(pos, |t| t.end) } else { pos });
    }
    let lower = typed.bytes().find(u8::is_ascii_alphabetic).map_or_else(
        || ctx.toks.iter().find(|t| t.kind == Tk::Keyword).is_some_and(|t| b[t.start].is_ascii_lowercase()),
        |c| c.is_ascii_lowercase(),
    );

    // BigQuery pipe syntax (`|>`): suggest pipe operators instead of falling back to FROM tables.
    if prev == "|>" {
        const PIPE_OPS: &[(&str, &str)] = &[
            ("WHERE", "filter rows"),
            ("SELECT", "project columns"),
            ("EXTEND", "add computed columns"),
            ("AGGREGATE", "group and aggregate"),
            ("SET", "replace column values"),
            ("DROP", "remove columns"),
            ("RENAME", "rename columns"),
            ("AS", "alias piped table"),
            ("ORDER BY", "sort rows"),
            ("LIMIT", "limit output rows"),
            ("JOIN", "join another table"),
            ("UNION ALL", "append rows"),
            ("TABLESAMPLE", "sample rows"),
            ("CALL", "invoke TVF"),
        ];
        for &(op, desc) in PIPE_OPS {
            if let Some(sc) = quality(op, &typed) {
                let text = if lower { op.to_ascii_lowercase() } else { op.to_string() };
                out.items.push(Item {
                    label: text.clone(),
                    insert: format!("{text} "),
                    detail: desc.into(),
                    kind: ItemKind::Keyword,
                    score: sc + 200,
                });
            }
        }
        return finish(out);
    }

    if table_ctx {
        let ready = manual || !typed.is_empty() || b.get(pos.wrapping_sub(1)) == Some(&b' ') || quoted.is_some();
        if !ready {
            return None;
        }
        tables(&ctx, &typed, cat, project, quoted.is_some(), &mut out);
        if typed.is_empty() && cl_word == "FROM" && prev == "," && !manual {
            return None;
        }
        return finish(out);
    }
    if quoted.is_some() {
        return None;
    }

    let rels = ctx.rels(block);
    let look = |r: &TableRef| cat.fields(r);
    for r in &rels {
        if let Target::Table(t) = &r.target
            && !cat.infos.contains_key(t)
        {
            out.needs.push(t.clone());
        }
    }
    for c in &ctx.ctes {
        for r in ctx.rels(c.1.clone()) {
            if let Target::Table(t) = r.target
                && !cat.infos.contains_key(&t)
                && !out.needs.contains(&t)
            {
                out.needs.push(t);
            }
        }
    }
    let cols: Vec<(&Rel, Cols)> = rels.iter().map(|r| (r, ctx.columns(&r.target, &look, 8))).collect();

    if let Some((q, last)) = typed.rsplit_once('.') {
        out.range.0 = pos - last.len();
        let mut parts = q.split('.');
        let head = parts.next().unwrap_or("");
        let owner = cols.iter().find(|(r, _)| r.alias.eq_ignore_ascii_case(head));
        let mut fields: Vec<Field> = match owner {
            Some((_, f)) => f.to_vec(),
            // Not an alias, so perhaps a struct column.
            None => cols.iter().flat_map(|c| c.1.iter()).find(|f| f.name.eq_ignore_ascii_case(head)).map(|f| f.fields.clone()).unwrap_or_default(),
        };
        for p in parts {
            fields = fields.into_iter().find(|f| f.name.eq_ignore_ascii_case(p)).map(|f| f.fields).unwrap_or_default();
        }
        for (i, f) in fields.iter().enumerate() {
            if let Some(s) = quality(&f.name, last) {
                out.items.push(column(f, String::new(), s * 10 - i.min(200) as i32));
            }
        }
        return finish(out);
    }

    let on_start = cl_word == "ON" && cl == at.checked_sub(1);
    if on_start || (cl_word == "AND" && in_on(&ctx, at)) {
        joins(&cols, &typed, &mut out);
    }
    if !manual && typed.is_empty() && !on_start {
        return if out.needs.is_empty() { None } else { Some(out) };
    }
    let value_pos = !matches!(cl_word.as_str(), "LIMIT" | "");
    if value_pos {
        let using = cl_word == "USING";
        let names = cols.iter().flat_map(|(_, f)| f.iter().map(|f| f.name.to_ascii_lowercase()));
        let mut seen = std::collections::HashMap::<String, u32>::new();
        names.for_each(|n| *seen.entry(n).or_default() += 1);
        for (r, fs) in &cols {
            for (i, f) in fs.iter().enumerate() {
                let Some(s) = quality(&f.name, &typed) else { continue };
                let n = seen[&f.name.to_ascii_lowercase()];
                if using && n < 2 {
                    continue;
                }
                let mut it = column(f, r.alias.clone(), s * 10 + 200 - i.min(150) as i32);
                if n > 1 && !using && !r.alias.is_empty() {
                    it.insert = format!("{}.{}", r.alias, it.insert);
                    it.label = it.insert.clone();
                } else if using && out.items.iter().any(|x| x.label == it.label) {
                    continue;
                }
                out.items.push(it);
            }
            if let Some(s) = quality(&r.alias, &typed).filter(|_| !r.alias.is_empty() && !typed.is_empty() && r.alias != typed) {
                out.items.push(Item { label: r.alias.clone(), insert: format!("{}.", r.alias), kind: ItemKind::Cte, detail: "alias".into(), score: s * 10 + 50 });
            }
        }
        if !typed.is_empty() {
            for (n, args, doc) in dict::FUNCTIONS {
                if let Some(s) = quality(n, &typed).filter(|s| *s >= 40) {
                    let name = if lower { n.to_ascii_lowercase() } else { n.to_string() };
                    let insert = if args.is_empty() { format!("{name}()") } else { format!("{name}($0)") };
                    out.items.push(Item { label: name, insert, kind: ItemKind::Function, detail: doc.to_string(), score: s * 10 });
                }
            }
        }
    }
    if !typed.is_empty() {
        for (i, k) in dict::PHRASES.iter().enumerate() {
            if let Some(s) = quality(k, &typed).filter(|s| *s >= 85) {
                let w = if lower { k.to_ascii_lowercase() } else { k.to_string() };
                // At clause boundaries the common keywords should win.
                out.items.push(Item { label: w.clone(), insert: w, kind: ItemKind::Keyword, detail: String::new(), score: s * 10 + 120 - i as i32 });
            }
        }
    }
    finish(out)
}

fn in_on(c: &Ctx, at: usize) -> bool {
    (0..at)
        .rev()
        .find(|&i| ["ON", "WHERE", "SELECT", "HAVING", "QUALIFY", "WHEN"].iter().any(|k| c.is(i, k)))
        .is_some_and(|i| c.is(i, "ON"))
}

fn column(f: &Field, owner: String, score: i32) -> Item {
    let ty = f.type_label();
    let detail = match (owner.is_empty(), f.description.is_empty()) {
        (_, false) => format!("{ty} · {}", crate::util::one_line(&f.description, 60)),
        (false, true) => format!("{ty} · {owner}"),
        (true, true) => ty,
    };
    Item { label: f.name.clone(), insert: quote_path(&f.name), kind: ItemKind::Column, detail, score }
}

fn tables(ctx: &Ctx, typed: &str, cat: &Catalog, project: &str, quoted: bool, out: &mut Completion) {
    let wrap = |p: String| if quoted { format!("`{p}`") } else { quote_path(&p) };
    for (n, _) in &ctx.ctes {
        if let Some(s) = quality(n, typed) {
            out.items.push(Item { label: n.clone(), insert: n.clone(), kind: ItemKind::Cte, detail: "CTE".into(), score: s * 10 + 400 });
        }
    }
    let (owner, last) = typed.rsplit_once('.').unwrap_or(("", typed));
    let olow = owner.to_ascii_lowercase();
    for ((p, d), ts) in &cat.tables {
        let own = p == project;
        // With a qualifier typed, only matching datasets qualify.
        let ds = d.to_ascii_lowercase();
        if !owner.is_empty() && olow != ds && !(olow.len() == p.len() + 1 + d.len() && olow == format!("{}.{ds}", p.to_ascii_lowercase())) {
            continue;
        }
        let full = !own || olow.contains('.');
        // Typing a date asks for one shard; otherwise they are one table.
        let raw = last.bytes().any(|b| b.is_ascii_digit());
        let ts = if raw { ts.iter().map(std::borrow::Cow::Borrowed).collect() } else { crate::catalog::fold_shards(ts) };
        for t in &ts {
            let q = quality(&t.id, last).or_else(|| if owner.is_empty() { quality(d, last).map(|q| q / 3) } else { None });
            let Some(q) = q else { continue };
            let r = TableRef::new(p, d, &t.id);
            let used = cat.usage.get(&r).copied().unwrap_or(0);
            let path = if full { r.full() } else { format!("{d}.{}", t.id) };
            let view = t.kind.contains("VIEW");
            let mut detail = if view { "view".to_string() } else { "table".into() };
            if let Some(g) = &t.partition {
                detail = format!("{detail} · {}", g.to_lowercase());
            }
            if used > 0 {
                detail = format!("{detail} · used {used}×");
            }
            let boost = (f64::from(used + 1).ln() * 60.0) as i32 + if own { 100 } else { 0 };
            let kind = if view { ItemKind::View } else { ItemKind::Table };
            out.items.push(Item { insert: wrap(path.clone()), label: path, kind, detail, score: q * 10 + boost });
        }
    }
    let (dp, dq) = match owner {
        "" => (project, true),
        o if cat.datasets.contains_key(o) || cat.knows(o) => (o, true),
        _ => (project, false),
    };
    if dq {
        for d in cat.datasets.get(dp).into_iter().flatten() {
            if let Some(s) = quality(&d.id, last) {
                let path = if owner.is_empty() { d.id.clone() } else { format!("{dp}.{}", d.id) };
                let insert = if quoted { format!("`{path}.$0`") } else { format!("{path}.") };
                out.items.push(Item { label: path, insert, kind: ItemKind::Dataset, detail: format!("dataset · {}", d.location), score: s * 10 - 100 });
            }
        }
    }
    if owner.is_empty() && !last.is_empty() {
        for p in cat.projects.iter().chain(&cat.extra).filter(|p| *p != project) {
            if let Some(s) = quality(p, last) {
                let insert = if quoted { format!("`{p}.$0`") } else { format!("{p}.") };
                out.items.push(Item { label: p.clone(), insert, kind: ItemKind::Dataset, detail: "project".into(), score: s * 10 - 200 });
            }
        }
    }
    if !owner.is_empty() {
        let (p, d) = owner.rsplit_once('.').unwrap_or((project, owner));
        if cat.knows(owner) {
            if !cat.datasets.contains_key(owner) {
                out.needs_tables.push((owner.into(), String::new()));
            }
        } else if !cat.tables.contains_key(&(p.into(), d.into())) && cat.knows(p) {
            out.needs_tables.push((p.into(), d.into()));
        }
    }
}

/// Predicts `a.x = b.x` between the newest relation and the earlier ones.
fn joins(cols: &[(&Rel, Cols)], typed: &str, out: &mut Completion) {
    let Some(((new, nf), old)) = cols.split_last() else { return };
    // `customers.id` pairs with `customer_id`, also for names such as
    // `stg_customers` and `customers_snapshot`.
    let names_key = |r: &Rel, key: &str| {
        let n = match &r.target {
            Target::Table(t) => &t.table,
            Target::Cte(n) => n,
            Target::Sub(_) => return false,
        };
        let n = n.to_ascii_lowercase();
        key.strip_suffix("_id").is_some_and(|k| n.trim_end_matches('s') == k || n.split('_').any(|p| p.trim_end_matches('s') == k))
    };
    let keyish = |n: &str| ["id", "key", "uuid", "code", "sk"].iter().any(|k| n == *k || n.ends_with(&format!("_{k}")));
    for (o, of) in old {
        for a in of.iter() {
            for b in nf.iter() {
                let (x, y) = (a.name.to_ascii_lowercase(), b.name.to_ascii_lowercase());
                if a.ty != b.ty || a.repeated || b.repeated || a.ty == Ty::Record {
                    continue;
                }
                // When a row was written says nothing about how tables relate.
                if x.starts_with('_') || ["created_at", "updated_at", "loaded_at", "inserted_at", "modified_at", "deleted_at"].contains(&x.as_str()) {
                    continue;
                }
                let score = if x == y {
                    if x == "id" { 100 } else if keyish(&x) { 900 } else { 300 }
                } else if (y == "id" && names_key(new, &x)) || (x == "id" && names_key(o, &y)) {
                    950
                } else {
                    continue;
                };
                let text = format!("{}.{} = {}.{}", o.alias, a.name, new.alias, b.name);
                if let Some(q) = quality(&text, typed) {
                    out.items.push(Item { label: text.clone(), insert: text, kind: ItemKind::Join, detail: "join".into(), score: 2000 + score + q });
                }
            }
        }
    }
}

fn finish(mut c: Completion) -> Option<Completion> {
    c.items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    c.items.dedup_by(|a, b| a.label == b.label && a.kind == b.kind);
    c.items.truncate(200);
    (!c.items.is_empty() || !c.needs.is_empty() || !c.needs_tables.is_empty()).then_some(c)
}

/// The function call around `pos`, for the signature hint.
pub fn signature_at(sql: &str, toks: &[Token], pos: usize) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let mut depth = 0;
    let end = toks.partition_point(|t| t.end <= pos);
    for i in (0..end).rev() {
        match toks[i].text(sql) {
            ")" if toks[i].kind == Tk::Punct => depth += 1,
            "(" if depth > 0 => depth -= 1,
            "(" => {
                let f = toks.get(i.checked_sub(1)?)?;
                if f.kind != Tk::Function {
                    return None;
                }
                // Include the namespace of names such as ML.PREDICT.
                let ns = i >= 3 && toks[i - 2].text(sql) == "." && toks[i - 2].end == f.start;
                return dict::signature(&sql[if ns { toks[i - 3].start } else { f.start }..f.end]);
            }
            ";" => return None,
            _ => {}
        }
    }
    None
}

/// Replaces the `*` at or after `pos` with explicit columns.
pub fn expand_star(sql: &str, toks: &[Token], pos: usize, stmt: (usize, usize), cat: &Catalog, project: &str) -> Result<((usize, usize), String), Vec<TableRef>> {
    let c = Ctx::new(sql, toks, stmt, project);
    let is_star = |i: usize| c.t(i) == "*" && i > 0 && (c.t(i - 1) == "." || c.t(i - 1) == "," || ["SELECT", "DISTINCT", "ALL"].iter().any(|k| c.is(i - 1, k)));
    let stars: Vec<usize> = (0..c.toks.len()).filter(|&i| is_star(i)).collect();
    let Some(&s) = stars.iter().find(|&&i| c.toks[i].end >= pos).or(stars.last()) else { return Err(vec![]) };
    let q = (c.t(s - 1) == "." && s > 1).then(|| c.t(s - 2));
    let rels: Vec<_> = c.rels(c.block(s)).into_iter().filter(|r| q.is_none_or(|q| r.alias.eq_ignore_ascii_case(q))).collect();
    let missing: Vec<TableRef> = c.tables().into_iter().filter(|t| !cat.infos.contains_key(t)).collect();
    if !missing.is_empty() {
        return Err(missing);
    }
    let many = rels.len() > 1 || q.is_some();
    let from = if q.is_some() { c.toks[s - 2].start } else { c.toks[s].start };
    let col = from - sql[..from].rfind('\n').map_or(0, |n| n + 1);
    let except = c.is(s + 1, "EXCEPT") && c.is(s + 2, "(");
    let skip: Vec<&str> = if except { (s + 3..c.close(s + 2)).map(|i| c.t(i)).collect() } else { vec![] };
    let end = if except { c.toks.get(c.close(s + 2)).map_or(sql.len(), |t| t.end) } else { c.toks[s].end };
    let names: Vec<String> = rels
        .iter()
        .flat_map(|r| {
            c.columns(&r.target, &|t| cat.fields(t), 8)
                .iter()
                .filter(|f| !skip.iter().any(|s| s.eq_ignore_ascii_case(&f.name)))
                .map(|f| if many { format!("{}.{}", r.alias, quote_path(&f.name)) } else { quote_path(&f.name) })
                .collect::<Vec<_>>()
        })
        .collect();
    if names.is_empty() { Err(vec![]) } else { Ok(((from, end), names.join(&format!(",\n{}", " ".repeat(col))))) }
}

#[cfg(test)]
mod tests {
    use super::super::{lex, statement_at};
    use super::*;
    use crate::bq::types::{Dataset, TableInfo, TableItem};
    use std::sync::Arc;

    fn cat() -> Catalog {
        let mut c = Catalog { projects: vec!["p".into(), "other-proj".into()], ..Default::default() };
        c.datasets.insert("p".into(), vec![Dataset { id: "shop".into(), location: "EU".into() }]);
        let item = |id: &str| TableItem { id: id.into(), kind: "TABLE".into(), ..Default::default() };
        c.tables.insert(("p".into(), "shop".into()), vec![item("orders"), item("customers"), item("order_items")]);
        let mut add = |t: &str, fs: Vec<Field>| {
            let r = TableRef::new("p", "shop", t);
            c.infos.insert(r.clone(), Arc::new(TableInfo { r, fields: fs, ..Default::default() }));
        };
        let mut addr = Field::new("address", Ty::Record);
        addr.fields = vec![Field::new("city", Ty::String), Field::new("zip", Ty::String)];
        add("orders", vec![Field::new("id", Ty::Int), Field::new("customer_id", Ty::Int), Field::new("amount", Ty::Numeric)]);
        add("customers", vec![Field::new("id", Ty::Int), Field::new("name", Ty::String), addr]);
        c
    }

    /// `|` marks the cursor.
    fn run(s: &str) -> Completion {
        let pos = s.find('|').unwrap();
        let sql = s.replace('|', "");
        let toks = lex(&sql);
        complete(&sql, &toks, pos, statement_at(&sql, &toks, pos), &cat(), "p", false).unwrap_or_default()
    }
    fn labels(s: &str) -> Vec<String> {
        run(s).items.into_iter().map(|i| i.label).collect()
    }

    #[test]
    fn tables_after_from() {
        assert_eq!(labels("select * from cust|")[0], "shop.customers");
        assert!(labels("select * from |").contains(&"shop.orders".to_string()));
        assert_eq!(labels("select * from shop.cus|")[0], "shop.customers");
        assert_eq!(labels("with recent as (select 1) select * from rec|")[0], "recent");
        let c = run("select * from `shop.ord|`");
        assert_eq!((c.items[0].insert.as_str(), c.range), ("`shop.orders`", (14, 24)));
    }

    #[test]
    fn columns_in_scope() {
        assert_eq!(labels("select am| from shop.orders")[0], "amount");
        assert_eq!(labels("select o.| from shop.orders o"), ["id", "customer_id", "amount"]);
        assert_eq!(labels("select c.address.ci| from shop.customers c"), ["city"]);
        assert_eq!(labels("select address.| from shop.customers c"), ["city", "zip"]);
        let l = labels("select * from shop.orders o join shop.customers c on o.customer_id=c.id where i|");
        assert!(l.contains(&"o.id".to_string()) && l.contains(&"c.id".to_string()), "ambiguous names are qualified: {l:?}");
    }

    #[test]
    fn predicts_join_keys() {
        assert_eq!(labels("select * from shop.orders o join shop.customers c on |")[0], "o.customer_id = c.id");
    }

    #[test]
    fn matches_the_case_you_type() {
        let c = run("select cou| from shop.orders");
        assert!(c.items.iter().any(|i| i.insert == "count($0)"));
        assert_eq!(labels("SELECT * FROM shop.orders WHE|")[0], "WHERE");
    }

    #[test]
    fn silent_in_strings_and_comments() {
        assert!(labels("select 'ab|' from shop.orders").is_empty());
        assert!(labels("select 1 -- sel|").is_empty());
    }

    #[test]
    fn asks_for_missing_schemas() {
        assert_eq!(run("select q| from shop.order_items").needs, [TableRef::new("p", "shop", "order_items")]);
    }

    #[test]
    fn unquoted_dashed_projects_complete() {
        let labels = |s: &str| run(s).items.into_iter().map(|i| i.insert).collect::<Vec<_>>();
        assert!(labels("select * from other-pr|").contains(&"other-proj.".to_string()));
        assert_eq!(run("select * from other-proj.|").needs_tables, [("other-proj".to_string(), String::new())]);
        assert_eq!(run("select * from shop.orders o join other-proj.x.|").needs_tables, [("other-proj".to_string(), "x".to_string())]);
        // Ids that end in digits lex as numbers.
        let mut c = cat();
        c.projects.push("my-app-42".into());
        c.datasets.insert("my-app-42".into(), vec![Dataset { id: "web".into(), location: "EU".into() }]);
        let at = |s: &str| complete(s, &lex(s), s.len(), (0, s.len()), &c, "p", false).map(|c| c.items.into_iter().map(|i| i.insert).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(at("select * from my-app-42."), ["my-app-42.web."]);
        assert_eq!(at("select * from my-app-42.w"), ["my-app-42.web."]);
        assert_eq!(at("select * from my-app-4"), ["my-app-42."]);
        // Elsewhere it is a subtraction, and a number is a number.
        assert!(at("select x-4").is_empty() && at("select 4").is_empty());
    }

    #[test]
    fn signature_and_star() {
        let s = "select safe_divide(a, count(b), ";
        assert_eq!(signature_at(s, &lex(s), s.len()).unwrap().0, "SAFE_DIVIDE");
        let s = "select * except(id) from shop.orders";
        let (r, t) = expand_star(s, &lex(s), 7, (0, s.len()), &cat(), "p").unwrap();
        assert_eq!((&s[r.0..r.1], t.as_str()), ("* except(id)", "customer_id,\n       amount"));
    }

    #[test]
    fn never_panics_at_any_cursor() {
        let s = "with a as (select id, `x y` from `shop.orders` o) select a.id, 'é' from a join shop.customers c on a.id = c.id where c.address.city in ('ü') -- é\n;";
        let toks = lex(s);
        for p in (0..=s.len()).filter(|&p| s.is_char_boundary(p)) {
            for m in [true, false] {
                let _ = complete(s, &toks, p, statement_at(s, &toks, p), &cat(), "p", m);
            }
            let _ = signature_at(s, &toks, p);
        }
    }
}
