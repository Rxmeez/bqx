//! One grid, two engines. An operation on rows that are not all here either
//! loads the rest first (when that is quick and free) or runs in BigQuery,
//! after showing its price. The result opens on top; `q` goes back.
use super::overlay::Overlay;
use super::state::*;
use super::{Action, App, FIRST_PAGE, Msg, Tone};
use crate::bq::client::{FirstPage, Source};
use crate::bq::types::*;
use crate::grid::BIG;
use crate::grid::chart::{self, Spec};
use crate::grid::ops;
use crate::grid::remote::{self, Remote};
use crate::grid::sheet::{Filter, Kind, Op, Sheet, Sort};
use crate::ui::fx::What;
use crate::util;
use anyhow::Result;
use ratatui::crossterm::event::KeyEvent;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub enum Slice {
    Filter(Vec<Filter>),
    Sort(Sort),
    Freq,
    Group,
    Describe,
    Chart(Box<Spec>),
    /// Repeats the filters and sorts already on screen over every row.
    Again,
}

/// The choice between engines, with the price of the exact one.
pub struct Scope {
    pub op: Slice,
    pub title: String,
    pub key: u64,
    /// Every row in BigQuery, rather than the loaded ones.
    pub all: bool,
    pub price: Option<Result<u64, String>>,
    pub sql: String,
    /// Enter was pressed; run as soon as the price is known.
    pub go: bool,
    /// A price above the limit was shown and accepted once.
    pub armed: bool,
    pub loaded: u64,
    pub total: u64,
}

/// A slice being computed by BigQuery.
pub struct Slicing {
    pub key: u64,
    pub since: Instant,
    pub job: Option<JobId>,
    pub cancel: bool,
    pub what: String,
    pub(super) child: (Remote, String, Kind, bool),
    /// The order of the rows to come, by the names of their columns.
    sorts: Vec<(String, bool)>,
    pub(super) chart: Option<Box<Spec>>,
}

/// Loading this many rows takes a moment and is free, so nobody is asked.
const QUICK_ROWS: u64 = 300_000;
const QUICK_BYTES: u64 = 150 << 20;

pub fn quick(per_row: u64, total: u64) -> bool {
    total <= QUICK_ROWS && per_row * total <= QUICK_BYTES
}

impl App {
    pub(super) fn slice(&mut self, op: Slice) {
        let tab = self.tab().id;
        let Some(g) = self.grid() else { return };
        let root = g.sheets.len() == 1 && g.sheets[0].selected.is_empty();
        if !root || g.whole() || g.source.is_none() || (g.loaded_only && op != Slice::Again) {
            return self.slice_here(op);
        }
        let per_row = g.sheets[0].frame.bytes() as u64 / g.loaded().max(1);
        if !g.truncated && quick(per_row, g.total) {
            g.pending = Some((op, g.sheets[0].col));
            return self.load_rows(tab, u64::MAX);
        }
        let key = self.id();
        let Some(g) = self.grid() else { return };
        g.loaded_only = false;
        let title = describe(&op, g.top());
        let (loaded, total) = (g.loaded(), g.total);
        self.overlay = Some(Overlay::Scope(Box::new(Scope { op, title, key, all: true, price: None, sql: String::new(), go: false, armed: false, loaded, total })));
        self.price(key);
    }

    /// Runs an operation on the loaded rows.
    pub(super) fn slice_here(&mut self, op: Slice) {
        let Some(g) = self.grid() else { return };
        let s = g.top();
        match op {
            Slice::Filter(v) if v.iter().all(|f| s.filters.contains(f)) => {}
            Slice::Filter(v) => {
                // Patterns take their time with long texts.
                let pattern = v.iter().any(|f| matches!(f.op, Op::Regex | Op::NotRegex));
                let sorted = !s.sorts.is_empty();
                self.arrange_as(if sorted { "sorting" } else { "filtering" }, sorted || pattern, move |s| {
                    s.mark(false);
                    v.iter().for_each(|f| s.add_filter(f.clone()));
                });
            }
            Slice::Sort(by) => self.arrange(true, move |s| {
                s.mark(true);
                s.sort(by);
            }),
            Slice::Freq => self.derive_big(ops::freq),
            Slice::Group => self.derive_big(ops::group),
            Slice::Describe => self.derive_big(|s| Some(ops::describe(s))),
            Slice::Chart(p) => self.derive_big(move |s| chart::build(s, &p)),
            Slice::Again => {
                let sorted = !s.sorts.is_empty();
                self.arrange(sorted, Sheet::rebuild);
            }
        }
    }

