//! Context-aware completion: tables after FROM, columns of the relations in
//! scope elsewhere, and predicted join conditions after ON.
use super::lexer::{Kind as Tk, Token};
use super::scope::{Cols, Ctx, Rel, Target};
use super::{dict, is_ident, quote_path};
use crate::util::find_ci;
use crate::bq::types::{Field, TableItem, TableRef, Ty};
use crate::catalog::Catalog;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// More than anyone scrolls through.
const MOST: usize = 200;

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
    // Asked for every known table with every key, so nothing is allocated.
    let (n, t) = (name.as_bytes(), typed.as_bytes());
    match find_ci(name, typed) {
        Some(0) if n.len() == t.len() => Some(130),
        Some(0) => Some(100 - (n.len() - t.len()).min(30) as i32 / 3),
        Some(i) => Some(if n[i - 1].is_ascii_alphanumeric() { 40 } else { 70 }),
        // Subsequence, e.g. `ctid` for `customer_transaction_id`.
        None => {
            let mut it = n.iter();
            (t.len() > 1 && t.iter().all(|c| it.any(|x| x.eq_ignore_ascii_case(c)))).then_some(12)
        }
    }
}

/// A table that matches, before anything is written about it.
struct Found<'a> {
    score: i32,
    /// What stands before the name in the label: the project, unless it goes
    /// without saying, and the dataset.
    path: (Option<&'a str>, &'a str),
    used: u32,
    t: Cow<'a, TableItem>,
}

impl Found<'_> {
    fn label(&self) -> impl Iterator<Item = u8> {
        let (project, dataset) = self.path;
        let project = project.into_iter().flat_map(|p| p.bytes().chain(*b"."));
        project.chain(dataset.bytes()).chain(*b".").chain(self.t.id.bytes())
    }
}

