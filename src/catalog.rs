//! Everything known about projects, datasets and tables. Filled from the disk
//! cache at startup and refreshed in the background.
use crate::bq::types::*;
use crate::grid::par_map;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct Catalog {
    pub projects: Vec<String>,
    /// Projects added in the configuration, such as public data.
    pub extra: Vec<String>,
    pub datasets: HashMap<String, Vec<Dataset>>,
    /// Keyed by `(project, dataset)`.
    pub tables: HashMap<(String, String), Vec<TableItem>>,
    pub samples: std::collections::HashMap<TableRef, Vec<crate::values::Column>>,
    pub infos: HashMap<TableRef, Arc<TableInfo>>,
    /// How often each table appears in the query history.
    pub usage: HashMap<TableRef, u32>,
    /// Counts changes of `tables` and `usage`, which make `kept` old.
    pub changes: u64,
    pub kept: Mutex<Option<Kept>>,
}

/// Names, and the `changes`, project and order they were listed with.
type Kept = (u64, String, bool, Arc<Names>);

impl Catalog {
    pub fn fields(&self, r: &TableRef) -> Option<&[Field]> {
        self.infos.get(r).map(|i| i.fields.as_slice())
    }

    pub fn knows(&self, project: &str) -> bool {
        self.projects.iter().chain(&self.extra).any(|p| p == project)
    }

    /// Hands all datasets to `f` in parts, on several threads if there are many
    /// tables, and gives back what it made of each part.
    pub fn each_part<'a, R: Send>(&'a self, f: impl Fn(&[Tables<'a>]) -> R + Sync) -> Vec<R> {
        let all: Vec<Tables> = self.tables.iter().map(|((p, d), ts)| (&**p, &**d, &**ts)).collect();
        let few = all.iter().map(|x| x.2.len()).sum::<usize>() < 20_000;
        let size = if few { all.len() } else { all.len().div_ceil(32) };
        par_map(all.chunks(size.max(1)).collect(), f)
    }

    /// How often tables are used, to be looked up without a `TableRef`.
    pub fn used(&self) -> Used<'_> {
        let mut used = Used::new();
        for (r, n) in &self.usage {
            used.entry((&r.project, &r.dataset)).or_default().insert(&r.table, *n);
        }
        used
    }

    /// Hands over every table in the order the lists show them: those used most
    /// first, then the project `own`, then by name. Without `used_first` the
    /// project counts before the use. Only tables in use need sorting, so this
    /// stays quick with 200,000 of them.
    pub fn each(&self, own: &str, used_first: bool, mut f: impl FnMut(Listed)) {
        let used = self.used();
        let mut all: Vec<_> = self.tables.iter().map(|((p, d), ts)| Part(p, d, ts)).collect();
        // As the full names sort: `a-b.x` comes before `a.x`.
        all.sort_unstable_by(|x, y| (x.0 != own).cmp(&(y.0 != own)).then_with(|| if x.0 == y.0 { x.1.cmp(y.1) } else { x.name().cmp(y.name()) }));
        let mine = if used_first { 0 } else { all.partition_point(|x| x.0 == own) };
        let (mine, rest) = all.split_at(mine);
        for part in [mine, rest] {
            let mut top: Vec<Listed> = vec![];
            part.iter().filter(|x| used.contains_key(&(x.0, x.1))).for_each(|x| x.each(&used, |t| if t.used > 0 { top.push(t) }));
            top.sort_by_key(|t| std::cmp::Reverse(t.used));
            top.into_iter().for_each(&mut f);
            part.iter().for_each(|x| x.each(&used, |t| if t.used == 0 { f(t) }));
        }
    }

    /// The names in the order of `each`. They are kept for the next letter of a
    /// search, or the next search.
    pub fn names(&self, own: &str, used_first: bool) -> Arc<Names> {
        let mut kept = self.kept.lock().expect("listing names does not panic");
        if let Some((n, p, first, names)) = &*kept
            && (*n, p.as_str(), *first) == (self.changes, own, used_first)
        {
            return names.clone();
        }
        let len: usize = self.tables.values().map(Vec::len).sum();
        let mut n = Names { own: own.into(), at: Vec::with_capacity(len), text: String::with_capacity(len * 48) };
        self.each(own, used_first, |t| n.push(&t));
        let n = Arc::new(n);
        *kept = Some((self.changes, own.into(), used_first, n.clone()));
        n
    }