    /// Changes the order or filters of the sheet on screen, on another thread
    /// when that means sorting many rows. The old view stays until then.
    pub(super) fn arrange(&mut self, sorts: bool, f: impl Fn(&mut Sheet) + Send + Sync + 'static) {
        self.arrange_as("sorting", sorts, f);
    }

    fn arrange_as(&mut self, what: &str, slow: bool, f: impl Fn(&mut Sheet) + Send + Sync + 'static) {
        let (id, tab) = (self.id(), self.tab().id);
        let Some(g) = self.grid() else { return };
        // Arriving pages would outdate the answer over and over.
        if !slow || g.loading || g.top().frame.len < BIG {
            return f(g.top());
        }
        let step: Step = Arc::new(f);
        let what = format!("{what} {} rows", util::count(g.top().frame.len as u64));
        g.counting = Some(Aside { id, depth: g.sheets.len(), version: Some(g.top().version), what, step: Some((step.clone(), vec![])) });
        let mut s = g.top().clone();
        self.spawn(|tx| async move {
            let done = tokio::task::spawn_blocking(move || {
                step(&mut s);
                s
            });
            if let Ok(s) = done.await {
                _ = tx.send(Msg::Derived { tab, id, sheet: Some(Box::new(s)) });
            }
        });
    }

    /// Keeps a key for when the rows are in their new order.
    pub(super) fn hold(&mut self, k: KeyEvent) -> bool {
        let Some((_, keys)) = self.grid().and_then(|g| g.counting.as_mut()?.step.as_mut()) else { return false };
        keys.push(k);
        true
    }

    /// Derives a sheet, on another thread when there are many rows. Any step
    /// taken in the meantime makes the answer stale.
    fn derive_big(&mut self, f: impl Fn(&Sheet) -> Option<Sheet> + Send + 'static) {
        let id = self.id();
        let tab = self.tab().id;
        let Some(g) = self.grid() else { return };
        if g.top().rows.len() < BIG {
            return self.derive(f);
        }
        let what = format!("counting {} rows", util::count(g.top().rows.len() as u64));
        g.counting = Some(Aside { id, depth: g.sheets.len(), version: Some(g.top().version), what, step: None });
        let s = g.top().clone();
        self.spawn(|tx| async move {
            if let Ok(s) = tokio::task::spawn_blocking(move || f(&s)).await {
                _ = tx.send(Msg::Derived { tab, id, sheet: s.map(Box::new) });
            }
        });
    }

    pub(super) fn derived(&mut self, tab: u64, id: u64, sheet: Option<Box<Sheet>>) {
        let Some(g) = self.tab_grid(tab) else { return };
        let Some(a) = g.counting.take_if(|a| a.id == id) else { return };
        if let Some((step, keys)) = a.step {
            if g.sheets.len() != a.depth {
                return;
            }
            match sheet.filter(|_| Some(g.top().version) == a.version) {
                Some(s) => g.top().adopt(*s),
                // Rows arrived meanwhile.
                None => step(g.top()),
            }
            if self.tab().id == tab && self.focus == Focus::Results {
                keys.into_iter().for_each(|k| self.grid_key(k));
            }
            return;
        }
        if let Some(s) = sheet.filter(|_| g.sheets.len() == a.depth && Some(g.top().version) == a.version) {
            if g.top().chart.is_some() && s.chart.is_some() { super::chart::swap(g.top(), *s) } else { g.sheets.push(*s) }
        }
    }

    /// Writes the SQL for `op` and asks BigQuery what it would scan.
    fn price(&mut self, key: u64) {
        let Some(Overlay::Scope(o)) = &self.overlay else { return };
        let op = o.op.clone();
        let tab = self.tab().id;
        let project = self.bill_to();
        let Some(g) = self.grid() else { return };
        let (remote, _, _) = plan(g, &op);
        let write = writer(g, &op, remote.clone());
        let (bq, o) = (self.bq.clone(), self.opts(vec![]));
        self.spawn(|tx| async move {
            let res = async {
                // The answer of a finished query is a table for 24 hours.
                let table = bq.stored(&remote.base).await?.ok_or_else(|| anyhow::anyhow!("The stored result has expired. Run the query again"))?;
                let sql = write(&format!("`{}`", table.full()), false);
                let d = bq.dry_run(&project, &sql, &o).await?;
                let big = d.bytes > remote::MAX_ANSWER;
                anyhow::Ok((if big { write(&format!("`{}`", table.full()), true) } else { sql }, d.bytes))
            }
            .await;
            _ = tx.send(Msg::Priced { tab, key, res });
        });
    }

