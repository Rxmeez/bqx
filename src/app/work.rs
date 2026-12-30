//! Everything that leaves the UI thread. Each method spawns a task that sends
//! a `Msg` when it finishes.
use super::Action;
use super::overlay::{Input, Overlay};
use super::state::*;
use super::{App, FIRST_PAGE, Msg, PAGE};
use crate::ai;
use crate::bq::client::{RunOpts, Source};
use crate::bq::types::*;
use crate::export::{Format, Writer};
use crate::util;
use crate::values::Column;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl App {
    pub(super) fn spawn<F>(&self, f: impl FnOnce(std::sync::mpsc::Sender<Msg>) -> F) -> tokio::task::AbortHandle
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.rt.spawn(f(self.tx.clone())).abort_handle()
    }

    pub(super) fn fetch_projects(&mut self) {
        self.explorer.loading.insert("projects".into());
        let bq = self.bq.clone();
        self.spawn(|tx| async move { _ = tx.send(Msg::Projects(bq.projects().await)) });
    }

    /// Loads a project's datasets, and once per session its recent jobs.
    pub(super) fn open_project(&mut self, p: &str, history: bool) {
        if p.is_empty() {
            return;
        }
        if self.explorer.loading.insert(p.into()) {
            let (bq, p) = (self.bq.clone(), p.to_string());
            self.spawn(|tx| async move {
                let r = bq.datasets(&p).await;
                _ = tx.send(Msg::Datasets(p, r));
            });
        }
        if history && self.imported.insert(p.into()) {
            let since = self.store.get(&format!("imported:{p}")).and_then(|v| v.parse().ok()).unwrap_or(0);
            let (bq, p) = (self.bq.clone(), p.to_string());
            self.spawn(|tx| async move {
                // Newest first, until enough hand-written queries turned up or
                // the last import is reached.
                let (mut page, mut found, mut newest) = (None, 0, since);
                for _ in 0..12 {
                    let Ok((jobs, next)) = bq.jobs_since(&p, false, page, 500, since).await else { return };
                    found += jobs.iter().filter(|j| !j.generated()).count();
                    newest = jobs.iter().map(|j| j.created).max().unwrap_or(0).max(newest);
                    _ = tx.send(Msg::Imported(p.clone(), jobs));
                    page = next;
                    if page.is_none() || found >= 1000 {
                        break;
                    }
                }
                _ = tx.send(Msg::ImportDone(p, newest));
            });
        }
    }

    pub(super) fn fetch_tables(&mut self, p: &str, d: &str) {
        if self.explorer.loading.insert(format!("{p}.{d}")) {
            let (bq, p, d) = (self.bq.clone(), p.to_string(), d.to_string());
            self.spawn(|tx| async move {
                let r = bq.tables(&p, &d).await;
                _ = tx.send(Msg::Tables(p, d, r));
            });
        }
    }

    /// Reads the size and age of all tables in these projects, a few projects
    /// at a time. The answer is good for some hours unless `force` is set.
    pub(super) fn index(&mut self, projects: Vec<String>, force: bool) {
        const FRESH: i64 = 6 * 3_600_000;
        let billing = self.project.clone();
        let due = |p: &String| force || self.store.get(&format!("sized:{p}")).and_then(|v| v.parse::<i64>().ok()).is_none_or(|t| util::now_ms() - t > FRESH);
        let todo: Vec<(String, Option<Vec<Dataset>>)> = projects.into_iter().filter(|p| !p.is_empty() && due(p)).map(|p| (p.clone(), self.cat.datasets.get(&p).cloned())).collect();
        let todo: Vec<_> = todo.into_iter().filter(|(p, _)| self.explorer.loading.insert(format!("sizes/{p}"))).collect();
        if todo.is_empty() {
            return;
        }
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            let one = |(project, known): (String, Option<Vec<Dataset>>)| {
                let (bq, tx, billing) = (bq.clone(), tx.clone(), billing.clone());
                async move {
                    let fresh = if known.is_none() { bq.datasets(&project).await.ok() } else { None };
                    let mut at: std::collections::BTreeMap<String, Vec<String>> = Default::default();
                    for d in known.iter().chain(&fresh).flatten() {
                        at.entry(d.location.clone()).or_default().push(d.id.clone());
                    }
                    let (bq, billing, p) = (&bq, &billing, &project);
                    let read = |(loc, ids): (String, Vec<String>)| async move {
                        match bq.sizes(billing, p, &loc, &ids).await {
                            Ok(v) => v,
                            // One unreadable dataset fails its whole batch.
                            Err(_) if ids.len() > 1 => {
                                let loc = &loc;
                                let one = |d: String| async move { bq.sizes(billing, p, loc, &[d]).await.unwrap_or_default() };
                                futures::stream::iter(ids).map(one).buffer_unordered(8).concat().await
                            }
                            Err(_) => vec![],
                        }
                    };
                    let batches: Vec<_> = at.iter().flat_map(|(loc, ids)| ids.chunks(50).map(|ids| (loc.clone(), ids.to_vec()))).collect();
                    let rows = futures::stream::iter(batches).map(read).buffer_unordered(4).concat().await;
                    _ = tx.send(Msg::Sizes { project, datasets: fresh, rows });
                }
            };
            futures::stream::iter(todo).map(one).buffer_unordered(4).collect::<Vec<_>>().await;
        });
    }

    pub(super) fn refresh_catalog(&mut self) {
        self.cat.infos.clear();
        let p = self.project.clone();
        self.open_project(&p, false);
        self.index(vec![p], true);
    }

    /// Fetches a schema unless it is cached; `force` refreshes it anyway.
    pub fn fetch_table(&mut self, r: &TableRef, force: bool) {
        if (!force && self.cat.infos.contains_key(r)) || !self.requested.insert(r.clone()) {
            return;
        }
        let (bq, r) = (self.bq.clone(), r.clone());
        self.spawn(|tx| async move {
            let i = bq.table(&r).await;
            _ = tx.send(Msg::Table(r, i));
        });
    }

    pub(super) fn fetch_preview(&mut self, r: TableRef) {
        let gen_id = self.id();
        for t in &mut self.tabs {
            if let TabKind::Table(tb) = &mut t.kind
                && tb.r == r
            {
                tb.preview_gen_id = gen_id;
            }
        }
        let bq = self.bq.clone();
        let known = self.cat.infos.get(&r).cloned();
        self.spawn(|tx| async move {
            let res = bq.preview(&r, known, 200).await;
            _ = tx.send(Msg::Preview { r, res, gen_id });
        });
    }

    pub(super) fn opts(&self, params: Vec<Param>) -> RunOpts {
        let gb = self.cfg.max_gb_billed;
        RunOpts { params, location: self.cfg.location.clone(), max_bytes: (gb > 0.0).then_some((gb * (1u64 << 30) as f64) as u64), slice: false, no_cache: false }
    }

    pub(super) fn start_dry(&mut self) {
        let tab = self.tab().id;
        if self.tutorial.as_ref().is_some_and(|t| t.sandbox_tab == tab) {
            return;
        }
        let Some(q) = self.q() else { return };
        let (key, project) = (q.dry_key, q.project.clone());
        let (offset, text) = if let Some((_, cte_sql)) = &q.cte_override {
            (0, cte_sql.clone())
        } else {
            let (offset, end) = q.target();
            (offset, q.ed.text()[offset..end].to_string())
        };
        let params: Vec<Param> = q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect();
        let (bq, o) = (self.bq.clone(), self.opts(params));
        self.spawn(|tx| async move {
            let res = bq.dry_run(&project, &text, &o).await;
            _ = tx.send(Msg::Dry { tab, key, offset, res });
        });
        // Schemas of the tables in use power completion and lint.
        let project = self.project.clone();
        let Some(q) = self.q() else { return };
        for t in crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables() {
            let real = self.cat.tables.get(&(t.project.clone(), t.dataset.clone())).is_some_and(|v| v.iter().any(|x| x.id == t.table));
            if real {
                self.fetch_table(&t, false);
            } else if t.table.ends_with('*') && !self.cat.tables.contains_key(&(t.project.clone(), t.dataset.clone())) {
                self.fetch_tables(&t.project, &t.dataset);
            }
        }
    }

    // ---- running -------------------------------------------------------

    /// Previews the CTE under the editor cursor (`WITH ... SELECT * FROM <cte> LIMIT 1000`)
    /// through the normal cost-guarded dry-run pipeline without mutating the editor buffer.
    pub fn run_cte(&mut self) {
        let Some(q) = self.q() else {
            return self.toast(Tone::Info, "Open a query tab to preview a CTE");
        };
        let Some((name, preview_sql)) = q.cte_at_cursor() else {
            return self.toast(Tone::Info, "Place cursor inside a WITH ... AS (...) CTE to preview it");
        };
        if matches!(q.state, RunState::Running { .. }) {
            return self.toast(Tone::Info, "Already running. Ctrl+X in results cancels it");
        }
        q.popup = None;
        q.ghost = None;
        q.cte_override = Some((name.clone(), preview_sql));
        q.dry_key = super::dry_key(q);
        q.dry = Dry::Pending;
        q.run_after_dry = true;
        self.timers.dry_at = None;
        self.toast(Tone::Info, format!("Dry-running CTE `{name}` (LIMIT 1000)…"));
        self.start_dry();
    }

    /// Runs the current statement once its dry run has passed: parameters are
    /// filled in, non-SELECT mutations require explicit approval with the full
    /// query under `read_only_guard`, and expensive queries are confirmed first.
    pub fn run(&mut self, forced: bool) {
        let (usd, limit, cap, guard) = (self.cfg.usd_per_tib, self.cfg.confirm_above_usd, self.cfg.max_gb_billed, self.cfg.read_only_guard);
        let remembered = |s: &crate::store::Store, n: &str| s.get(&format!("param/{n}")).unwrap_or_default();
        let Some(q) = self.q() else { return };
        if matches!(q.state, RunState::Running { .. }) {
            return self.toast(Tone::Info, "Already running. Ctrl+X in results cancels it");
        }
        let exec_sql = q.exec_sql().to_string();
        if exec_sql.trim().trim_end_matches(';').is_empty() {
            return self.toast(Tone::Info, "Nothing to run");
        }
        q.popup = None;
        q.ghost = None;
        match q.dry.clone() {
            Dry::Ok(d) => {
                // Always offer the values: changing one is the usual reason to rerun.
                let ready = std::mem::take(&mut q.params_ok);
                if !forced && !ready && !q.param_list().is_empty() {
                    let all = q.param_list();
                    let items = all
                        .into_iter()
                        .map(|p| {
                            let v = if p.value.is_empty() { remembered(&self.store, &p.name) } else { p.value.clone() };
                            (p, Input::new(v))
                        })
                        .collect();
                    self.overlay = Some(Overlay::Params { items, sel: 0 });
                    return;
                }
                let cost = util::cost(d.bytes, usd);
                if !forced
                    && guard
                    && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&exec_sql, &d.statement)
                {
                    let cost_note = if d.unknown {
                        if d.bytes > 0 {
                            format!("Cost unknown (at least {} · ~{}).", util::bytes(d.bytes), util::usd(cost))
                        } else {
                            "Cost unknown (script / dynamic SQL).".into()
                        }
                    } else if cost > limit {
                        format!("Scans {} (~{} — exceeds your {} cost limit).", util::bytes(d.bytes), util::usd(cost), util::usd(limit))
                    } else {
                        format!("Estimated scan: {} (~{}).", util::bytes(d.bytes), util::usd(cost))
                    };
                    self.store.record_blocked_write();
                    self.overlay = Some(Overlay::ApproveWrite {
                        ops,
                        sql: exec_sql,
                        cost_note: Some(cost_note),
                        scroll: 0,
                        yes: super::Action::ForceRun,
                    });
                    return;
                }
                if !forced && (d.unknown || cost > limit) {
                    let mut body = vec![];
                    if d.unknown {
                        body.push("BigQuery cannot say what this will cost: dynamic SQL, temporary tables and loops are priced only as they run.".to_string());
                        if d.bytes > 0 {
                            body.push(format!("The part it can price scans {} for about {}.", util::bytes(d.bytes), util::usd(cost)));
                        }
                        body.push(if cap > 0.0 { format!("Each statement stops at your limit of {cap} GB.") } else { "No limit is set. max_gb_billed in the config sets one.".into() });
                    } else {
                        body.push(format!("Scans {} for about {}.", util::bytes(d.bytes), util::usd(cost)));
                    }
                    body.extend(self.lint());
                    self.overlay = Some(Overlay::Confirm { title: "Run this query?".into(), body, yes: super::Action::ForceRun });
                    return;
                }
                self.launch();
            }
            // Show the problem; a second press runs it regardless (still gated by read_only_guard).
            Dry::Err(m, _) => match &q.state {
                RunState::Failed(p) if *p == m => {
                    if !forced
                        && guard
                        && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&exec_sql, "")
                    {
                        self.store.record_blocked_write();
                        self.overlay = Some(Overlay::ApproveWrite {
                            ops,
                            sql: exec_sql,
                            cost_note: Some(format!("Dry-run failed: {}", util::one_line(&m, 88))),
                            scroll: 0,
                            yes: super::Action::ForceRun,
                        });
                        return;
                    }
                    self.launch();
                }
                _ => {
                    q.state = RunState::Failed(m);
                    q.retire();
                    q.job = None;
                }
            },
            Dry::Idle | Dry::Pending => {
                q.run_after_dry = true;
                q.dry = Dry::Pending;
                self.timers.dry_at = None;
                self.start_dry();
            }
        }
    }

    fn launch(&mut self) {
        let run = self.id();
        let tab = self.tab().id;
        let Some(q) = self.q() else { return };
        q.retire();
        q.run_id = run;
        let cte_name = q.cte_override.as_ref().map(|(n, _)| n.clone());
        q.sql = q.exec_sql().to_string();
        q.cte_label = cte_name;
        q.cte_override = None;
        q.dry_key = super::dry_key(q);
        let (sql, project) = (q.sql.clone(), q.project.clone());
        let usual = self.usual(&sql, &project);
        let Some(q) = self.q() else { return };
        q.state = RunState::Running { since: Instant::now(), job: None, cancel: false, live: None, usual };
        q.job = None;
        q.job_id = None;
        q.children.clear();
        q.active_child = None;
        q.follow = None;
        q.affected = None;
        q.bottom = BottomView::Results;
        let (sql, project, params) = (q.sql.clone(), q.project.clone(), q.param_list());
        let (bq, o) = (self.bq.clone(), self.opts(params));
        self.layout.zoom = false;
        self.spawn(|tx| async move {
            let s = match bq.start(&project, &sql, &o, FIRST_PAGE).await {
                Ok(s) => s,
                Err(e) => {
                    _ = tx.send(Msg::First { tab, run, job: JobId::default(), res: Err(e) });
                    return;
                }
            };
            let job = s.job;
            if let Some(p) = s.first {
                _ = tx.send(Msg::First { tab, run, job, res: Ok(p) });
                return;
            }
            _ = tx.send(Msg::Started { tab, run, job: job.clone() });
            let waited = job.clone();
            let wait = bq.wait(&waited, FIRST_PAGE);
            tokio::pin!(wait);
            let mut every = tokio::time::interval(Duration::from_millis(1200));
            loop {
                tokio::select! {
                    res = &mut wait => {
                        _ = tx.send(Msg::First { tab, run, job, res });
                        return;
                    }
                    _ = every.tick() => {
                        let (bq, tx, id) = (bq.clone(), tx.clone(), job.clone());
                        tokio::spawn(async move {
                            if let Ok(j) = bq.job(&id).await {
                                _ = tx.send(Msg::Progress { tab, run, job: j });
                            }
                        });
                    }
                }
            }
        });
    }

    pub(super) fn do_cancel(&mut self) {
        let tab = self.tab().id;
        let Some(q) = self.q() else { return };
        let run = q.run_id;
        if let RunState::Running { job, cancel, .. } = &mut q.state {
            *cancel = true;
            if let Some(j) = job.clone() {
                self.cancel_run(tab, run, j);
            }
        }
    }

    /// BigQuery can take 20 seconds to stop a job. The tab is free as soon as
    /// the request is accepted; `finish_run` ignores the late reply. Statements
    /// that write may still commit, so those wait for the real outcome.
    pub(super) fn cancel_run(&mut self, tab: u64, run: u64, job: JobId) {
        let reads = self.q_by(tab).is_some_and(|q| matches!(&q.dry, Dry::Ok(d) if d.statement == "SELECT") && q.statement_text() == q.sql);
        if !reads {
            return self.send_cancel(job);
        }
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            _ = match bq.cancel(&job).await {
                Ok(()) => tx.send(Msg::First { tab, run, job, res: Err(anyhow::anyhow!("Query was cancelled")) }),
                Err(e) => tx.send(Msg::Toast(Tone::Bad, e.to_string())),
            };
        });
    }

    pub fn send_cancel(&self, j: JobId) {
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            _ = match bq.cancel(&j).await {
                Ok(()) => tx.send(Msg::Toast(Tone::Info, "Cancel requested".into())),
                Err(e) => tx.send(Msg::Toast(Tone::Bad, e.to_string())),
            };
        });
    }

    pub(super) fn fetch_job_info(&self, tab: u64, run: u64, job: JobId) {
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            if let Ok(job) = bq.job(&job).await {
                _ = tx.send(Msg::JobInfo { tab, run, job });
            }
        });
    }

    /// Extends the root sheet of a tab's grid up to `upto` rows, using the
    /// BigQuery Storage Read API Arrow stream for multi-page loads (both partial
    /// and full) with transparent REST JSON fallback if unavailable.
    pub fn load_rows(&mut self, tab: u64, upto: u64) {
        let use_storage = self.cfg.storage_read_api && !self.storage_api_disabled.load(std::sync::atomic::Ordering::Relaxed);
        let storage_flag = self.storage_api_disabled.clone();
        let billing = self.bill_to();
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) else { return };
        let Some(g) = t.grid() else { return };
        let (from, total) = (g.loaded(), g.total);
        let to = total.min(upto);
        let Some(src) = g.source.clone().filter(|_| !g.loading && from < to) else { return };
        g.loading = true;
        let (gen_id, fields, bq) = (g.gen_id, g.fields.clone(), self.bq.clone());
        let try_storage = use_storage && to.saturating_sub(from) >= PAGE * 2;
        self.spawn(|tx| async move {
            let mut rest_from = from;
            if try_storage {
                let table = bq.stored(&src).await.ok().flatten();
                if let Some(table) = table {
                    let expected = crate::grid::frame::Frame::new((*fields).clone());
                    let mut delivered = 0u64;
                    let mut compat_checked = false;
                    let tx_s = tx.clone();
                    let row_limit = (to < total).then_some(to);
                    // Storage Read API delivers rows across parallel stripes whose order need not match
                    // REST `startIndex`. Replace the root sheet cleanly starting at row 0 on the first
                    // Storage batch so rows are never duplicated or dropped.
                    let res = bq
                        .read_table_storage(&billing, &table, &[], row_limit, |f| {
                            if !compat_checked {
                                let ok = f.cols.len() == expected.cols.len()
                                    && f.cols
                                        .iter()
                                        .zip(&expected.cols)
                                        .all(|(a, b)| std::mem::discriminant(&a.data) == std::mem::discriminant(&b.data));
                                anyhow::ensure!(ok, "Storage API schema differs from REST frame");
                                compat_checked = true;
                            }
                            let got = f.len as u64;
                            if got > 0 {
                                let reset = delivered == 0;
                                let start = delivered;
                                delivered += got;
                                tx_s.send(Msg::Rows { tab, gen_id, start, reset, res: Ok((f, total.max(delivered))), last: false })
                                    .map_err(|_| anyhow::anyhow!("UI closed"))?;
                            }
                            Ok(())
                        })
                        .await;
                    if res.is_ok() {
                        let empty = crate::grid::frame::Frame::new((*fields).clone());
                        _ = tx.send(Msg::Rows { tab, gen_id, start: delivered, reset: false, res: Ok((empty, total.max(delivered))), last: true });
                        return;
                    }
                    // If the project lacks Storage Read API permissions/enablement, stop retrying it this session.
                    if let Err(ref e) = res {
                        let msg = e.to_string().to_ascii_lowercase();
                        if msg.contains("permission") || msg.contains("403") || msg.contains("not been used") || msg.contains("disabled") {
                            storage_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    // Only fall back to REST `startIndex` when Storage API delivered zero rows (so we
                    // never mix unordered Storage stripes with sequential REST offsets).
                    if delivered > 0 {
                        let err = res.err().unwrap_or_else(|| anyhow::anyhow!("Storage Read API interrupted"));
                        _ = tx.send(Msg::Rows { tab, gen_id, start: delivered, reset: false, res: Err(err), last: true });
                        return;
                    }
                    rest_from = from;
                }
            }
            let mut s = pages(bq, src, fields, rest_from, to);
            while let Some((start, res, last)) = s.next().await {
                if tx.send(Msg::Rows { tab, gen_id, start, reset: false, res, last }).is_err() {
                    return;
                }
            }
        });
    }

    /// Loads another batch when the cursor nears the end of what is loaded.
    pub fn maybe_more(&mut self) {
        let step = self.cfg.autoload_rows.max(PAGE);
        let id = self.tab().id;
        let Some(g) = self.grid() else { return };
        let near = g.sheets.len() == 1 && g.sheets[0].row + 500 >= g.sheets[0].rows.len();
        if near && !g.loading && !g.complete() {
            let n = g.loaded() + step;
            self.load_rows(id, n);
        }
    }

    // ---- jobs ----------------------------------------------------------

    pub fn reload_jobs(&mut self) {
        self.jobs_page(false);
    }

    pub fn jobs_page(&mut self, append: bool) {
        let gen_id = self.id();
        let project = self.project.clone();
        let bq = self.bq.clone();
        let tab = self.tab().id;
        let TabKind::Jobs(j) = &mut self.tab().kind else { return };
        if append && (j.loading || j.next.is_none()) {
            return;
        }
        if j.project != project {
            j.jobs.clear();
            j.refilter();
        }
        j.project = project.clone();
        j.gen_id = gen_id;
        j.loading = true;
        let (all, page) = (j.everyone, if append { j.next.clone() } else { None });
        self.spawn(|tx| async move {
            let res = bq.jobs(&project, all, page, 200).await;
            _ = tx.send(Msg::Jobs { tab, gen_id, append, res });
        });
    }

    pub(super) fn fetch_job_detail(&mut self) {
        let bq = self.bq.clone();
        let tab = self.tab().id;
        let TabKind::Jobs(j) = &mut self.tab().kind else { return };
        let Some(id) = j.current().map(|c| c.id.clone()) else { return };
        if j.detail.as_ref().is_some_and(|d| d.id == id) {
            return;
        }
        self.spawn(|tx| async move {
            if let Ok(job) = bq.job(&id).await {
                _ = tx.send(Msg::JobDetail { tab, job });
            }
        });
    }

    // ---- export --------------------------------------------------------

    /// `all` streams the full result from BigQuery (free via REST, or via the
    /// optional Storage Read API Arrow stream when enabled) without holding it
    /// in memory; otherwise the current view is written exactly as shown.
    pub fn export(&mut self, format: Format, all: bool, path: PathBuf) {
        if self.exporting.is_some() {
            return self.toast(Tone::Warn, "An export is already running — wait for it to finish");
        }
        let bq = self.bq.clone();
        let use_storage = self.cfg.storage_read_api && !self.storage_api_disabled.load(std::sync::atomic::Ordering::Relaxed);
        let billing = self.bill_to();
        let export_id = self.id();
        let Some(g) = self.grid() else { return };
        let (src, fields, total) = (g.source.clone(), g.fields.clone(), g.total);
        if let (true, Some(src)) = (all, src) {
            self.export_id = export_id;
            self.exporting = Some((0, total));
            self.spawn(|tx| async move {
                let res = async {
                    let mut n = 0;
                    let mut done_fast = false;
                    let mut w: Option<Writer> = None;
                    if use_storage {
                        let table = bq.stored(&src).await.ok().flatten();
                        if let Some(table) = table {
                            let fast = if format == Format::Parquet {
                                // Direct Arrow RecordBatch -> Parquet writer on a dedicated blocking thread
                                // so network streaming and Snappy compression overlap with zero Frame round-trip.
                                let (btx, brx) = std::sync::mpsc::sync_channel::<(Arc<arrow_schema::Schema>, arrow_array::RecordBatch)>(8);
                                let p2 = path.clone();
                                let tx2 = tx.clone();
                                let writer_task = tokio::task::spawn_blocking(move || -> anyhow::Result<u64> {
                                    let mut pw: Option<Writer> = None;
                                    let mut written = 0u64;
                                    while let Ok((schema, batch)) = brx.recv() {
                                        let w = match pw.as_mut() {
                                            Some(w) => w,
                                            None => pw.insert(Writer::create_parquet_arrow(&p2, schema)?),
                                        };
                                        w.write_arrow_batch(&batch)?;
                                        written += batch.num_rows() as u64;
                                        _ = tx2.send(Msg::ExportProgress(export_id, written, total));
                                    }
                                    if let Some(w) = pw {
                                        w.finish()?;
                                    }
                                    Ok(written)
                                });
                                let stream_res = bq
                                    .read_table_storage_batches(&billing, &table, &[], None, |schema, batch| {
                                        btx.send((schema, batch)).map_err(|_| anyhow::anyhow!("Parquet writer stopped"))
                                    })
                                    .await;
                                drop(btx);
                                match (stream_res, writer_task.await) {
                                    (Ok(_), Ok(Ok(written))) => {
                                        n = written;
                                        done_fast = true;
                                        Ok(written)
                                    }
                                    (Err(e), _) => Err(e),
                                    (_, Ok(Err(e))) => Err(e),
                                    (_, Err(e)) => Err(e.into()),
                                }
                            } else {
                                let tx2 = tx.clone();
                                let mut cw = Writer::create(&path, format, &fields)?;
                                let r = bq
                                    .read_table_storage(&billing, &table, &[], None, |f| {
                                        n += f.len as u64;
                                        cw.write(&f)?;
                                        _ = tx2.send(Msg::ExportProgress(export_id, n, total));
                                        Ok(())
                                    })
                                    .await;
                                if r.is_ok() {
                                    w = Some(cw);
                                }
                                r
                            };
                            if fast.is_ok() {
                                if format == Format::Parquet {
                                    return anyhow::Ok((path, n));
                                }
                                done_fast = true;
                            } else {
                                // Fall back cleanly to REST pagination if Storage API isn't enabled/permitted.
                                n = 0;
                                w = None;
                            }
                        }
                    }
                    let mut w = match w {
                        Some(w) => w,
                        None => Writer::create(&path, format, &fields)?,
                    };
                    if !done_fast {
                        let mut s = pages(bq, src, fields, 0, total);
                        while let Some((_, r, _)) = s.next().await {
                            let (f, _) = r?;
                            n += f.len as u64;
                            w = tokio::task::spawn_blocking(move || w.write(&f).map(|()| w)).await??;
                            _ = tx.send(Msg::ExportProgress(export_id, n, total));
                        }
                    }
                    w.finish()?;
                    anyhow::Ok((path, n))
                }
                .await;
                _ = tx.send(Msg::ExportDone(export_id, res));
            });
            return;
        }
        let (frame, cols, rows) = {
            let Some(g) = self.grid() else { return };
            let s = g.top();
            (s.frame.clone(), s.visible_src(), s.targets())
        };
        self.export_id = export_id;
        self.exporting = Some((0, rows.len() as u64));
        let tx = self.tx.clone();
        self.rt.spawn_blocking(move || {
            // In parts, so that there is never a second copy of all the rows.
            let write = || {
                let fields: Vec<_> = cols.iter().map(|&c| frame.fields[c].clone()).collect();
                let mut w = Writer::create(&path, format, &fields)?;
                let mut n = 0;
                for part in rows.chunks(1 << 18) {
                    w.write(&frame.take(&cols, part))?;
                    n += part.len() as u64;
                    _ = tx.send(Msg::ExportProgress(export_id, n, rows.len() as u64));
                }
                w.finish()?;
                anyhow::Ok(n)
            };
            let res = write().map(|n| (path.clone(), n));
            _ = tx.send(Msg::ExportDone(export_id, res));
        });
    }

    // ---- local AI ------------------------------------------------------

    pub(super) fn fetch_models(&self) {
        let (ai, url) = (self.ai.client.clone(), self.cfg.ai.url.clone());
        self.spawn(|tx| async move {
            _ = tx.send(Msg::Models(url, ai.models().await.ok()));
        });
    }

    pub(super) fn warm_model(&self) {
        let (ai, m) = (self.ai.client.clone(), self.cfg.ai.complete_model.clone());
        self.spawn(|_| async move { ai.warm(&m).await });
    }

    /// Schemas of the given tables as compact comments for the model.
    fn schema_notes(&self, tables: &[TableRef]) -> String {
        tables.iter().take(8).filter_map(|t| Some(schema_note(t, self.cat.infos.get(t)?, &self.project))).collect()
    }

    pub(super) fn start_ghost(&mut self) {
        let project = self.project.clone();
        let tab = self.tab().id;
        let Some(q) = self.q() else { return };
        let (version, cur, text) = (q.ed.version, q.ed.cur, q.ed.text().to_string());
        let (a, b) = q.ed.statement();
        let (a, b) = (a.min(cur), b.max(cur));
        let tables = crate::sql::scope::Ctx::new(&text, q.ed.toks(), (a, b), &project).tables();
        let mut prefix = self.schema_notes(&tables);
        // Past queries on the same tables teach the model this user's habits.
        let like = |h: &&crate::store::HistoryItem| h.error.is_none() && h.sql.len() < 1500 && tables.iter().any(|t| h.sql.contains(&t.table));
        for h in self.history.iter().filter(like).take(2) {
            prefix += &format!("{}\n;\n", h.sql.trim_end_matches(';'));
        }
        prefix += &text[a..cur];
        let suffix = text[cur..b].to_string();
        let typed = text[a..cur].to_string();
        let (ai, m) = (self.ai.client.clone(), self.cfg.ai.complete_model.clone());
        let (bq, billing) = (self.bq.clone(), self.bill_to());
        let params = self.q().map(|q| q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect()).unwrap_or_default();
        let o = self.opts(params);
        self.spawn(|tx| async move {
            let Ok(text) = ai.complete(&m, &prefix, &suffix).await else { return };
            // Only show what BigQuery accepts, or what is merely unfinished.
            let fine = match bq.dry_run(&billing, &format!("{typed}{text}{suffix}"), &o).await {
                Ok(_) => true,
                Err(e) => e.to_string().contains("Unexpected end of"),
            };
            if fine {
                _ = tx.send(Msg::Ghost { tab, version, cur, text });
            }
        });
    }

    /// Writes (or repairs) a query with the active AI provider. Explicitly
    /// named tables, bare table names across all cached projects/history, and
    /// unloaded datasets are grounded at `$0` cost before drafting, and any
    /// `INFORMATION_SCHEMA` probe or ungrounded table in a repair is resolved
    /// via `$0` BigQuery metadata APIs.
    pub fn ask(&mut self, request: &str) {
        if !self.need_ai(Action::Ask) {
            return;
        }
        let project = self.project.clone();
        let tab = self.tab().id;
        let mut tables = vec![];
        let mut current = String::new();
        if let Some(q) = self.q() {
            current = q.statement_text().trim().to_string();
            tables = crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables();
        }
        // Pin any tables explicitly named in the user's request (`p.d.t`, `p:d.t`, `d.t`).
        for r in extract_prompt_table_refs(request, &project) {
            let r = self.cat.concrete(&r);
            if !tables.contains(&r) {
                tables.push(r);
            }
        }
        // Rank tables across ALL cached projects, folded date shards, query usage, and SQLite schema cache.
        let (mut ranked, intact_tokens, words) = rank_catalog_tables(&self.cat, request, &project, &tables);
        let unloaded_datasets = unloaded_datasets_for(&self.cat, &project, &intact_tokens, &words);

        let mut infos: HashMap<TableRef, Arc<TableInfo>> = tables
            .iter()
            .chain(ranked.iter().map(|x| &x.1))
            .filter_map(|t| Some((t.clone(), self.cat.infos.get(t)?.clone())))
            .collect();
        let mut sampled: HashMap<TableRef, Vec<Column>> = self.cat.samples.clone();
        let id = self.id();
        let (ai, bq, m, o) = (self.ai.client.clone(), self.bq.clone(), self.cfg.ai.ask_model.clone(), self.opts(vec![]));
        let request = request.to_string();
        // Answers follow the keyword case of the query, or of the last one written.
        let sample = if current.is_empty() { self.history.first().map(|h| h.sql.clone()).unwrap_or_default() } else { current.clone() };
        let lower = crate::sql::writes_lower(&sample);
        let version = self.q().map_or(0, |q| q.ed.version);
        let stop = self.spawn(|tx| async move {
            let step = |s: &str, why: Option<String>| _ = tx.send(Msg::AiStep { id, step: s.into(), why });
            let write = |s: &str| _ = tx.send(Msg::AiText { id, text: s.into() });
            let think = |s: &str| _ = tx.send(Msg::AiThink { id, text: s.into() });

            // If we didn't find an exact bare-table match in the loaded catalog yet
            // and the active project has unloaded datasets, list them at $0 cost.
            if ranked.first().map_or(0, |x| x.0) < 1000 && !unloaded_datasets.is_empty() && !intact_tokens.is_empty() {
                let extra = discover_in_unloaded_datasets(&bq, &tx, &project, &unloaded_datasets, &intact_tokens, &words, &tables).await;
                if !extra.is_empty() {
                    let mut seen: HashSet<TableRef> = ranked.iter().map(|x| x.1.clone()).collect();
                    for (sc, tr) in extra {
                        if seen.insert(tr.clone()) {
                            ranked.push((sc, tr));
                        }
                    }
                    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
                    ranked.truncate(24);
                }
            }

            let missing: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| !infos.contains_key(t)).cloned().collect();
            let mut found = futures::stream::iter(missing.into_iter().map(|t| {
                let bq = bq.clone();
                async move { fetch_table_or_shard(&bq, t).await }
            }))
            .buffer_unordered(8);
            while let Some((i, orig, resolved)) = found.next().await {
                if let Ok(i) = i {
                    let arc = Arc::new(i.clone());
                    infos.insert(orig.clone(), arc.clone());
                    if resolved != orig {
                        infos.insert(resolved.clone(), arc);
                    }
                    _ = tx.send(Msg::Table(resolved, Ok(i)));
                }
            }
            // Rows are free to read and show how values are spelled.
            let every: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| infos.contains_key(t)).cloned().collect();
            let reads: Vec<_> = every.iter().filter(|t| !sampled.contains_key(t) && infos[*t].view_sql.is_none()).map(|t| {
                let (bq, t, i, name) = (bq.clone(), t.clone(), infos[t].clone(), t.sql(&project));
                async move {
                    let (src, fields) = (Source::Table(t.clone()), Arc::new(i.fields.clone()));
                    let parts = futures::future::join_all(crate::values::places(i.rows).into_iter().map(|(at, n)| bq.rows(&src, &fields, at, n)));
                    let parts: Vec<_> = tokio::time::timeout(Duration::from_secs(5), parts).await.ok()?.into_iter().filter_map(|r| Some(r.ok()?.0)).collect();
                    Some((t, crate::values::columns(&name, &parts, i.rows <= 500)))
                }
            }).collect();
            let mut reads = futures::stream::iter(reads).buffer_unordered(8);
            while let Some(r) = reads.next().await {
                if let Some((t, c)) = r {
                    sampled.insert(t.clone(), c.clone());
                    _ = tx.send(Msg::Samples(t, c));
                }
            }
            let texts: Vec<String> = ranked.iter().map(|(_, t)| {
                let cols = infos.get(t).into_iter().flat_map(|i| i.fields.iter().map(|f| f.name.to_lowercase()));
                let vals = sampled.get(t).into_iter().flatten().flat_map(|c| c.values.iter().map(|v| v.to_lowercase()));
                cols.chain(vals).collect::<Vec<_>>().join(" ")
            }).collect();
            for w in &words {
                // A word that few tables know says more than `order` does.
                let has: Vec<usize> = (0..texts.len()).filter(|&i| texts[i].contains(w.as_str())).collect();
                has.iter().for_each(|&i| ranked[i].0 += 120 / has.len() as u32);
            }
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
            tables.extend(ranked.into_iter().take(6).map(|x| x.1));
            tables.retain(|t| infos.contains_key(t));
            let mut values: Vec<Column> = sampled.into_values().flatten().collect();
            values.sort_by(|a, b| (&a.table, &a.name).cmp(&(&b.table, &b.name)));
            let used: Vec<String> = tables.iter().map(|t| t.sql(&project)).collect();
            let mut notes = String::new();
            for t in &tables {
                notes += &schema_note(t, &infos[t], &project);
            }
            let team_ctx = crate::context::prompt_block();
            let _ = tx.send(Msg::AiGrounded {
                id,
                tables: tables.iter().map(|t| t.table.clone()).collect(),
                has_context: !team_ctx.is_empty(),
            });
            let mut user = format!("{team_ctx}Tables:\n{notes}{}\n{}Request: {request}", crate::values::notes(&values, &used), ai::recipes(&request));
            // What the query at hand already says counts as asked for.
            let mut asked = request.clone();
            if !current.is_empty() {
                user = format!("Current query:\n```sql\n{current}\n```\n\n{user}");
                asked += &format!("\n{current}");
            }
            let mut note = Default::default();
            let mut bad = false;
            let known: Arc<tokio::sync::Mutex<HashSet<TableRef>>> = Arc::new(tokio::sync::Mutex::new(tables.iter().cloned().collect()));
            let res = async {
                let check = |s: String| {
                    let (bq, project, o) = (bq.clone(), project.clone(), o.clone());
                    async move { bq.dry_run(&project, &s, &o).await.map(|_| ()) }.boxed()
                };
                let lookup = make_schema_lookup(bq.clone(), tx.clone(), project.clone(), known.clone());
                let (sql, wrong) = ai::draft(&ai, &m, &user, &asked, &values, check, lookup, step, write, think).await?;
                bad = wrong.is_some();
                if !bad {
                    note = crate::values::assumes(&asked, &sql, &values);
                }
                let sql = sql.trim().trim_end_matches(';').trim_end();
                let sql = if lower { crate::sql::lower_keywords(sql) } else { sql.to_string() };
                anyhow::Ok(crate::sql::format::format(&sql).trim_end().to_string())
            }
            .await;
            _ = tx.send(Msg::AiDone { id, res, sql: true, bad, note });
        });
        self.ai.work = Some(AiWork::new(id, tab, true, "reading tables", version, stop));
    }

    /// Whether the model can start. When it was not there the last time, asks
    /// the server again and then does `then`, or says what is missing.
    /// Non-local URLs require an explicit privacy confirmation once per session.
    pub(super) fn need_ai(&mut self, then: Action) -> bool {
        if self.ai.work.is_some() {
            self.toast(Tone::Info, "AI is still working");
            return false;
        }
        if !self.cfg.ai.enabled {
            self.toast(Tone::Info, "AI is off. Turn it on in the settings: Space ,");
            return false;
        }
        let active_p = self.ai.client.provider();
        if self.ai.detected.iter().any(|d| d.provider == active_p && d.status == ai::ProviderStatus::NeedsLogin) {
            let login = active_p.login_cmd().map(|c| c.join(" ")).unwrap_or_else(|| "login".into());
            self.open_ai_provider_picker();
            self.toast(Tone::Warn, format!("{} is not signed in — press s or Enter to run `{login}`", active_p.badge()));
            return false;
        }
        if let Some(key) = self.ai_remote_key()
            && self.ai.confirmed_remote.as_deref() != Some(key.as_str())
        {
            let p = self.ai.client.provider();
            self.ai.want = Some(then);
            let where_desc = if p.cli_bin().is_some() {
                format!("Active AI provider: {} (uses your local CLI sign-in).", p.label())
            } else if p == crate::ai::Provider::Anthropic {
                "Active AI provider: Anthropic Messages API.".into()
            } else {
                format!("ai.url points to a non-local endpoint: {}", self.cfg.ai.url)
            };
            self.overlay = Some(Overlay::Confirm {
                title: format!("Send schemas & prompt to {}?", p.badge()),
                body: vec![
                    where_desc,
                    "Table names, column schemas, sampled values, and your prompt will be sent — never your query result rows.".into(),
                    "Approve this provider for the current session?".into(),
                ],
                yes: Action::ConfirmRemoteAi,
            });
            return false;
        }
        if !self.ai.ask_ready {
            self.ai.want = Some(then);
            self.fetch_models();
        }
        self.ai.ask_ready
    }

    /// Stops the model, which also frees the machine. False without work.
    pub(super) fn stop_ai(&mut self) -> bool {
        self.ai.work.take().is_some_and(|w| {
            w.stop.abort();
            true
        })
    }

    /// Sends the current query + BigQuery execution plan bottlenecks (skew, spill,
    /// row explosion, heaviest stage) to the active AI provider for an optimized rewrite.
    pub fn optimize_plan(&mut self) {
        let Some(job) = self.q().and_then(|q| q.job.clone()) else {
            return self.toast(Tone::Info, "Run the query first so BigQuery produces an execution plan");
        };
        let issues = job.diagnose();
        let mut details = String::new();
        if !issues.is_empty() {
            details.push_str("Diagnosed bottlenecks:\n");
            for iss in &issues {
                details.push_str(&format!("- {}\n", iss.summary));
            }
        }
        if let Some(slowest) = job.stages.iter().max_by_key(|s| s.slot_ms) {
            details.push_str(&format!(
                "Heaviest stage: {} ({} slot time, {} → {} rows, spilled {}). Steps: {}\n",
                slowest.name,
                util::duration(slowest.slot_ms),
                util::short_count(slowest.read as u64),
                util::short_count(slowest.written as u64),
                util::bytes(slowest.spilled as u64),
                slowest.steps.iter().take(4).cloned().collect::<Vec<_>>().join(" | ")
            ));
        }
        if let Some(q) = self.q() {
            q.bottom = BottomView::Ai;
        }
        self.focus = Focus::Results;
        let prompt = format!(
            "Optimize this BigQuery SQL to eliminate the execution bottlenecks below while keeping the exact same output columns and semantics. Filter early, avoid unnecessary shuffles/skew, and prune unused columns.\n{details}"
        );
        self.ask_thread("Optimize slow query plan stage", &prompt);
    }

    pub fn explain(&mut self) {
        if !self.need_ai(Action::Explain) {
            return;
        }
        let tab = self.tab().id;
        let Some(q) = self.q() else { return };
        let user = format!("Explain what this BigQuery query does in at most 6 short, plain lines. Only describe it: no advice, warnings or risks.\n\n{}", q.statement_text());
        self.overlay = Some(Overlay::Cell(Box::new(super::cell_view::CellView::plain("Explain", String::new(), false))));
        let id = self.id();
        let (ai, m) = (self.ai.client.clone(), self.cfg.ai.ask_model.clone());
        let stop = self.spawn(|tx| async move {
            let t = tx.clone();
            let th = tx.clone();
            let res = ai
                .chat_stream(
                    &m,
                    "You are a concise senior data engineer inside bqx (a BigQuery TUI). Plain text, no markdown.",
                    &user,
                    0.1,
                    |s| _ = t.send(Msg::AiText { id, text: s.into() }),
                    |s| _ = th.send(Msg::AiThink { id, text: s.into() }),
                )
                .await;
            _ = tx.send(Msg::AiDone { id, res, sql: false, bad: false, note: Default::default() });
        });
        self.ai.work = Some(AiWork::new(id, tab, false, "reading the query", 0, stop));
    }
}

