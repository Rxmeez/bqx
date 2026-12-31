//! Comparing two results: this one with an earlier run of the tab, or with the
//! rows of another tab. See `grid::diff` for how rows are matched.
use super::overlay::{PickItem, PickKind};
use super::state::*;
use super::{App, Focus, Msg, Tone};
use crate::bq::Client;
use crate::bq::client::Source;
use crate::bq::types::Field;
use crate::grid::diff::{self, Side};
use crate::grid::frame::Frame;
use crate::grid::sheet::Sheet;
use crate::ui::fx::What;
use crate::util;
use futures::StreamExt;
use std::collections::VecDeque;
use std::sync::Arc;

/// The rows of a result as they came, without what was done to them since.
#[derive(Clone)]
pub struct Rows {
    pub frame: Arc<Frame>,
    pub fields: Arc<Vec<Field>>,
    pub source: Option<Source>,
    pub total: u64,
}

/// A result this tab showed before.
pub struct Past {
    pub id: u64,
    pub sql: String,
    pub at: i64,
    pub rows: Rows,
}

/// Earlier results kept for each tab, and the memory they may take.
const KEEP: usize = 8;
const KEEP_BYTES: usize = 100 << 20;

impl Rows {
    /// Under filters, counts and slices lies the result itself.
    fn of(g: &Grid) -> Self {
        let mut g = g;
        while let Some(p) = &g.parent {
            g = p;
        }
        Self { frame: g.sheets[0].frame.clone(), fields: g.fields.clone(), source: g.source.clone(), total: g.total.max(g.loaded()) }
    }

    fn shares_a_column(&self, o: &Self) -> bool {
        self.fields.iter().any(|a| o.fields.iter().any(|b| a.name.eq_ignore_ascii_case(&b.name)))
    }

    /// The first `to` rows, loading what is missing. False when that failed.
    async fn load(self, bq: Client, to: u64) -> (Arc<Frame>, bool) {
        let mut frame = self.frame;
        let from = frame.len as u64;
        // Columns split out of a STRUCT come last, and new pages lack them.
        if frame.cols.len() > self.fields.len() {
            let f = Arc::make_mut(&mut frame);
            f.cols.truncate(self.fields.len());
            f.fields.truncate(self.fields.len());
        }
        if let Some(src) = self.source.filter(|_| from < to) {
            let f = Arc::make_mut(&mut frame);
            let mut s = bq.rows_stream(src, self.fields, from, to);
            while let Some((_, page, _)) = s.next().await {
                match page {
                    Ok((p, _)) => f.append(p),
                    Err(_) => return (frame, false),
                }
            }
        }
        (frame, true)
    }
}

/// Keeps a result that is about to be replaced.
fn keep(past: &mut VecDeque<Past>, new: Past) {
    past.push_front(new);
    let mut bytes = 0;
    // The last one always stays, however large.
    let fit = past.iter().take(KEEP).take_while(|p| {
        bytes += p.rows.frame.bytes();
        bytes <= KEEP_BYTES
    });
    let n = fit.count().max(1);
    past.truncate(n);
}

impl QueryTab {
    /// Opened from a step of the AI, unchanged, and without a result so far.
    pub fn waits_for_step(&self) -> bool {
        self.grid.is_none() && !matches!(self.state, RunState::Running { .. }) && self.step.as_ref().is_some_and(|s| s.sql == self.statement_text().trim_end_matches([';', ' ', '\n']))
    }

    /// Takes the result off the screen, and keeps it to compare with.
    pub fn retire(&mut self) {
        if let Some(g) = self.grid.take() {
            keep(&mut self.past, Past { id: self.run_id, sql: self.sql.clone(), at: self.at, rows: Rows::of(&g) });
        }
    }
}

impl App {
    /// Opens the comparison with the last run, or switches sides in one.
    pub(super) fn compare(&mut self) {
        self.focus = Focus::Results;
        let Some(g) = self.grid() else {
            return self.toast(Tone::Info, "Run a query first. Run it again after a change, and C compares the two results");
        };
        if g.top().diff.is_some() {
            g.top().flip();
            return self.show(What::Changes);
        }
        let now = Rows::of(g);
        let last = self.q().and_then(|q| q.past.iter().find(|p| p.rows.shares_a_column(&now)).map(|p| p.id));
        match last {
            Some(id) => self.compare_with(id),
            None => self.compare_menu(),
        }
    }