    pub(super) fn bill_to(&mut self) -> String {
        let p = self.project.clone();
        self.q().map_or(p, |q| q.project.clone())
    }

    pub(super) fn priced(&mut self, key: u64, res: Result<(String, u64)>) {
        let Some(Overlay::Scope(o)) = &mut self.overlay else { return };
        if o.key != key {
            return;
        }
        match res {
            Ok((sql, n)) => {
                o.sql = sql;
                o.price = Some(Ok(n));
                if o.go {
                    self.accept_scope();
                }
            }
            Err(e) => {
                o.go = false;
                o.price = Some(Err(e.to_string()));
            }
        }
    }

    pub(super) fn accept_scope(&mut self) {
        let (usd, limit) = (self.cfg.usd_per_tib, self.cfg.confirm_above_usd);
        let Some(Overlay::Scope(o)) = &mut self.overlay else { return };
        if !o.all {
            let op = o.op.clone();
            self.overlay = None;
            if let Some(g) = self.grid() {
                g.loaded_only = true;
                if let Some(d) = g.drilled.take() {
                    let at = g.sheets[0].steps();
                    g.trail.push((d, at, 1));
                }
            }
            return self.slice_here(op);
        }
        match &o.price {
            None => o.go = true,
            Some(Err(_)) => {}
            Some(Ok(n)) if util::cost(*n, usd) > limit && !o.armed => (o.armed, o.go) = (true, false),
            Some(Ok(_)) => {
                let (op, sql) = (o.op.clone(), std::mem::take(&mut o.sql));
                self.overlay = None;
                self.slice_there(&op, sql);
            }
        }
    }

    /// Opens the SQL of the pending operation as a query of its own.
    pub(super) fn scope_as_query(&mut self) {
        let Some(Overlay::Scope(o)) = &mut self.overlay else { return };
        if o.sql.is_empty() {
            return;
        }
        let sql = std::mem::take(&mut o.sql);
        let op = o.op.clone();
        self.overlay = None;
        let stored = self.grid().is_some_and(|g| matches!(plan(g, &op).0.base, Source::Job(_)));
        let tab = self.tab().id;
        self.undrill(tab);
        self.new_query(&if stored { with_result(&sql) } else { sql }, None);
        self.focus = Focus::Editor;
    }

    fn slice_there(&mut self, op: &Slice, sql: String) {
        let (tab, key, project) = (self.tab().id, self.id(), self.bill_to());
        let Some(g) = self.grid() else { return };
        let (remote, title, kind) = plan(g, op);
        let s = &g.sheets[0];
        let sorts = if let Slice::Sort(by) = op { s.keys_after(*by) } else { s.sorts.clone() };
        let sorts = sorts.into_iter().map(|(c, desc)| (s.frame.fields[c].name.clone(), desc)).collect();
        let cut = kind == Kind::Data && sql.ends_with(&format!("\nlimit {}", remote::TOP));
        g.slicing = Some(Slicing { key, since: Instant::now(), job: None, cancel: false, what: title.clone(), child: (remote, title, kind, cut), sorts, chart: if let Slice::Chart(p) = op { Some(p.clone()) } else { None } });
        let whole = matches!(op, Slice::Chart(_));
        self.focus = Focus::Results;
        let (bq, mut o) = (self.bq.clone(), self.opts(vec![]));
        o.slice = true;
        self.spawn(|tx| async move {
            let res = async {
                let s = bq.start(&project, &sql, &o, FIRST_PAGE).await?;
                let mut p = match s.first {
                    Some(p) => p,
                    None => {
                        _ = tx.send(Msg::SliceJob { tab, key, job: s.job.clone() });
                        bq.wait(&s.job, FIRST_PAGE).await?
                    }
                };
                // A chart needs every point.
                let have = p.frame.len as u64;
                if whole && have < p.total {
                    let fields = Arc::new(p.frame.fields.clone());
                    p.frame.append(bq.rows(&Source::Job(s.job.clone()), &fields, have, p.total - have).await?.0);
                }
                anyhow::Ok((s.job, p))
            }
            .await;
            _ = tx.send(Msg::Sliced { tab, key, res });
        });
    }

    fn slicing_grid(&mut self, tab: u64, key: u64) -> Option<&mut Grid> {
        self.tab_grid(tab).filter(|g| g.slicing.as_ref().is_some_and(|s| s.key == key))
    }