/// Where a page starts, its rows with the number of all rows, and whether it is the last.
type Page = (u64, anyhow::Result<(crate::grid::frame::Frame, u64)>, bool);

/// Ordered stream of row pages, six requests in flight. BigQuery ends a
/// response at 10 MB. What a page of wide rows did bring is passed on at once,
/// and the rest is asked for in pieces of that size, side by side.
pub(super) fn pages(bq: crate::bq::Client, src: Source, fields: Arc<Vec<Field>>, from: u64, to: u64) -> futures::stream::BoxStream<'static, Page> {
    const FLIGHTS: usize = 6;
    struct State<F> {
        /// Rows nobody asked for yet, as start and end.
        todo: BTreeMap<u64, u64>,
        flying: FuturesUnordered<F>,
        /// Answers that wait for an earlier one.
        done: BTreeMap<u64, anyhow::Result<(crate::grid::frame::Frame, u64)>>,
        /// The next row to pass on, and how many to ask for at once.
        at: u64,
        step: u64,
    }
    let ask = move |start: u64, n: u64| {
        let (bq, src, fields) = (bq.clone(), src.clone(), fields.clone());
        async move { (start, n, bq.page(&src, &fields, start, n).await) }
    };
    let state = State { todo: BTreeMap::from([(from, to)]), flying: FuturesUnordered::new(), done: BTreeMap::new(), at: from, step: PAGE };
    futures::stream::unfold(state, move |mut s| {
        let ask = ask.clone();
        async move {
            while s.at < to {
                if let Some(res) = s.done.remove(&s.at) {
                    let start = s.at;
                    let (got, total) = res.as_ref().map_or((0, 0), |(f, total)| (f.len as u64, *total));
                    s.at = if got == 0 || start + got >= total { to } else { start + got };
                    let last = s.at >= to;
                    return Some(((start, res, last), s));
                }
                // The next rows are always asked for, others only while few answers wait.
                while s.flying.len() < FLIGHTS
                    && let Some((start, end)) = s.todo.pop_first()
                {
                    if start != s.at && s.done.len() >= FLIGHTS {
                        s.todo.insert(start, end);
                        break;
                    }
                    let n = s.step.min(end - start);
                    s.flying.push(ask(start, n));
                    if start + n < end {
                        s.todo.insert(start + n, end);
                    }
                }
                let (start, n, res) = s.flying.next().await?;
                if let Ok((f, total)) = &res {
                    let got = f.len as u64;
                    if got > 0 && got < n && start + got < *total {
                        s.todo.insert(start + got, start + n);
                        s.step = got;
                    } else if n >= s.step {
                        // Rows further on may be narrower.
                        s.step = (s.step + s.step.div_ceil(4)).min(PAGE);
                    }
                }
                s.done.insert(start, res);
            }
            None
        }
    })
    .boxed()
}

