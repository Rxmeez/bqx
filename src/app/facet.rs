//! Checkbox Facet Filter overlay (`I` / `Space d F`) & Copy-As menu (`Y` / `Space y a`).
//! Computes instant distinct value counts for the active column, supports fuzzy
//! search + multi-select checkboxes, and emits an undoable `Op::OneOf` filter.
use super::overlay::Input;
use crate::grid::sheet::{Filter, Op, Sheet};
use std::collections::{HashMap, HashSet};

pub const COPY_AS_FORMATS: &[(&str, char, &str, &str)] = &[
    ("markdown", 'm', "Markdown table", "Slack, GitHub PRs, Notion"),
    ("in", 'i', "SQL IN (…) list", "Active column values for WHERE col IN (…)"),
    ("unnest", 'u', "SQL UNNEST CTE", "Pasteable BigQuery WITH slice AS (SELECT * FROM UNNEST(…))"),
    ("csv", 'c', "CSV", "RFC-4180 comma-separated values"),
    ("json", 'j', "JSON array", "Array of JSON objects ([{…}])"),
    ("tsv", 't', "TSV", "Tab-separated (paste straight into Sheets / Excel)"),
];

#[derive(Clone, Debug)]
pub struct FacetEntry {
    /// `None` represents SQL `NULL`.
    pub value: Option<String>,
    pub count: usize,
    pub checked: bool,
}

pub struct FacetState {
    pub col: usize,
    pub col_name: String,
    pub total_rows: usize,
    pub total_distinct: usize,
    pub entries: Vec<FacetEntry>,
    pub view: Vec<usize>,
    pub sel: usize,
    pub top: usize,
    pub filter: Input,
}

impl FacetState {
    /// Builds instant facet counts from the active column of `sheet`.
    pub fn from_sheet(sheet: &Sheet, col: usize) -> Self {
        let col_name = sheet.frame.fields.get(col).map_or_else(String::new, |f| f.name.clone());
        let c = &sheet.frame.cols[col];
        let mut counts: HashMap<Option<String>, usize> = HashMap::new();
        let mut buf = String::new();
        for &r in &sheet.rows {
            let ri = r as usize;
            let key = if c.is_null(ri) {
                None
            } else if let Some(s) = c.str(ri) {
                Some(s.to_string())
            } else {
                buf.clear();
                c.write(ri, &mut buf);
                Some(buf.clone())
            };
            *counts.entry(key).or_insert(0) += 1;
        }

        // Pre-check existing `Op::OneOf` filter values on this column if present.
        let existing: Option<(HashSet<String>, bool)> = sheet.filters.iter().rev().find_map(|f| {
            if f.col == col
                && let Op::OneOf { vals, include_null } = &f.op
            {
                return Some((vals.iter().cloned().collect(), *include_null));
            }
            None
        });

        let total_distinct = counts.len();
        let mut pairs: Vec<(Option<String>, usize)> = counts.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pairs.truncate(500);

        let entries: Vec<FacetEntry> = pairs
            .into_iter()
            .map(|(value, count)| {
                let checked = match &existing {
                    Some((set, inc_null)) => match &value {
                        Some(v) => set.contains(v),
                        None => *inc_null,
                    },
                    None => false,
                };
                FacetEntry { value, count, checked }
            })
            .collect();
        let view = (0..entries.len()).collect();
        Self {
            col,
            col_name,
            total_rows: sheet.rows.len(),
            total_distinct,
            entries,
            view,
            sel: 0,
            top: 0,
            filter: Input::default(),
        }
    }

    pub fn refilter(&mut self) {
        let q = self.filter.text.trim().to_ascii_lowercase();
        if q.is_empty() {
            self.view = (0..self.entries.len()).collect();
        } else {
            self.view = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    let lbl = e.value.as_deref().unwrap_or("null");
                    lbl.to_ascii_lowercase().contains(&q)
                })
                .map(|(i, _)| i)
                .collect();
        }
        self.sel = self.sel.min(self.view.len().saturating_sub(1));
        self.top = self.top.min(self.sel);
    }

    pub fn toggle(&mut self, view_idx: usize) {
        if let Some(&idx) = self.view.get(view_idx)
            && let Some(e) = self.entries.get_mut(idx)
        {
            e.checked = !e.checked;
        }
    }

    pub fn select_visible(&mut self, checked: bool) {
        for &idx in &self.view {
            if let Some(e) = self.entries.get_mut(idx) {
                e.checked = checked;
            }
        }
    }

    pub fn checked_count(&self) -> usize {
        self.entries.iter().filter(|e| e.checked).count()
    }

    pub fn build_filter(&self) -> Option<Filter> {
        let mut vals = Vec::new();
        let mut include_null = false;
        for e in &self.entries {
            if !e.checked {
                continue;
            }
            match &e.value {
                Some(v) => vals.push(v.clone()),
                None => include_null = true,
            }
        }
        if vals.is_empty() && !include_null {
            return None;
        }
        let val = vals.first().cloned().unwrap_or_default();
        Some(Filter { col: self.col, op: Op::OneOf { vals, include_null }, val })
    }
}