    pub(super) fn slice_job(&mut self, tab: u64, key: u64, job: JobId) {
        let Some(s) = self.slicing_grid(tab, key).and_then(|g| g.slicing.as_mut()) else { return self.send_cancel(job) };
        s.job = Some(job.clone());
        if s.cancel {
            self.cancel_slice(tab);
        }
    }

    /// Returns whether there was anything to cancel.
    pub(super) fn cancel_slice(&mut self, tab: u64) -> bool {
        let Some(g) = self.tab_grid(tab) else { return false };
        let Some(s) = &mut g.slicing else { return false };
        s.cancel = true;
        // Without a job id yet, `slice_job` finishes the cancellation.
        if let Some(j) = s.job.take() {
            g.slicing = None;
            self.undrill(tab);
            self.send_cancel(j);
        }
        true
    }

    pub(super) fn sliced(&mut self, tab: u64, key: u64, res: Result<(JobId, FirstPage)>) {
        let auto = self.cfg.autoload_rows;
        let Some(g) = self.slicing_grid(tab, key) else { return };
        let Some(s) = g.slicing.take() else { return };
        let ms = s.since.elapsed().as_millis() as i64;
        match res {
            Ok((job, p)) => {
                let facts = format!("{}: {} row{}", s.what, util::short_count(p.total), if p.total == 1 { "" } else { "s" });
                let ((mut remote, title, kind, cut), sorts) = (s.child, s.sorts);
                if let Some(spec) = s.chart {
                    let took = s.since.elapsed().as_millis() as i64;
                    let Some(sheet) = super::chart::from_sums(p.frame, &spec, &g.sheets[0]) else {
                        self.undrill(tab);
                        return self.toast(Tone::Info, "There is nothing to draw in these columns");
                    };
                    let n = sheet.frame.len as u64;
                    let mut child = Grid::new(sheet, None, n, key);
                    (child.took, child.truncated, child.remote) = (took, cut && p.total >= remote::TOP, Some(remote));
                    let parent = std::mem::replace(g, child);
                    g.parent = Some(Box::new(parent));
                    self.ended_well(tab, key, facts, ms);
                    return self.fetch_job_info(tab, key, job);
                }
                let aggregate = kind != Kind::Data;
                let truncated = cut && p.total >= remote::TOP;
                if aggregate || (!truncated && remote.order.is_empty()) {
                    // The whole answer is stored and smaller, so the next step reads that.
                    remote = Remote { steps: remote.steps, ..Remote::new(Source::Job(job.clone())) };
                }
                let mut child = Grid::new(Sheet::new(title, kind, Arc::new(p.frame)), Some(Source::Job(job.clone())), p.total, key);
                // Stay on the same column, with the same ones pinned.
                let old = &g.sheets[0];
                let name = |c: usize| &old.frame.fields[c].name;
                let at = old.src().map(name);
                let pins: Vec<_> = old.cols.iter().filter(|c| c.pinned).map(|c| name(c.src)).collect();
                if !aggregate {
                    let s = child.top();
                    let f = s.frame.clone();
                    s.cols.iter_mut().for_each(|c| c.pinned = pins.contains(&&f.fields[c.src].name));
                    if let Some(c) = f.fields.iter().position(|x| Some(&x.name) == at) {
                        s.goto_src(c);
                    }
                    // The rows come sorted. The marks say so, and the next key adds to them.
                    let keys = sorts.iter().map(|(n, desc)| Some((f.fields.iter().position(|x| x.name == *n)?, *desc)));
                    s.sorts = keys.collect::<Option<_>>().unwrap_or_default();
                }
                child.took = s.since.elapsed().as_millis() as i64;
                child.truncated = truncated;
                child.remote = Some(remote);
                // After a drill-down, `q` leads back to the count.
                self.undrill(tab);
                let Some(g) = self.tab_grid(tab) else { return };
                let parent = std::mem::replace(g, child);
                g.parent = Some(Box::new(parent));
                self.ended_well(tab, key, facts, ms);
                self.fetch_job_info(tab, key, job);
                self.load_rows(tab, auto);
                if self.tab().id == tab {
                    self.show(What::Rows(tab));
                }
            }
            Err(e) => {
                self.undrill(tab);
                self.toast(Tone::Bad, e.to_string());
                if self.long(ms) && !s.cancel {
                    self.tell(tab, false, util::one_line(&e.to_string(), 160));
                }
            }
        }
    }