/// One line for a model: the table, its columns (including nested STRUCTs) and its partition.
pub(super) fn schema_note_pub(t: &TableRef, i: &TableInfo, project: &str) -> String {
    schema_note(t, i, project)
}

fn format_field_schema(f: &Field, depth: usize) -> String {
    if f.fields.is_empty() || depth >= 3 {
        return format!("{} {}", f.name, f.type_label());
    }
    let mut sub: Vec<String> = f.fields.iter().take(16).map(|c| format_field_schema(c, depth + 1)).collect();
    if f.fields.len() > 16 {
        sub.push(format!("+{} more", f.fields.len() - 16));
    }
    let ty = if f.repeated { format!("ARRAY<STRUCT<{}>>", sub.join(", ")) } else { format!("STRUCT<{}>", sub.join(", ")) };
    format!("{} {ty}", f.name)
}

fn schema_note(t: &TableRef, i: &TableInfo, project: &str) -> String {
    let mut cols: Vec<String> = Vec::new();
    let mut total_len = 0usize;
    for f in i.fields.iter().take(60) {
        let s = format_field_schema(f, 0);
        if total_len + s.len() > 4500 && !cols.is_empty() {
            cols.push(format!("+{} more", i.fields.len().saturating_sub(cols.len())));
            break;
        }
        total_len += s.len() + 2;
        cols.push(s);
    }
    let by = i.partition.as_ref().map_or(String::new(), |(c, _)| format!(" partitioned by {c}"));
    format!("-- {} ({}){by}\n", t.sql(project), cols.join(", "))
}

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "per", "has", "have", "with", "each", "most", "from", "which", "who", "all",
    "last", "days", "day", "week", "weeks", "month", "months", "year", "years", "give", "show", "get",
    "find", "count", "total", "sum", "avg", "table", "tables", "view", "query", "select", "where",
    "group", "order", "dashboard", "monitor", "create", "build", "make", "write", "using", "into",
];