    /// What is known about one entry of `each`.
    pub fn listed(&self, r: &TableRef) -> Option<Cow<'_, TableItem>> {
        let ts = self.tables.get(&(r.project.clone(), r.dataset.clone()))?;
        match r.table.strip_suffix('*') {
            Some(stem) => fold(ts.iter().filter(|t| shard(&t.id) == Some(stem))).pop().filter(|t| t.id == r.table),
            // One of many shards is not listed by itself.
            None if shard(&r.table).is_some_and(|s| ts.iter().filter(|t| shard(&t.id) == Some(s)).nth(2).is_some()) => None,
            None => ts.iter().find(|t| t.id == r.table).map(Cow::Borrowed),
        }
    }

    /// The newest shard behind `name_*`; any other table is itself.
    pub fn concrete(&self, r: &TableRef) -> TableRef {
        let Some(stem) = r.table.strip_suffix('*') else { return r.clone() };
        let ts = self.tables.get(&(r.project.clone(), r.dataset.clone()));
        newest_shard(ts.map_or(&[], |t| t), stem).map_or_else(|| r.clone(), |t| TableRef::new(&r.project, &r.dataset, t))
    }

    /// Stores a fresh listing without losing the sizes already known.
    pub fn put_tables(&mut self, p: &str, d: &str, mut v: Vec<TableItem>) {
        self.changes += 1;
        let old = self.tables.remove(&(p.into(), d.into())).unwrap_or_default();
        let old: HashMap<&str, &TableItem> = old.iter().map(|t| (t.id.as_str(), t)).collect();
        for t in &mut v {
            if let Some(o) = old.get(t.id.as_str()) {
                if t.modified == 0 {
                    (t.rows, t.bytes, t.modified) = (o.rows, o.bytes, o.modified);
                }
                t.partition = t.partition.take().or_else(|| o.partition.clone());
            }
        }
        self.tables.insert((p.into(), d.into()), v);
    }

    pub fn note_usage(&mut self, sql: &str, project: &str, runs: u32) {
        self.note_tables(tables_in(sql, project), runs);
    }

    pub fn note_tables(&mut self, tables: Vec<TableRef>, runs: u32) {
        self.changes += 1;
        for t in tables {
            *self.usage.entry(t).or_default() += runs;
        }
    }
}

/// The tables a query reads or writes.
pub fn tables_in(sql: &str, project: &str) -> Vec<TableRef> {
    crate::sql::scope::Ctx::new(sql, &crate::sql::lex(sql), (0, sql.len()), project).tables()
}

/// How often tables are used, by project and dataset.
pub type Used<'a> = HashMap<(&'a str, &'a str), HashMap<&'a str, u32>>;

/// A project, one of its datasets, and the tables there.
pub type Tables<'a> = (&'a str, &'a str, &'a [TableItem]);

/// The tables of a project's dataset.
struct Part<'a>(&'a str, &'a str, &'a Vec<TableItem>);

impl<'a> Part<'a> {
    fn name(&self) -> impl Iterator<Item = u8> + 'a {
        self.0.bytes().chain(*b".").chain(self.1.bytes()).chain(*b".")
    }

    /// By name, whatever order BigQuery listed them in.
    fn each(&self, used: &Used, mut f: impl FnMut(Listed<'a>)) {
        let Part(project, dataset, ts) = *self;
        let used = used.get(&(project, dataset));
        let mut give = |item: Cow<'a, TableItem>| f(Listed { project, dataset, used: used.and_then(|u| u.get(&*item.id)).copied().unwrap_or(0), item });
        // Nearly every dataset comes sorted and without shards.
        if ts.is_sorted_by(|a, b| a.id <= b.id) && !ts.iter().any(|t| shard(&t.id).is_some()) {
            return ts.iter().for_each(|t| give(Cow::Borrowed(t)));
        }
        let mut v = fold_shards(ts);
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v.into_iter().for_each(give);
    }
}