    /// Goes into the rows behind a count. The count comes back if that is
    /// cancelled or fails.
    pub(super) fn drill(&mut self, picked: Vec<Filter>) {
        let Some(g) = self.grid() else { return };
        let left = if g.sheets.len() > 1 {
            g.sheets.pop().map(|s| Drilled::Sheet(Box::new(s)))
        } else {
            g.parent.take().map(|p| Drilled::Grid(Box::new(std::mem::replace(g, *p))))
        };
        if left.is_none() {
            return;
        }
        let (before, depth) = self.grid().map_or((0, 1), |g| (g.top().steps(), g.sheets.len()));
        self.slice(Slice::Filter(picked));
        let asking = matches!(self.overlay, Some(Overlay::Scope(_)));
        if let Some(g) = self.grid() {
            match left {
                left if asking => g.drilled = left,
                Some(l) => g.trail.push((l, before, depth)),
                None => {}
            }
        }
    }

    /// Returns to where a drill-down started.
    pub(super) fn undrill(&mut self, tab: u64) {
        let Some(g) = self.tab_grid(tab) else { return };
        match g.drilled.take() {
            Some(Drilled::Sheet(s)) => g.sheets.push(*s),
            Some(Drilled::Grid(c)) => {
                let parent = std::mem::replace(g, *c);
                g.parent = Some(Box::new(parent));
            }
            None => {}
        }
    }

    /// `u`: takes back the last filter, sort or drill-down, and never leaves
    /// a view otherwise.
    pub(super) fn grid_undo(&mut self) {
        let Some(g) = self.grid() else { return };
        if g.reading() || self.stop_counting() {
            return;
        }
        let Some(g) = self.grid() else { return };
        if g.drilled_to().is_some_and(|at| g.top().steps() <= at + 1) {
            self.leave_drill();
        } else if g.top().undo() {
        } else if g.is_step() {
            // A filter or sort that ran in BigQuery is a grid of its own.
            self.leave_grid();
        } else {
            let more = g.inside();
            self.toast(Tone::Info, if more { "Nothing to undo in this view. q leaves it" } else { "Nothing to undo" });
        }
    }

    /// `q`: leaves this view, with all its filters and sorts, for the one it
    /// was opened from. False when this is the first one.
    pub(super) fn grid_back(&mut self) -> bool {
        let Some(g) = self.grid() else { return false };
        if g.reading() {
            self.close_tab();
            return true;
        }
        if self.stop_counting() {
            return true;
        }
        let Some(g) = self.grid() else { return false };
        if g.drilled_to().is_some() {
            self.leave_drill();
        } else if g.sheets.len() > 1 {
            g.sheets.pop();
        } else if g.inside() {
            while self.grid().is_some_and(|g| g.is_step() && g.parent.as_ref().is_some_and(|p| p.is_rows())) {
                self.leave_grid();
                // The rows may have been reached from a count of their own.
                if self.grid().is_some_and(|g| g.drilled_to().is_some()) {
                    self.leave_drill();
                    return true;
                }
            }
            self.leave_grid();
        } else {
            return false;
        }
        true
    }

    /// Gives up on a count or a sort under way. False when there is none, or
    /// when it is the filter of a drill-down, which has to be left as well.
    fn stop_counting(&mut self) -> bool {
        let Some(g) = self.grid() else { return false };
        let drilling = g.drilled_to().is_some_and(|at| g.top().steps() <= at);
        g.counting.take().is_some_and(|a| a.step.is_none() || !drilling)
    }

    /// From the rows behind a count back to the count.
    fn leave_drill(&mut self) {
        let tab = self.tab().id;
        let Some(g) = self.grid() else { return };
        let Some((from, at, _)) = g.trail.pop() else { return };
        g.pending = None;
        g.top().undo_to(at);
        g.drilled = Some(from);
        self.undrill(tab);
    }

    fn leave_grid(&mut self) {
        if let Some(g) = self.grid()
            && let Some(p) = g.parent.take()
        {
            *g = *p;
        }
    }

    pub(super) fn aggregate(&mut self, a: Action) {
        self.slice(match a {
            Action::Freq => Slice::Freq,
            Action::Group => Slice::Group,
            _ => Slice::Describe,
        });
    }
}

/// Names the long temporary table of a stored answer once, at the top.
fn with_result(sql: &str) -> String {
    let Some(table) = sql.split_once("from `").and_then(|x| x.1.split('`').next()) else { return sql.into() };
    let table = format!("`{table}`");
    format!("-- The stored answer of the query; it expires after 24 hours\nwith result as (\n  select * from {table}\n)\n{}", sql.replace(&table, "result"))
}