const NON_TABLE_EXTS: &[&str] = &[
    "com", "io", "org", "net", "ai", "dev", "gov", "edu", "co", "uk",
    "sql", "csv", "json", "toml", "md", "txt", "yml", "yaml", "parquet", "rs", "py", "js", "ts", "html", "css",
];

fn valid_project_id(s: &str) -> bool {
    let mut b = s.bytes();
    let Some(first) = b.next() else { return false };
    first.is_ascii_alphabetic()
        && s.len() >= 2
        && s.len() <= 63
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_dataset_id(s: &str) -> bool {
    let mut b = s.bytes();
    let Some(first) = b.next() else { return false };
    (first.is_ascii_alphabetic() || first == b'_')
        && s.len() <= 1024
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn valid_table_id(s: &str) -> bool {
    let mut b = s.bytes();
    let Some(first) = b.next() else { return false };
    (first.is_ascii_alphabetic() || first == b'_')
        && s.len() <= 1024
        && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'$' | b'*'))
}

fn parse_qualified_ref(raw: &str, default_project: &str, quoted: bool) -> Option<TableRef> {
    let s = raw.trim().trim_matches('`');
    if s.is_empty() || s.contains("://") || s.to_ascii_uppercase().contains("INFORMATION_SCHEMA") {
        return None;
    }
    // `project:dataset.table`
    if let Some((p, rest)) = s.split_once(':') {
        let (d, t) = rest.split_once('.')?;
        if !t.contains('.') && valid_project_id(p) && valid_dataset_id(d) && valid_table_id(t) {
            return Some(TableRef::new(p, d, t));
        }
        return None;
    }
    let parts: Vec<&str> = s.split('.').collect();
    match parts.as_slice() {
        [p, d, t] => {
            if !quoted && NON_TABLE_EXTS.iter().any(|ext| t.eq_ignore_ascii_case(ext)) {
                return None;
            }
            if valid_project_id(p) && valid_dataset_id(d) && valid_table_id(t) {
                return Some(TableRef::new(p, d, t));
            }
            None
        }
        [d, t] if !default_project.is_empty() => {
            if !quoted {
                if d.len() <= 1 || t.len() <= 1 {
                    return None;
                }
                if NON_TABLE_EXTS.iter().any(|ext| t.eq_ignore_ascii_case(ext)) {
                    return None;
                }
            }
            if valid_dataset_id(d) && valid_table_id(t) {
                return Some(TableRef::new(default_project, d, t));
            }
            None
        }
        _ => None,
    }
}