/// A table in a list, with date-sharded ones folded into `name_*`.
pub struct Listed<'a> {
    pub project: &'a str,
    pub dataset: &'a str,
    pub item: Cow<'a, TableItem>,
    pub used: u32,
}

/// The full names of many tables in one piece of memory: a picker searches all
/// of them with every key, and draws thirty.
#[derive(Default)]
pub struct Names {
    text: String,
    /// Where a name starts, where its dataset does, and where it ends.
    at: Vec<[u32; 3]>,
    /// Tables of this project are shown without it.
    own: String,
}

impl Names {
    fn push(&mut self, t: &Listed) {
        let a = self.text.len();
        for s in [t.project, ".", t.dataset, ".", &t.item.id] {
            self.text.push_str(s);
        }
        self.at.push([a, a + t.project.len() + 1, self.text.len()].map(|x| x as u32));
    }
    pub fn len(&self) -> usize {
        self.at.len()
    }
    pub fn full(&self, i: usize) -> &str {
        &self.text[self.at[i][0] as usize..self.at[i][2] as usize]
    }
    /// `dataset.table`, whatever the project.
    pub fn short(&self, i: usize) -> &str {
        &self.text[self.at[i][1] as usize..self.at[i][2] as usize]
    }
    pub fn label(&self, i: usize) -> &str {
        if self.project(i) == self.own { self.short(i) } else { self.full(i) }
    }
    fn project(&self, i: usize) -> &str {
        &self.text[self.at[i][0] as usize..self.at[i][1] as usize - 1]
    }
    pub fn get(&self, i: usize) -> TableRef {
        let (d, t) = self.short(i).split_once('.').unwrap_or_default();
        TableRef::new(self.project(i), d, t)
    }
}

/// `events_` for `events_20260131`.
fn shard(id: &str) -> Option<&str> {
    let at = id.len().checked_sub(8)?;
    let (stem, day) = (id.get(..at)?, id.get(at..)?);
    let date = day.bytes().all(|b| b.is_ascii_digit()) && (day.starts_with("19") || day.starts_with("20"));
    (date && !stem.is_empty()).then_some(stem)
}

/// The last of the tables `stem` stands for.
pub fn newest_shard<'a>(ts: &'a [TableItem], stem: &str) -> Option<&'a str> {
    ts.iter().filter(|t| shard(&t.id) == Some(stem)).map(|t| &*t.id).max()
}

pub fn fold_shards(ts: &[TableItem]) -> Vec<Cow<'_, TableItem>> {
    fold(ts.iter())
}