fn describe(op: &Slice, s: &Sheet) -> String {
    let col = s.src().map(|c| s.frame.fields[c].name.clone()).unwrap_or_default();
    match op {
        Slice::Filter(v) => v.iter().map(|f| f.label(&s.frame)).collect::<Vec<_>>().join(", "),
        Slice::Sort(by) => {
            let keys = s.keys_after(*by).into_iter().map(|(c, desc)| format!("{} {}", s.frame.fields[c].name, if desc { "↓" } else { "↑" }));
            let keys = keys.collect::<Vec<_>>().join(", ");
            if keys.is_empty() { "unsorted".into() } else { keys }
        }
        Slice::Freq => format!("freq {col}"),
        Slice::Group => format!("group {}", group_by(s).iter().map(|&c| s.frame.fields[c].name.as_str()).collect::<Vec<_>>().join(", ")),
        Slice::Describe => "describe".into(),
        Slice::Chart(p) => format!("{} by {}", p.y.map_or("rows", |y| &s.frame.fields[y].name), s.frame.fields[p.x].name),
        Slice::Again => "filters and sort".into(),
    }
}

fn group_by(s: &Sheet) -> Vec<usize> {
    let by: Vec<usize> = s.visible().iter().filter(|&&i| s.cols[i].pinned).map(|&i| s.cols[i].src).collect();
    if by.is_empty() { s.src().into_iter().collect() } else { by }
}

/// The data after `op`, its title and the kind of sheet it makes.
fn plan(g: &Grid, op: &Slice) -> (Remote, String, Kind) {
    let s = &g.sheets[0];
    let fields = &s.frame.fields;
    let mut r = g.remote.clone().unwrap_or_else(|| Remote::new(g.source.clone().expect("only grids with a source are sliced")));
    // Whatever is already on screen applies to the full data too.
    for f in &s.filters {
        r.filter(f, fields);
        r.steps.push(f.label(&s.frame));
    }
    let keys = |v: &[(usize, bool)]| v.iter().map(|&(c, d)| remote::order(&fields[c], d)).collect::<Vec<_>>();
    if !s.sorts.is_empty() {
        r.order = keys(&s.sorts);
    }
    let title = describe(op, s);
    let kind = match op {
        Slice::Filter(v) => {
            v.iter().for_each(|f| r.filter(f, fields));
            Kind::Data
        }
        Slice::Sort(by) => {
            // An order by a column that is not shown is known to `r` only.
            if matches!(by, Sort::Only(_)) || !s.sorts.is_empty() {
                r.order.clear();
            }
            r.order.extend(keys(&s.keys_after(*by)));
            Kind::Data
        }
        Slice::Again | Slice::Chart(_) => Kind::Data,
        Slice::Freq => Kind::Freq(s.src().unwrap_or(0)),
        Slice::Group => Kind::Group(group_by(s)),
        Slice::Describe => Kind::Describe,
    };
    if *op != Slice::Again {
        r.steps.push(title.clone());
    }
    (r, title, kind)
}

/// Builds the statement once the table's name is known. The flag asks for a
/// limit, for answers too large to store.
fn writer(g: &Grid, op: &Slice, r: Remote) -> impl Fn(&str, bool) -> String + Send + use<> {
    let s = &g.sheets[0];
    let fields = s.frame.fields.clone();
    let (vis, cur, by, op) = (s.visible_src(), s.src().unwrap_or(0), group_by(s), op.clone());
    let narrowed = s.cols.iter().any(|c| c.hidden);
    let time = matches!(&op, Slice::Chart(p) if chart::temporal(&s.frame, p.x));
    move |table, limit| {
        let cols: Vec<&Field> = vis.iter().map(|&c| &fields[c]).collect();
        match op {
            Slice::Freq => r.freq(table, &fields[cur]),
            Slice::Describe => r.describe(table, &cols),
            Slice::Chart(ref p) => r.chart(table, &fields[p.x], p.y.map(|y| &fields[y]), p.split.map(|c| &fields[c]), time),
            Slice::Group => {
                let nums: Vec<&Field> = vis.iter().filter(|c| !by.contains(c) && fields[**c].ty.numeric() && !fields[**c].repeated).map(|&c| &fields[c]).collect();
                r.group(table, &by.iter().map(|&c| &fields[c]).collect::<Vec<_>>(), &nums)
            }
            _ => r.rows(table, narrowed.then_some(&cols[..]), limit),
        }
    }
}