/// Extracts explicit BigQuery table references (`project.dataset.table`,
/// `project:dataset.table`, or `dataset.table`, backticked or unquoted) from a
/// natural-language prompt or SQL text.
pub(crate) fn extract_prompt_table_refs(text: &str, default_project: &str) -> Vec<TableRef> {
    let mut out = Vec::new();
    let mut push = |r: TableRef| {
        if !out.contains(&r) {
            out.push(r);
        }
    };
    // 1. Backtick-quoted spans first.
    let mut rest = text;
    while let Some((_, after)) = rest.split_once('`') {
        let Some((inside, tail)) = after.split_once('`') else { break };
        if let Some(r) = parse_qualified_ref(inside, default_project, true) {
            push(r);
        }
        rest = tail;
    }
    // 2. Unquoted whitespace-delimited tokens containing `.` or `:`.
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\'' | '?' | '!' | '`' | '.' | ':'));
        if (tok.contains('.') || tok.contains(':'))
            && let Some(r) = parse_qualified_ref(tok, default_project, false)
        {
            push(r);
        }
    }
    out
}

/// Extracts concrete table references AND `(project, dataset)` scopes from an
/// `INFORMATION_SCHEMA` probe or BigQuery error message for `$0` metadata lookup.
pub(crate) fn extract_sql_table_hints(text: &str, default_project: &str) -> (Vec<TableRef>, Vec<(String, String)>) {
    let mut tables = extract_prompt_table_refs(text, default_project);
    let mut datasets: Vec<(String, String)> = Vec::new();
    let mut push_ds = |p: String, d: String| {
        if !datasets.iter().any(|x| x.0 == p && x.1 == d) {
            datasets.push((p, d));
        }
    };
    // Detect `project.dataset.INFORMATION_SCHEMA...` or `dataset.INFORMATION_SCHEMA...`
    for raw in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
        let tok = raw.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '.'));
        let upper = tok.to_ascii_uppercase();
        if let Some(idx) = upper.find("INFORMATION_SCHEMA") {
            let prefix = tok[..idx].trim_end_matches('.');
            if let Some((p, d)) = prefix.split_once(':') {
                if valid_project_id(p) && valid_dataset_id(d) {
                    push_ds(p.to_string(), d.to_string());
                }
            } else {
                let parts: Vec<&str> = prefix.split('.').collect();
                match parts.as_slice() {
                    [p, d] if valid_project_id(p) && valid_dataset_id(d) => push_ds((*p).into(), (*d).into()),
                    [d] if !default_project.is_empty() && valid_dataset_id(d) => push_ds(default_project.into(), (*d).into()),
                    _ => {}
                }
            }
        }
    }
    // Pair any quoted table_name literals (e.g. `WHERE table_name IN ('clickouts', 'session_started')`)
    // with the discovered dataset(s).
    if !datasets.is_empty() {
        let mut rest = text;
        while let Some((_, after)) = rest.split_once('\'') {
            let Some((lit, tail)) = after.split_once('\'') else { break };
            let lit = lit.trim();
            if lit.len() >= 2
                && !lit.contains(' ')
                && !lit.to_ascii_uppercase().contains("INFORMATION_SCHEMA")
                && valid_table_id(lit)
            {
                for (p, d) in &datasets {
                    let r = TableRef::new(p, d, lit);
                    if !tables.contains(&r) {
                        tables.push(r);
                    }
                }
            }
            rest = tail;
        }
    }
    (tables, datasets)
}

