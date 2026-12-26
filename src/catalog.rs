//! Everything known about projects, datasets and tables. Filled from the disk
//! cache at startup and refreshed in the background.
use crate::bq::types::*;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Catalog {
    pub projects: Vec<String>,
    pub datasets: HashMap<String, Vec<Dataset>>,
    /// Keyed by `(project, dataset)`.
    pub tables: HashMap<(String, String), Vec<TableItem>>,
    pub infos: HashMap<TableRef, Arc<TableInfo>>,
    /// How often each table appears in the query history.
    pub usage: HashMap<TableRef, u32>,
}

impl Catalog {
    pub fn fields(&self, r: &TableRef) -> Option<&[Field]> {
        self.infos.get(r).map(|i| i.fields.as_slice())
    }

    pub fn each_table(&self) -> impl Iterator<Item = (TableRef, &TableItem)> {
        self.tables.iter().flat_map(|((p, d), ts)| ts.iter().map(move |t| (TableRef::new(p, d, &t.id), t)))
    }

    pub fn note_usage(&mut self, sql: &str, project: &str, runs: u32) {
        let toks = crate::sql::lex(sql);
        for t in crate::sql::scope::Ctx::new(sql, &toks, (0, sql.len()), project).tables() {
            *self.usage.entry(t).or_default() += runs;
        }
    }
}
