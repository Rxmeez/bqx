//! Everything known about projects, datasets and tables. Filled from the disk
//! cache at startup and refreshed in the background.
use crate::bq::types::*;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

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
}

impl Catalog {
    pub fn fields(&self, r: &TableRef) -> Option<&[Field]> {
        self.infos.get(r).map(|i| i.fields.as_slice())
    }

    pub fn knows(&self, project: &str) -> bool {
        self.projects.iter().chain(&self.extra).any(|p| p == project)
    }

    pub fn each_table(&self) -> impl Iterator<Item = (TableRef, &TableItem)> {
        self.tables.iter().flat_map(|((p, d), ts)| ts.iter().map(move |t| (TableRef::new(p, d, &t.id), t)))
    }

    /// Every table, with date-sharded ones folded into `name_*`.
    pub fn each_listed(&self) -> impl Iterator<Item = (TableRef, Cow<'_, TableItem>)> {
        self.tables.iter().flat_map(|((p, d), ts)| fold_shards(ts).into_iter().map(move |t| (TableRef::new(p, d, &t.id), t)))
    }

    /// The newest shard behind `name_*`; any other table is itself.
    pub fn concrete(&self, r: &TableRef) -> TableRef {
        let Some(stem) = r.table.strip_suffix('*') else { return r.clone() };
        let ts = self.tables.get(&(r.project.clone(), r.dataset.clone()));
        let last = ts.into_iter().flatten().filter(|t| shard(&t.id) == Some(stem)).map(|t| &t.id).max();
        last.map_or_else(|| r.clone(), |t| TableRef::new(&r.project, &r.dataset, t))
    }

    /// Stores a fresh listing without losing the sizes already known.
    pub fn put_tables(&mut self, p: &str, d: &str, mut v: Vec<TableItem>) {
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
        let toks = crate::sql::lex(sql);
        for t in crate::sql::scope::Ctx::new(sql, &toks, (0, sql.len()), project).tables() {
            *self.usage.entry(t).or_default() += runs;
        }
    }
}

/// `events_` for `events_20260131`.
fn shard(id: &str) -> Option<&str> {
    let at = id.len().checked_sub(8)?;
    let (stem, day) = (id.get(..at)?, id.get(at..)?);
    let date = day.bytes().all(|b| b.is_ascii_digit()) && (day.starts_with("19") || day.starts_with("20"));
    (date && !stem.is_empty()).then_some(stem)
}

pub fn fold_shards(ts: &[TableItem]) -> Vec<Cow<'_, TableItem>> {
    let mut n: HashMap<&str, u32> = HashMap::new();
    ts.iter().filter_map(|t| shard(&t.id)).for_each(|s| *n.entry(s).or_default() += 1);
    n.retain(|_, n| *n > 2);
    if n.is_empty() {
        return ts.iter().map(Cow::Borrowed).collect();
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
}