pub(crate) fn prompt_tokens(request: &str) -> (Vec<String>, Vec<String>) {
    let low = request.to_ascii_lowercase();
    let intact: Vec<String> = low
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|w| w.trim_matches('_'))
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(w))
        .map(String::from)
        .collect();
    let sub: Vec<String> = low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(w))
        .map(|w| w.trim_end_matches('s').to_string())
        .collect();
    (intact, sub)
}

fn score_table_name(r: &TableRef, active_project: &str, usage: u32, intact: &[String], words: &[String]) -> u32 {
    let tbl = r.table.to_ascii_lowercase();
    let tbl_stem = tbl.trim_end_matches('*').trim_end_matches('_');
    let tbl_sing = tbl_stem.trim_end_matches('s');
    let ds = r.dataset.to_ascii_lowercase();
    let mut score = 0u32;
    for tok in intact {
        let tok_sing = tok.trim_end_matches('s');
        if tbl == *tok || tbl_stem == *tok || (tok_sing.len() > 2 && tbl_sing == tok_sing) {
            score += 1000;
        } else if tbl.contains(tok.as_str()) {
            score += 180;
        } else if ds.contains(tok.as_str()) {
            score += 50;
        }
    }
    for w in words {
        if tbl.contains(w.as_str()) {
            score += 90;
        } else if ds.contains(w.as_str()) {
            score += 40;
        }
    }
    if score > 0 || usage > 0 {
        if r.project == active_project {
            score += 40;
        }
        score += usage.min(80);
    } else if r.project == active_project {
        score += 10;
    }
    score
}