fn fold<'a>(ts: impl Iterator<Item = &'a TableItem> + Clone) -> Vec<Cow<'a, TableItem>> {
    let mut n: HashMap<&str, u32> = HashMap::new();
    ts.clone().filter_map(|t| shard(&t.id)).for_each(|s| *n.entry(s).or_default() += 1);
    n.retain(|_, n| *n > 2);
    if n.is_empty() {
        return ts.map(Cow::Borrowed).collect();
    }
    let mut out: Vec<Cow<TableItem>> = vec![];
    let mut at: HashMap<&str, usize> = HashMap::new();
    for t in ts {
        let Some((s, n)) = shard(&t.id).and_then(|s| n.get(s).map(|n| (s, n))) else {
            out.push(Cow::Borrowed(t));
            continue;
        };
        let i = *at.entry(s).or_insert_with(|| {
            out.push(Cow::Owned(TableItem { id: format!("{s}*"), kind: t.kind.clone(), partition: Some(format!("{n} shards")), ..Default::default() }));
            out.len() - 1
        });
        let o = out[i].to_mut();
        o.rows += t.rows;
        o.bytes += t.bytes;
        o.modified = o.modified.max(t.modified);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_fold_into_one_entry() {
        let t = |id: &str| TableItem { id: id.into(), rows: 2, ..Default::default() };
        let v: Vec<_> = ["a", "ev_20260101", "ev_20260102", "ev_20260103", "x_20260101"].map(t).into();
        let f = fold_shards(&v);
        assert_eq!(f.iter().map(|t| (t.id.as_str(), t.rows)).collect::<Vec<_>>(), [("a", 2), ("ev_*", 6), ("x_20260101", 2)]);
        let mut c = Catalog::default();
        c.put_tables("p", "d", v);
        assert_eq!(c.concrete(&TableRef::new("p", "d", "ev_*")).table, "ev_20260103");
        c.put_tables("p", "d", vec![TableItem { id: "a".into(), ..Default::default() }]);
        assert_eq!(c.tables[&("p".into(), "d".into())][0].rows, 2, "sizes survive a new listing");
    }

    /// The order is that of sorting all full names, which took too long.
    #[test]
    fn lists_are_in_the_order_of_full_names() {
        let mut c = Catalog::default();
        let mut n = 7u64;
        let mut any = |of: u64| {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (n >> 33) % of
        };
        for p in ["shop", "shop-dev", "shop-dev-2", "acme.com:shop", "acme", "zoo"] {
            for d in ["raw", "raw_2", "Raw", "r1"] {
                let ids = (0..any(12)).map(|_| format!("{}{}", ["t", "T", "t_", "a-b", "a b", "ev_2026010"][any(6) as usize], any(9)));
                let mut ids: Vec<String> = ids.collect();
                ids.sort();
                ids.dedup();
                if any(2) == 0 {
                    ids.reverse();
                }
                c.put_tables(p, d, ids.into_iter().map(|id| TableItem { id, ..Default::default() }).collect());
            }
        }
        let all = c.each_part(|x| x.iter().flat_map(|(p, d, ts)| fold_shards(ts).into_iter().map(move |t| TableRef::new(p, d, &t.id))).collect::<Vec<_>>());
        let all: Vec<TableRef> = all.into_iter().flatten().collect();
        for r in &all {
            if any(3) == 0 {
                c.usage.insert(r.clone(), any(3) as u32 + 1);
            }
        }
        assert!(all.len() > 80 && all.iter().any(|r| r.table == "ev_*"));
        for own in ["shop", "shop-dev", "none"] {
            for used_first in [true, false] {
                let mut want = all.clone();
                want.sort_by_cached_key(TableRef::full);
                want.sort_by_key(|r| {
                    let (used, other) = (i64::from(c.usage.get(r).copied().unwrap_or(0)), i64::from(r.project != own));
                    if used_first { (-used, other) } else { (other, -used) }
                });
                let n = c.names(own, used_first);
                assert_eq!(n.len(), want.len());
                (0..n.len()).for_each(|i| assert_eq!(n.get(i), want[i], "{own} {used_first} {i}"));
            }
        }
    }

    #[test]
    fn lists_put_used_tables_first_then_the_own_project() {
        let t = |id: &str| TableItem { id: id.into(), rows: 2, ..Default::default() };
        let mut c = Catalog::default();
        c.put_tables("b", "y", vec![t("two"), t("one"), t("ev_20260101"), t("ev_20260102"), t("ev_20260103")]);
        c.put_tables("a", "x", vec![t("k"), t("l")]);
        c.put_tables("own", "z", vec![t("m"), t("n")]);
        for (r, n) in [(TableRef::new("a", "x", "l"), 5), (TableRef::new("own", "z", "n"), 5), (TableRef::new("b", "y", "ev_*"), 9), (TableRef::new("a", "gone", "t"), 99)] {
            c.usage.insert(r, n);
        }
        let labels = |n: &Names| (0..n.len()).map(|i| n.label(i).to_string()).collect::<Vec<_>>();
        let n = c.names("own", true);
        assert_eq!(labels(&n), ["b.y.ev_*", "z.n", "a.x.l", "z.m", "a.x.k", "b.y.one", "b.y.two"]);
        assert_eq!((n.full(1), n.short(0), n.get(0)), ("own.z.n", "y.ev_*", TableRef::new("b", "y", "ev_*")));
        assert_eq!(c.listed(&n.get(0)).unwrap().rows, 6, "a folded one adds up its shards");
        assert_eq!(c.listed(&n.get(5)).unwrap().id, "one");
        assert!(c.listed(&TableRef::new("b", "y", "gone")).is_none());
        assert_eq!(labels(&c.names("own", false)), ["z.n", "z.m", "b.y.ev_*", "a.x.l", "a.x.k", "b.y.one", "b.y.two"]);
    }
}