/// Best first, in the order of `finish`.
impl Ord for Found<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        o.score.cmp(&self.score).then_with(|| if self.path == o.path { self.t.id.cmp(&o.t.id) } else { self.label().cmp(o.label()) })
    }
}
impl PartialOrd for Found<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl PartialEq for Found<'_> {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Found<'_> {}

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
    let inside = toks.get(toks.partition_point(|t| t.end < pos)).filter(|t| t.start < pos);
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
        if let Some(dashed) = (far < start).then(|| place(far)).filter(|d| d.5) {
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
        let mut seen = HashMap::<String, u32>::new();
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

fn tables<'a>(ctx: &Ctx, typed: &str, cat: &'a Catalog, project: &str, quoted: bool, out: &mut Completion) {
    let wrap = |p: String| if quoted { format!("`{p}`") } else { quote_path(&p) };
    for (n, _) in &ctx.ctes {
        if let Some(s) = quality(n, typed) {
            out.items.push(Item { label: n.clone(), insert: n.clone(), kind: ItemKind::Cte, detail: "CTE".into(), score: s * 10 + 400 });
        }
    }
    let (owner, last) = typed.rsplit_once('.').unwrap_or(("", typed));
    let olow = owner.to_ascii_lowercase();
    // Typing a date asks for one shard; otherwise they are one table.
    let raw = last.bytes().any(|b| b.is_ascii_digit());
    let used = cat.used();
    let look = |best: &mut BinaryHeap<Found<'a>>, p: &'a str, d: &'a str, ts: &'a [TableItem]| {
        let own = p == project;
        // With a qualifier typed, only matching datasets qualify.
        let named = || olow.split_once('.').is_some_and(|(a, b)| a.eq_ignore_ascii_case(p) && b.eq_ignore_ascii_case(d));
        if !owner.is_empty() && !olow.eq_ignore_ascii_case(d) && !named() {
            return;
        }
        let path = ((!own || olow.contains('.')).then_some(p), d);
        let by_dataset = if owner.is_empty() { quality(d, last).map(|q| q / 3) } else { None };
        let used = used.get(&(p, d));
        let mut see = |t: Cow<'a, TableItem>| {
            let Some(q) = quality(&t.id, last).or(by_dataset) else { return };
            let used = used.and_then(|u| u.get(t.id.as_str())).copied().unwrap_or(0);
            let boost = if used > 0 { (f64::from(used + 1).ln() * 60.0) as i32 } else { 0 } + if own { 100 } else { 0 };
            let f = Found { score: q * 10 + boost, path, used, t };
            if best.len() < MOST {
                best.push(f);
            } else if let Some(mut worst) = best.peek_mut().filter(|w| f < **w) {
                *worst = f;
            }
        };
        // A shard ends in a date, and few datasets have any.
        let dated = |t: &TableItem| t.id.len() > 8 && t.id.as_bytes()[t.id.len() - 8..].iter().all(u8::is_ascii_digit);
        if raw || !ts.iter().any(dated) {
            ts.iter().for_each(|t| see(Cow::Borrowed(t)));
        } else {
            crate::catalog::fold_shards(ts).into_iter().for_each(see);
        }
    };
    let best = cat.each_part(|part| {
        let mut best = BinaryHeap::new();
        part.iter().for_each(|&(p, d, ts)| look(&mut best, p, d, ts));
        best.into_vec()
    });
    let mut best: Vec<Found> = best.into_iter().flatten().collect();
    best.sort_unstable();
    best.truncate(MOST);
    for Found { score, path: (p, d), used, t } in best {
        let label = p.map_or_else(|| format!("{d}.{}", t.id), |p| format!("{p}.{d}.{}", t.id));
        let view = t.kind.contains("VIEW");
        let mut detail = if view { "view".to_string() } else { "table".into() };
        if let Some(g) = &t.partition {
            detail = format!("{detail} · {}", g.to_lowercase());
        }
        if used > 0 {
            detail = format!("{detail} · used {used}×");
        }
        out.items.push(Item { insert: wrap(label.clone()), label, kind: if view { ItemKind::View } else { ItemKind::Table }, detail, score });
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
    let low = |f: &[Field]| f.iter().map(|f| f.name.to_ascii_lowercase()).collect::<Vec<_>>();
    let nl = low(nf);
    // Wide tables have millions of pairs, nearly all with nothing in common.
    let mut same: HashMap<&str, Vec<usize>> = HashMap::new();
    nl.iter().enumerate().for_each(|(i, n)| same.entry(n).or_default().push(i));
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
            let x = a.name.to_ascii_lowercase();
            // When a row was written says nothing about how tables relate.
            if x.starts_with('_') || ["created_at", "updated_at", "loaded_at", "inserted_at", "modified_at", "deleted_at"].contains(&x.as_str()) {
                continue;
            }
            let at = |n: &str| same.get(n).cloned().unwrap_or_default();
            let mut pairs = at(&x);
            if x == "id" {
                pairs.extend((0..nl.len()).filter(|&i| names_key(o, &nl[i])));
            } else if names_key(new, &x) {
                pairs.extend(at("id"));
            }
            for (b, y) in pairs.into_iter().map(|i| (&nf[i], &nl[i])) {
                if a.ty != b.ty || a.repeated || b.repeated || a.ty == Ty::Record {
                    continue;
                }
                let score = match x == *y {
                    true if x == "id" => 100,
                    true if keyish(&x) => 900,
                    true => 300,
                    false => 950,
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
    c.items.truncate(MOST);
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
    fn queries_beside_each_other_have_their_own_tables() {
        assert_eq!(labels("select am| from shop.orders union all select 1 from shop.customers")[0], "amount");
        assert!(!labels("select am| from shop.customers union all select id from shop.orders").contains(&"amount".into()));
        assert!(!labels("select id from shop.orders union all select am| from shop.customers").contains(&"amount".into()));
        assert!(!labels("select id from (select 1 from shop.orders intersect distinct (select am| from shop.customers))").contains(&"amount".into()));
        // A pipe goes on with the rows it was given, and a select list may leave some out.
        let pipe = "from shop.orders |> union all (select 1) |> where am";
        let c = complete(pipe, &lex(pipe), pipe.len(), (0, pipe.len()), &cat(), "p", false).unwrap();
        assert_eq!(c.items[0].label, "amount");
        assert_eq!(labels("select * except (id), am| from shop.orders")[0], "amount");
    }

    /// Many tables are searched on several threads.
    #[test]
    fn finds_the_best_of_many_tables() {
        let mut c = cat();
        for d in 0..60 {
            let id = |i| TableItem { id: format!("order_{i:03}"), kind: "TABLE".into(), ..Default::default() };
            c.tables.insert(("other-proj".into(), format!("d{d:02}")), (0..500).map(id).collect());
        }
        c.usage.insert(TableRef::new("other-proj", "d41", "order_123"), 9);
        let toks = lex("select * from ord");
        let l: Vec<String> = complete("select * from ord", &toks, 17, (0, 17), &c, "p", false).unwrap().items.into_iter().map(|i| i.label).collect();
        assert_eq!(l.len(), MOST);
        assert_eq!(l[..5], ["other-proj.d41.order_123", "shop.orders", "shop.order_items", "other-proj.d00.order_000", "other-proj.d00.order_001"]);
        let l = |s: &str| complete(s, &lex(s), s.len(), (0, s.len()), &c, "p", false).unwrap().items.into_iter().map(|i| i.label).collect::<Vec<_>>();
        assert_eq!(l("select * from `other-proj.D07.order_00")[0], "other-proj.d07.order_000");
    }

    #[test]
    fn predicts_join_keys() {
        assert_eq!(labels("select * from shop.orders o join shop.customers c on |")[0], "o.customer_id = c.id");
    }

    #[test]
    fn predicts_join_keys_of_wide_tables() {
        let mut c = cat();
        for (t, own) in [("sessions", "session_id"), ("page_views", "view_id")] {
            let r = TableRef::new("p", "shop", t);
            let mut fields = vec![Field::new("id", Ty::Int), Field::new(own, Ty::Int), Field::new("_loaded", Ty::Int)];
            fields.extend((0..3000).map(|i| Field::new(&format!("{t}_{i}"), Ty::Int)));
            fields.extend([Field::new("Visit_Key", Ty::String), Field::new("country", Ty::String)]);
            if t == "page_views" {
                fields.push(Field::new("SESSION_ID", Ty::Int));
            }
            c.infos.insert(r.clone(), Arc::new(TableInfo { r, fields, ..Default::default() }));
        }
        let sql = "select * from shop.sessions s join shop.page_views v on ";
        let toks = lex(sql);
        let got = complete(sql, &toks, sql.len(), (0, sql.len()), &c, "p", false).unwrap();
        let joins: Vec<_> = got.items.iter().filter(|i| i.kind == ItemKind::Join).map(|i| i.label.as_str()).collect();
        assert_eq!(joins, ["s.id = v.SESSION_ID", "s.Visit_Key = v.Visit_Key", "s.session_id = v.SESSION_ID", "s.country = v.country", "s.id = v.id"]);
    }

    /// Only the best tables are written out; they have to be the ones that
    /// sorting all of them would put first.
    #[test]
    fn keeps_the_best_of_many_tables() {
        let mut c = cat();
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for (p, d) in [("p", "ord"), ("p", "ord-2"), ("p", "core"), ("other-proj", "p"), ("other-proj", "ord")] {
            let mut ids: Vec<String> = (0..400).map(|i| format!("{}_{i}", ["orders", "ORDERS_x", "o_r_d", "customers", "word"][rnd(5) as usize])).collect();
            ids.extend((1..=9).map(|i| format!("ord_2026010{i}")));
            for id in ids.iter().step_by(7) {
                c.usage.insert(TableRef::new(p, d, id), rnd(9) as u32);
            }
            let kind = |i: u64| ["TABLE", "VIEW"][i as usize].to_string();
            c.tables.insert((p.into(), d.into()), ids.into_iter().map(|id| TableItem { id, kind: kind(rnd(2)), ..Default::default() }).collect());
        }
        for (typed, last, owned) in [("ord", "ord", ""), ("ORDERS_1", "ORDERS_1", ""), ("o", "o", ""), ("ord.o", "o", "ord"), ("other-proj.ord.", "", "other-proj.ord"), ("", "", "")] {
            let mut all: Vec<(i32, String)> = vec![];
            for ((p, d), ts) in &c.tables {
                let (own, full) = (p == "p", format!("{p}.{d}"));
                if !owned.is_empty() && owned != d && owned != full {
                    continue;
                }
                let ts = if last.contains('1') { ts.clone() } else { crate::catalog::fold_shards(ts).into_iter().map(|t| t.into_owned()).collect() };
                for t in &ts {
                    let Some(q) = quality(&t.id, last).or_else(|| quality(d, last).filter(|_| owned.is_empty()).map(|q| q / 3)) else { continue };
                    let used = c.usage.get(&TableRef::new(p, d, &t.id)).copied().unwrap_or(0);
                    let label = if own && !owned.contains('.') { format!("{d}.{}", t.id) } else { format!("{full}.{}", t.id) };
                    all.push((q * 10 + (f64::from(used + 1).ln() * 60.0) as i32 + if own { 100 } else { 0 }, label));
                }
            }
            all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            assert!(all.len() > MOST, "{typed}");
            let sql = format!("select * from {typed}");
            let got = complete(&sql, &lex(&sql), sql.len(), (0, sql.len()), &c, "p", true).unwrap();
            let got: Vec<_> = got.items.into_iter().filter(|i| matches!(i.kind, ItemKind::Table | ItemKind::View)).map(|i| (i.score, i.label)).collect();
            assert!(got.len() > MOST - 10, "{typed}: {}", got.len());
            assert_eq!(got, all[..got.len()], "{typed}");
        }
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