/// Ranks candidate tables across ALL cached projects (with date shards folded),
/// query history usage, and SQLite schema cache. Preserves `snake_case` tokens
/// so bare table names like `clickouts` and `session_started` match cleanly.
pub(crate) fn rank_catalog_tables(
    cat: &crate::catalog::Catalog,
    request: &str,
    project: &str,
    pinned: &[TableRef],
) -> (Vec<(u32, TableRef)>, Vec<String>, Vec<String>) {
    let (intact, words) = prompt_tokens(request);
    let mut seen: HashSet<TableRef> = pinned.iter().cloned().collect();
    let mut ranked: Vec<(u32, TableRef)> = Vec::new();
    let mut consider = |raw: TableRef| {
        let usage = cat.usage.get(&raw).copied().unwrap_or(0);
        let concrete = cat.concrete(&raw);
        let usage = usage.max(cat.usage.get(&concrete).copied().unwrap_or(0));
        if !seen.insert(concrete.clone()) {
            return;
        }
        let sc = score_table_name(&raw, project, usage, &intact, &words).max(score_table_name(&concrete, project, usage, &intact, &words));
        ranked.push((sc, concrete));
    };
    for (r, _) in cat.each_listed() {
        consider(r);
    }
    for r in cat.usage.keys() {
        consider(r.clone());
    }
    for r in cat.infos.keys() {
        consider(r.clone());
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
    ranked.truncate(24);
    (ranked, intact, words)
}

/// Lists datasets in the active project whose tables haven't been loaded into the
/// catalog yet, prioritizing dataset names overlapping the prompt (capped at 40).
pub(super) fn unloaded_datasets_for(cat: &crate::catalog::Catalog, project: &str, intact: &[String], words: &[String]) -> Vec<(String, String)> {
    let Some(ds) = cat.datasets.get(project) else { return vec![] };
    let mut unloaded: Vec<(u32, (String, String))> = ds
        .iter()
        .filter(|d| !cat.tables.contains_key(&(project.to_string(), d.id.clone())))
        .map(|d| {
            let low = d.id.to_ascii_lowercase();
            let hits = intact.iter().filter(|w| low.contains(w.as_str())).count() as u32 * 2
                + words.iter().filter(|w| low.contains(w.as_str())).count() as u32;
            (hits, (project.to_string(), d.id.clone()))
        })
        .collect();
    unloaded.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.1.cmp(&b.1.1)));
    unloaded.truncate(40);
    unloaded.into_iter().map(|x| x.1).collect()
}

/// Concurrently lists tables in unloaded datasets at `$0` cost to resolve bare
/// table names even when a project has many datasets.
pub(super) async fn discover_in_unloaded_datasets(
    bq: &crate::bq::Client,
    tx: &std::sync::mpsc::Sender<Msg>,
    active_project: &str,
    datasets: &[(String, String)],
    intact: &[String],
    words: &[String],
    pinned: &[TableRef],
) -> Vec<(u32, TableRef)> {
    let futs = datasets.iter().cloned().map(|(p, d)| {
        let bq = bq.clone();
        async move { (p.clone(), d.clone(), bq.tables(&p, &d).await) }
    });
    let mut stream = futures::stream::iter(futs).buffer_unordered(8);
    let mut hits = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(4);
    while let Ok(Some((p, d, res))) = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), stream.next()).await {
        if let Ok(ts) = res {
            let folded = crate::catalog::fold_shards(&ts);
            for item in &folded {
                let raw = TableRef::new(&p, &d, &item.id);
                let sc = score_table_name(&raw, active_project, 0, intact, words);
                if sc >= 130 {
                    // Resolve wildcard `name_*` to the newest concrete shard in `ts`.
                    let concrete = if let Some(stem) = item.id.strip_suffix('*') {
                        ts.iter()
                            .filter(|x| x.id.starts_with(stem))
                            .map(|x| &x.id)
                            .max()
                            .map_or_else(|| raw.clone(), |id| TableRef::new(&p, &d, id))
                    } else {
                        raw
                    };
                    if !pinned.contains(&concrete) {
                        hits.push((sc, concrete));
                    }
                }
            }
            _ = tx.send(Msg::Tables(p, d, Ok(ts)));
        }
    }
    hits
}