    /// Lists every result this one can be compared with.
    pub(super) fn compare_menu(&mut self) {
        let here = self.tab().id;
        let Some(now) = self.grid().map(|g| Rows::of(g)) else { return self.compare() };
        let size = |r: &Rows| format!("{} row{}", util::count(r.total), if r.total == 1 { "" } else { "s" });
        let mut items = vec![];
        if let Some(q) = self.q() {
            for p in q.past.iter().filter(|p| p.rows.shares_a_column(&now)) {
                items.push(PickItem { label: util::one_line(&p.sql, 4000), right: format!("{} · {}", size(&p.rows), util::ago(p.at)), icon: "↺", id: p.id as usize, kind: PickKind::Compare, ..Default::default() });
            }
        }
        for t in self.tabs.iter_mut().filter(|t| t.id != here && !matches!(t.kind, TabKind::Catalog(_))) {
            let Some(r) = t.grid().map(|g| Rows::of(g)).filter(|r| r.shares_a_column(&now)) else { continue };
            items.push(PickItem { label: t.title.clone(), detail: "in another tab".into(), right: size(&r), icon: "▪", id: t.id as usize, kind: PickKind::Compare, ..Default::default() });
        }
        if items.is_empty() {
            return self.toast(Tone::Info, "Nothing to compare with yet. Change the query and run it again, or open another result in a tab");
        }
        self.pick(PickKind::Compare, items);
    }

    /// Compares with a past result or a tab; ids are never used twice.
    pub(super) fn compare_with(&mut self, other: u64) {
        let past = self.q().and_then(|q| q.past.iter().find(|p| p.id == other)).map(|p| (p.rows.clone(), "Before".to_string()));
        let tab = self.tabs.iter_mut().find(|t| t.id == other);
        let theirs = tab.and_then(|t| {
            let name = t.title.clone();
            t.grid().map(|g| (Rows::of(g), name))
        });
        let mine = if past.is_some() { "After".into() } else { self.tab().title.clone() };
        let Some((old, name)) = past.or(theirs) else {
            return self.toast(Tone::Info, "That result is gone");
        };
        let (id, tab, bq) = (self.id(), self.tab().id, self.bq.clone());
        let Some(g) = self.grid() else { return };
        let new = Rows::of(g);
        let root = &g.sheets[0];
        let pins: Vec<String> = root.cols.iter().filter(|c| c.pinned).map(|c| root.frame.fields[c.src].name.clone()).collect();
        // What is quick and free to load is loaded; of the rest, as much on both sides.
        let most = old.frame.len.max(new.frame.len) as u64;
        let upto = |r: &Rows| {
            let quick = super::slice::quick(r.frame.bytes() as u64 / r.frame.len.max(1) as u64, r.total);
            if quick { r.total } else { r.total.min(most) }
        };
        let (a, b) = (upto(&old), upto(&new));
        g.counting = Some(Aside { id, depth: g.sheets.len(), version: None, what: format!("comparing {} rows with {}", util::count(b), util::count(a)), step: None });
        self.focus = Focus::Results;
        self.spawn(|tx| async move {
            let (totals, bq2) = ((old.total, new.total), bq.clone());
            let ((a, ok_a), (b, ok_b)) = futures::join!(old.load(bq, a), new.load(bq2, b));
            let work = move || {
                let side = |name, f, total| Side { name, frame: f, total };
                diff::compare(&side(name, a, totals.0), &side(mine, b, totals.1), &pins).map(Box::new)
            };
            if let Ok(res) = tokio::task::spawn_blocking(work).await {
                _ = tx.send(Msg::Compared { tab, id, res, failed: !(ok_a && ok_b) });
            }
        });
    }

    pub(super) fn compared(&mut self, tab: u64, id: u64, res: Result<Box<Sheet>, String>, failed: bool) {
        let Some(g) = self.tab_grid(tab) else { return };
        let Some(a) = g.counting.take_if(|a| a.id == id) else { return };
        if a.depth != g.sheets.len() {
            return;
        }
        let s = match res {
            Ok(s) => s,
            Err(e) => return self.toast(Tone::Warn, e),
        };
        let Some(d) = &s.diff else { return };
        let partial = d.part.iter().any(|p| p.is_some());
        let note = if failed {
            Some((Tone::Warn, "Some rows could not be loaded, so rows may look added or removed that are not".to_string()))
        } else if partial {
            Some((Tone::Warn, "Only the first rows of each result are compared, so rows may look added or removed that are not. Space c q compares every row in BigQuery".into()))
        } else if !d.differs() {
            let of = if d.lost + d.gained > 0 { ", in the columns both have" } else { "" };
            Some((Tone::Good, format!("No differences in {} rows{of}", util::count(d.same as u64))))
        } else if matches!(d.by, diff::By::Position | diff::By::Whole) && s.frame.len > 1 {
            let how = if d.by == diff::By::Position { "by row number" } else { "only when equal" };
            Some((Tone::Info, format!("No column names each row, so rows are matched {how}. To choose: q, pin key columns with P, then C")))
        } else {
            None
        };
        g.sheets.push(*s);
        if let Some((tone, m)) = note {
            self.toast(tone, m);
        }
    }
}