/// Fetches a table's `$0` schema; if the table name ends with `*` (wildcard shard),
/// resolves it to the newest concrete shard in that dataset first.
pub(super) async fn fetch_table_or_shard(bq: &crate::bq::Client, orig: TableRef) -> (anyhow::Result<TableInfo>, TableRef, TableRef) {
    if let Some(stem) = orig.table.strip_suffix('*')
        && let Ok(ts) = bq.tables(&orig.project, &orig.dataset).await
        && let Some(latest) = ts.iter().filter(|x| x.id.starts_with(stem)).map(|x| &x.id).max()
    {
        let resolved = TableRef::new(&orig.project, &orig.dataset, latest);
        let res = bq.table(&resolved).await;
        return (res, orig, resolved);
    }
    let res = bq.table(&orig).await;
    (res, orig.clone(), orig)
}

/// Builds a `$0` dynamic schema lookup closure for `ai::draft()`: whenever the
/// model probes `INFORMATION_SCHEMA` or hits an ungrounded table error during
/// repair, fetches the real BigQuery table schemas / dataset table list and
/// returns them as prompt notes.
pub(super) fn make_schema_lookup(
    bq: crate::bq::Client,
    tx: std::sync::mpsc::Sender<Msg>,
    project: String,
    known: Arc<tokio::sync::Mutex<HashSet<TableRef>>>,
) -> impl Fn(String) -> futures::future::BoxFuture<'static, Option<String>> {
    move |text: String| {
        let (bq, tx, project, known) = (bq.clone(), tx.clone(), project.clone(), known.clone());
        async move {
            let (cand_tables, cand_datasets) = extract_sql_table_hints(&text, &project);
            let mut to_fetch = Vec::new();
            {
                let mut seen = known.lock().await;
                for t in cand_tables {
                    if seen.insert(t.clone()) {
                        to_fetch.push(t);
                    }
                }
            }
            let mut out = String::new();
            let mut futs = futures::stream::iter(to_fetch.into_iter().take(8).map(|t| {
                let bq = bq.clone();
                async move { fetch_table_or_shard(&bq, t).await }
            }))
            .buffer_unordered(4);
            while let Some((res, _, resolved)) = futs.next().await {
                if let Ok(info) = res {
                    out.push_str(&schema_note(&resolved, &info, &project));
                    _ = tx.send(Msg::Table(resolved, Ok(info)));
                }
            }
            // If an INFORMATION_SCHEMA probe targeted a dataset and we didn't get
            // specific table schemas yet, list the dataset's tables at $0 cost.
            if out.is_empty() && !cand_datasets.is_empty() {
                for (p, d) in cand_datasets.into_iter().take(3) {
                    if let Ok(ts) = bq.tables(&p, &d).await {
                        let names: Vec<String> = crate::catalog::fold_shards(&ts).into_iter().take(30).map(|t| t.id.clone()).collect();
                        if !names.is_empty() {
                            out.push_str(&format!("-- Tables in `{p}.{d}`: {}\n", names.join(", ")));
                        }
                        _ = tx.send(Msg::Tables(p, d, Ok(ts)));
                    }
                }
            }
            (!out.is_empty()).then_some(out)
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;

    /// BigQuery ends a response at 10 MB: here after 3000 rows, and after
    /// 20,000 of the narrower ones that begin at row 60,000.
    #[tokio::test]
    async fn wide_rows_arrive_in_order_as_soon_as_they_can() {
        const ALL: u64 = 200_000;
        let (base, seen) = crate::bq::client::tests::spawn_mock(|_, req, _, _| {
            let arg = |k: &str| req.split(['?', '&', ' ']).find_map(|x| x.strip_prefix(k)).unwrap().parse::<u64>().unwrap();
            let (start, want) = (arg("startIndex="), arg("maxResults="));
            let end = ALL.min(start + want.min(if start < 60_000 { 3000 } else { 20_000 }));
            let rows: Vec<String> = (start..end).map(|i| format!(r#"{{"f":[{{"v":"{i}"}}]}}"#)).collect();
            (200, vec![], format!(r#"{{"totalRows":"{ALL}","rows":[{}]}}"#, rows.join(",")))
        })
        .await;
        let bq = crate::bq::Client::with_mock(&base, vec![], 1);
        let fields = Arc::new(vec![Field::new("id", Ty::Int)]);
        let mut s = pages(bq, Source::Table(TableRef::new("p", "d", "t")), fields, 500, ALL);
        let mut next = 500;
        while let Some((start, res, last)) = s.next().await {
            let (f, total) = res.unwrap();
            assert_eq!((start, total), (next, ALL));
            assert!((0..f.len).all(|r| f.cols[0].num(r) == Some((start + r as u64) as f64)));
            if start == 500 {
                assert_eq!(f.len, 3000, "the first part does not wait for the rest of its page");
            }
            next += f.len as u64;
            assert_eq!(last, next == ALL);
        }
        assert_eq!(next, ALL);
        // At least 27: 20 for the wide rows and 7 for the others. Gaps add to that,
        // and how many there are depends on the order in which answers come: 43
        // when it is the order of the requests, 53 at most in 40,000 random ones.
        let n = seen.lock().unwrap().len();
        assert!(n <= 60, "{n} requests");
    }

    #[test]
    fn extracts_explicit_qualified_table_refs_from_prompt() {
        let prompt = "give me last 7 days of clicks for my-prod.analytics.clickouts and my-prod.analytics.session_started, plus `other-proj:raw_ds.events_*` and web.users (ignore v1.2, 3.14, e.g., orders.csv, context.md, example.com)";
        let refs = extract_prompt_table_refs(prompt, "default-proj");
        assert_eq!(
            refs,
            vec![
                TableRef::new("other-proj", "raw_ds", "events_*"),
                TableRef::new("my-prod", "analytics", "clickouts"),
                TableRef::new("my-prod", "analytics", "session_started"),
                TableRef::new("default-proj", "web", "users"),
            ]
        );
    }

    #[test]
    fn extracts_sql_table_hints_from_information_schema_probe() {
        let sql = "SELECT column_name, data_type FROM `my-prod.web.INFORMATION_SCHEMA.COLUMNS` WHERE table_name IN ('clickouts', 'session_started')";
        let (tables, datasets) = extract_sql_table_hints(sql, "default-proj");
        assert_eq!(datasets, vec![("my-prod".into(), "web".into())]);
        assert!(tables.contains(&TableRef::new("my-prod", "web", "clickouts")), "{tables:?}");
        assert!(tables.contains(&TableRef::new("my-prod", "web", "session_started")), "{tables:?}");
    }

    #[test]
    fn ranks_bare_table_names_across_projects_shards_and_usage() {
        let mut cat = Catalog::default();
        // 100 daily shards in active project should fold into 1 entry instead of flooding the 24-table cap.
        let shards: Vec<TableItem> = (1..=100)
            .map(|d| TableItem { id: format!("noise_2026{:04}", d), ..Default::default() })
            .collect();
        cat.put_tables("active-proj", "logs", shards);
        // `clickouts` lives in another cached project!
        cat.put_tables("warehouse-proj", "web", vec![TableItem { id: "clickouts".into(), ..Default::default() }]);
        // `session_started` was never expanded in Explorer, only seen in query history (`cat.usage`)!
        cat.usage.insert(TableRef::new("warehouse-proj", "web", "session_started"), 12);

        let (ranked, _, _) = rank_catalog_tables(
            &cat,
            "give me last 7 days of clicks from clickouts and session_started",
            "active-proj",
            &[],
        );
        let top2: Vec<&str> = ranked.iter().take(2).map(|x| x.1.table.as_str()).collect();
        assert!(top2.contains(&"clickouts") && top2.contains(&"session_started"), "expected both bare tables in top 2, got: {ranked:?}");

        // Active-project tie-breaker: if active-proj ALSO has `clickouts`, it ranks above warehouse-proj.
        cat.put_tables("active-proj", "analytics", vec![TableItem { id: "clickouts".into(), ..Default::default() }]);
        let (ranked2, _, _) = rank_catalog_tables(&cat, "clicks from clickouts", "active-proj", &[]);
        assert_eq!(ranked2[0].1, TableRef::new("active-proj", "analytics", "clickouts"));
    }

    #[test]
    fn schema_note_expands_nested_structs() {
        let mut val_field = Field::new("value", Ty::Record);
        val_field.fields = vec![Field::new("string_value", Ty::String), Field::new("int_value", Ty::Int)];
        let mut params = Field::new("event_params", Ty::Record);
        params.repeated = true;
        params.fields = vec![Field::new("key", Ty::String), val_field];

        let info = TableInfo {
            fields: vec![Field::new("event_date", Ty::Date), params],
            partition: Some(("event_date".into(), "DAY".into())),
            ..Default::default()
        };
        let note = schema_note(&TableRef::new("p", "ds", "clickouts"), &info, "p");
        assert!(
            note.contains("event_params ARRAY<STRUCT<key STRING, value STRUCT<string_value STRING, int_value INT64>>>"),
            "expected expanded nested STRUCT schema:\n{note}"
        );
        assert!(note.contains("partitioned by event_date"), "{note}");
    }
}
