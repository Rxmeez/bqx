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
use futures::{FutureExt, StreamExt};
use std::collections::HashMap;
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
                    let mut rows = vec![];
                    for (loc, ids) in at {
                        for ids in ids.chunks(50) {
                            match bq.sizes(&billing, &project, &loc, ids).await {
                                Ok(v) => rows.extend(v),
                                // One unreadable dataset fails the whole batch.
                                Err(_) if ids.len() > 1 => {
                                    for d in ids {
                                        rows.extend(bq.sizes(&billing, &project, &loc, std::slice::from_ref(d)).await.unwrap_or_default());
                                    }
                                }
                                Err(_) => {}
                            }
                        }
                    }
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
        let bq = self.bq.clone();
        let known = self.cat.infos.get(&r).cloned();
        self.spawn(|tx| async move {
            let res = async {
                let i = match known {
                    Some(i) => i,
                    None => Arc::new(bq.table(&r).await?),
                };
                if !i.previewable() {
                    anyhow::bail!("{} cannot be previewed for free. Press s to query it instead", i.kind.to_lowercase().replace('_', " "));
                }
                bq.rows(&Source::Table(r.clone()), &Arc::new(i.fields.clone()), 0, 200).await
            }
            .await;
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
        let default_defer = !self.cfg.dbt.defer_target.trim().is_empty();
        let cfg_target = self.cfg.dbt.default_target.clone();
        let cfg_defer = self.cfg.dbt.defer_target.clone();
        let cfg_profiles = (!self.cfg.dbt.profiles_dir.trim().is_empty()).then(|| PathBuf::from(self.cfg.dbt.profiles_dir.trim()));
        let infos_snap = self.cat.infos.clone();
        let Some(q) = self.q() else { return };
        let (key, project) = (q.dry_key, q.project.clone());
        // Single-file dbt path: compile Jinja off the UI thread before BigQuery dry-run.
        if q.cte_override.is_none() && q.is_dbt() {
            let dbt = q.dbt.get_or_insert_with(|| Box::new(DbtTabState { defer: default_defer, ..Default::default() }));
            let raw_sql = q.ed.text().to_string();
            let target_override = if !dbt.target.is_empty() {
                Some(dbt.target.clone())
            } else if !cfg_target.is_empty() {
                Some(cfg_target)
            } else {
                None
            };
            let defer_target = if dbt.defer {
                if !cfg_defer.is_empty() { Some(cfg_defer) } else { Some("prod".into()) }
            } else {
                None
            };
            let opts = crate::dbt::DbtOptions {
                file_path: q.file_path.clone(),
                cwd: std::env::current_dir().ok(),
                fallback_project: project,
                target_override,
                defer_target,
                profiles_dir: cfg_profiles,
                is_incremental: dbt.is_incremental,
                full_refresh: !dbt.is_incremental,
                vars: dbt.vars.clone(),
                existing_tables: infos_snap,
                missing_tables: dbt.missing.clone(),
            };
            let tx = self.tx.clone();
            self.rt.spawn_blocking(move || {
                let res = crate::dbt::compile(&raw_sql, &opts);
                let _ = tx.send(Msg::DbtCompiled { tab, key, res });
            });
            return;
        }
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

    /// Handles the result of off-UI-thread single-file dbt compilation, triggers
    /// `$0` schema fetches for referenced tables, and launches the BigQuery dry-run.
    pub(super) fn got_dbt_compiled(
        &mut self,
        tab: u64,
        key: u64,
        res: std::result::Result<crate::dbt::CompiledModel, crate::dbt::DbtError>,
    ) {
        let Some(q) = self.q_by(tab).filter(|q| q.dry_key == key) else { return };
        match res {
            Ok(compiled) => {
                let compiled_sql = compiled.compiled_sql.clone();
                let needed = compiled.needed_schemas.clone();
                let ref_tables: Vec<TableRef> = compiled.refs.iter().filter(|r| !r.ephemeral).map(|r| r.table.clone()).collect();
                let project = q.project.clone();
                let params: Vec<Param> = q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect();
                let dbt = q.dbt.get_or_insert_with(|| Box::new(DbtTabState::default()));
                dbt.error = None;
                dbt.from_cli = false;
                dbt.compiled = Some(Arc::new(compiled));
                self.scope_cache = None;

                // Fetch `$0` BigQuery metadata for `adapter.get_columns_in_relation` / `defer_target` / autocomplete.
                for t in needed.into_iter().chain(ref_tables) {
                    self.fetch_table(&t, false);
                }

                if compiled_sql.trim().is_empty() {
                    if let Some(q) = self.q_by(tab).filter(|q| q.dry_key == key) {
                        q.dry = Dry::Idle;
                    }
                    return;
                }
                let (bq, o) = (self.bq.clone(), self.opts(params));
                self.spawn(|tx| async move {
                    let res = bq.dry_run(&project, &compiled_sql, &o).await;
                    _ = tx.send(Msg::Dry { tab, key, offset: 0, res });
                });
            }
            Err(err) => {
                let at = if err.file.is_none()
                    && let Some(line1) = err.line
                    && line1 > 0
                    && line1 <= q.ed.line_count()
                {
                    Some(q.ed.line(line1 - 1).start)
                } else {
                    None
                };
                let msg = format!("dbt: {err}");
                let dbt = q.dbt.get_or_insert_with(|| Box::new(DbtTabState::default()));
                dbt.error = Some(err);
                dbt.bq_err_line = None;
                q.dry = Dry::Err(msg, at);
                q.run_after_dry = false;
            }
        }
    }

    pub(super) fn got_dbt_cli_compiled(&mut self, tab: u64, key: u64, res: anyhow::Result<String>) {
        match res {
            Ok(sql) => {
                let Some(q) = self.q_by(tab).filter(|q| q.dry_key == key) else { return };
                let project = q.project.clone();
                let params: Vec<Param> = q.param_list().into_iter().filter(|p| !p.value.is_empty()).collect();
                let dbt = q.dbt.get_or_insert_with(|| Box::new(DbtTabState::default()));
                let mut model = dbt.compiled.as_deref().cloned().unwrap_or(crate::dbt::CompiledModel {
                    project_root: None,
                    project_name: "dbt".into(),
                    target_name: if dbt.target.is_empty() { "dev".into() } else { dbt.target.clone() },
                    available_targets: vec![],
                    this_relation: None,
                    prod_this_relation: None,
                    compiled_sql: String::new(),
                    refs: vec![],
                    needed_schemas: vec![],
                    config: crate::dbt::ModelConfig::default(),
                    uses_run_query: false,
                    warnings: vec![],
                    ephemerals: vec![],
                });
                model.compiled_sql = sql.clone();
                model.uses_run_query = false;
                dbt.compiled = Some(Arc::new(model));
                dbt.error = None;
                dbt.bq_err_line = None;
                dbt.from_cli = true;
                q.dry = Dry::Pending;
                self.toast(Tone::Good, "Compiled via dbt CLI — running BigQuery dry-run");
                let (bq, o) = (self.bq.clone(), self.opts(params));
                self.spawn(|tx| async move {
                    let res = bq.dry_run(&project, &sql, &o).await;
                    _ = tx.send(Msg::Dry { tab, key, offset: 0, res });
                });
            }
            Err(e) => self.toast(Tone::Bad, e.to_string()),
        }
    }

    pub(crate) fn retrigger_dbt_dry(&mut self) {
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return;
        }
        q.dry_key = super::dry_key(q);
        q.dry = Dry::Pending;
        self.timers.dry_at = None;
        self.start_dry();
    }

    pub(crate) fn open_dbt_compiled(&mut self) {
        let Some(q) = self.q() else {
            return self.toast(Tone::Info, "Open a dbt SQL query tab first");
        };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "This tab has no dbt Jinja ({{ / {%). Open a dbt model file first");
        }
        let scroll = q
            .dbt
            .as_ref()
            .and_then(|d| d.bq_err_line)
            .map(|l| l.saturating_sub(4))
            .unwrap_or(0);
        if q.dbt.as_ref().is_none_or(|d| d.compiled.is_none() && d.error.is_none()) {
            self.retrigger_dbt_dry();
        }
        self.overlay = Some(Overlay::CompiledSql { scroll });
    }

    pub(crate) fn toggle_dbt_incremental(&mut self) {
        let default_defer = !self.cfg.dbt.defer_target.trim().is_empty();
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "Active tab is not a dbt Jinja model");
        }
        let d = q.dbt.get_or_insert_with(|| Box::new(DbtTabState { defer: default_defer, ..Default::default() }));
        d.is_incremental = !d.is_incremental;
        let on = d.is_incremental;
        self.retrigger_dbt_dry();
        self.toast(Tone::Info, if on { "dbt is_incremental() = true" } else { "dbt is_incremental() = false (full refresh)" });
    }

    pub(crate) fn toggle_dbt_defer(&mut self) {
        let defer_lbl = if self.cfg.dbt.defer_target.trim().is_empty() { "prod".to_string() } else { self.cfg.dbt.defer_target.clone() };
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "Active tab is not a dbt Jinja model");
        }
        let d = q.dbt.get_or_insert_with(|| Box::new(DbtTabState::default()));
        d.defer = !d.defer;
        let on = d.defer;
        self.retrigger_dbt_dry();
        self.toast(Tone::Info, if on { format!("dbt defer enabled -> {defer_lbl}") } else { "dbt defer disabled".into() });
    }

    pub(crate) fn open_dbt_targets(&mut self) {
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "Active tab is not a dbt Jinja model");
        }
        let mut targets: Vec<String> = q
            .dbt
            .as_ref()
            .and_then(|d| d.compiled.as_ref())
            .map(|c| c.available_targets.clone())
            .unwrap_or_default();
        if targets.is_empty() {
            targets = vec!["dev".into(), "prod".into()];
        }
        let active = q
            .dbt
            .as_ref()
            .and_then(|d| (!d.target.is_empty()).then(|| d.target.clone()).or_else(|| d.compiled.as_ref().map(|c| c.target_name.clone())))
            .unwrap_or_else(|| "dev".into());
        let items: Vec<super::overlay::PickItem> = targets
            .into_iter()
            .enumerate()
            .map(|(id, name)| super::overlay::PickItem {
                right: if name == active { "active".into() } else { String::new() },
                label: name,
                icon: "◈",
                id,
                kind: super::overlay::PickKind::DbtTargets,
                ..Default::default()
            })
            .collect();
        self.pick(super::overlay::PickKind::DbtTargets, items);
    }

    pub(crate) fn set_dbt_target(&mut self, target: &str) {
        let default_defer = !self.cfg.dbt.defer_target.trim().is_empty();
        let Some(q) = self.q() else { return };
        let d = q.dbt.get_or_insert_with(|| Box::new(DbtTabState { defer: default_defer, ..Default::default() }));
        d.target = target.trim().to_string();
        d.missing.clear();
        let t = d.target.clone();
        self.retrigger_dbt_dry();
        self.toast(Tone::Good, format!("dbt target -> {t}"));
    }

    pub(crate) fn open_dbt_vars(&mut self) {
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "Active tab is not a dbt Jinja model");
        }
        let cur = q
            .dbt
            .as_ref()
            .map(|d| {
                d.vars
                    .iter()
                    .map(|(k, v)| match v {
                        serde_json::Value::String(s) => format!("{k}={s}"),
                        other => format!("{k}={other}"),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        self.prompt(
            super::overlay::PromptKind::DbtVars,
            "dbt var() overrides",
            "Comma-separated key=value pairs (e.g. start_date=2025-01-01, limit=100) or JSON object",
            cur,
        );
    }

    pub(crate) fn apply_dbt_vars(&mut self, raw: &str) {
        let default_defer = !self.cfg.dbt.defer_target.trim().is_empty();
        let parsed = crate::dbt::parse_vars_input(raw);
        let Some(q) = self.q() else { return };
        let d = q.dbt.get_or_insert_with(|| Box::new(DbtTabState { defer: default_defer, ..Default::default() }));
        d.vars = parsed;
        let n = d.vars.len();
        self.retrigger_dbt_dry();
        self.toast(Tone::Good, if n == 0 { "Cleared dbt var() overrides".into() } else { format!("Set {n} dbt var() override{}", if n == 1 { "" } else { "s" }) });
    }

    pub(crate) fn compile_dbt_cli(&mut self) {
        let tab = self.tab().id;
        let dbt_cmd = self.cfg.dbt.dbt_cmd.clone();
        let profiles_dir = (!self.cfg.dbt.profiles_dir.trim().is_empty()).then(|| PathBuf::from(self.cfg.dbt.profiles_dir.trim()));
        let Some(q) = self.q() else { return };
        if !q.is_dbt() {
            return self.toast(Tone::Info, "Active tab is not a dbt Jinja model");
        }
        let key = q.dry_key;
        let sql = q.ed.text().to_string();
        let root = q
            .dbt
            .as_ref()
            .and_then(|d| d.compiled.as_ref().and_then(|c| c.project_root.clone()))
            .or_else(|| crate::dbt::find_project_root(q.file_path.as_deref(), std::env::current_dir().ok().as_deref()));
        let Some(root) = root else {
            return self.toast(Tone::Warn, "No dbt_project.yml found for dbt CLI compile");
        };
        let target = q.dbt.as_ref().and_then(|d| (!d.target.is_empty()).then(|| d.target.clone()));
        let vars = q.dbt.as_ref().map(|d| d.vars.clone()).unwrap_or_default();
        self.toast(Tone::Info, format!("Running `{dbt_cmd} compile --inline`…"));
        let tx = self.tx.clone();
        self.rt.spawn_blocking(move || {
            let res = crate::dbt::cli_fallback::compile_via_dbt_cli(
                &dbt_cmd,
                &root,
                &sql,
                target.as_deref(),
                profiles_dir.as_deref(),
                &vars,
            );
            let _ = tx.send(Msg::DbtCliCompiled { tab, key, res });
        });
    }

    pub(crate) fn dbt_versus_prod(&mut self) {
        let Some(q) = self.q() else { return };
        let Some(compiled) = q.dbt.as_ref().and_then(|d| d.compiled.as_ref()).cloned() else {
            return self.toast(Tone::Info, "Compile a dbt model first before comparing against prod");
        };
        let Some(prod_rel) = compiled.prod_this_relation.clone().or_else(|| compiled.this_relation.clone()) else {
            return self.toast(Tone::Info, "No prod {{ this }} relation configured in profiles.yml");
        };
        let a = super::versus::Operand {
            name: format!("prod: {}", prod_rel.table),
            sql: format!("SELECT * FROM `{}`.`{}`.`{}`", prod_rel.project, prod_rel.dataset, prod_rel.table),
        };
        let b = super::versus::Operand {
            name: format!("{}: {}", compiled.target_name, self.tab().title),
            sql: compiled.compiled_sql.trim().trim_end_matches(';').to_string(),
        };
        self.versus_operands(a, b);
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
    /// filled in and expensive queries are confirmed first.
    pub fn run(&mut self, forced: bool) {
        let (usd, limit, cap) = (self.cfg.usd_per_tib, self.cfg.confirm_above_usd, self.cfg.max_gb_billed);
        let remembered = |s: &crate::store::Store, n: &str| s.get(&format!("param/{n}")).unwrap_or_default();
        let Some(q) = self.q() else { return };
        if matches!(q.state, RunState::Running { .. }) {
            return self.toast(Tone::Info, "Already running. Ctrl+X in results cancels it");
        }
        if q.exec_sql().trim().trim_end_matches(';').is_empty() {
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
            // Show the problem; a second press runs it regardless.
            Dry::Err(m, _) => match &q.state {
                RunState::Failed(p) if *p == m => self.launch(),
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
        q.show_plan = false;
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
                let table = match &src {
                    Source::Table(t) => Some(t.clone()),
                    Source::Job(j) => bq.job(j).await.ok().and_then(|j| j.dest),
                };
                if let Some(table) = table {
                    let expected = crate::grid::frame::Frame::new((*fields).clone());
                    let mut seen = 0u64;
                    let mut delivered = from;
                    let mut compat_checked = false;
                    let tx_s = tx.clone();
                    let row_limit = (to < total).then_some(to);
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
                            let flen = f.len as u64;
                            if seen + flen <= from {
                                seen += flen;
                                return Ok(());
                            }
                            let chunk = if seen < from {
                                let skip = (from - seen) as usize;
                                let cols: Vec<usize> = (0..f.cols.len()).collect();
                                let rows: Vec<u32> = (skip as u32..f.len as u32).collect();
                                f.take(&cols, &rows)
                            } else {
                                f
                            };
                            seen += flen;
                            let got = chunk.len as u64;
                            if got > 0 {
                                let start = delivered;
                                delivered += got;
                                tx_s.send(Msg::Rows { tab, gen_id, start, res: Ok((chunk, total.max(delivered))), last: false })
                                    .map_err(|_| anyhow::anyhow!("UI closed"))?;
                            }
                            Ok(())
                        })
                        .await;
                    if res.is_ok() {
                        let empty = crate::grid::frame::Frame::new((*fields).clone());
                        _ = tx.send(Msg::Rows { tab, gen_id, start: delivered, res: Ok((empty, total.max(delivered))), last: true });
                        return;
                    }
                    // If the project lacks Storage Read API permissions/enablement, stop retrying it this session.
                    if let Err(ref e) = res {
                        let msg = e.to_string().to_ascii_lowercase();
                        if msg.contains("permission") || msg.contains("403") || msg.contains("not been used") || msg.contains("disabled") {
                            storage_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    // If Storage API failed before delivering any rows (or partway), resume cleanly via REST.
                    rest_from = delivered;
                    if rest_from >= to {
                        let empty = crate::grid::frame::Frame::new((*fields).clone());
                        _ = tx.send(Msg::Rows { tab, gen_id, start: rest_from, res: Ok((empty, total)), last: true });
                        return;
                    }
                }
            }
            let mut s = pages(bq, src, fields, rest_from, to);
            while let Some((start, res)) = s.next().await {
                let (bad, last) = (res.is_err(), start + PAGE >= to);
                if tx.send(Msg::Rows { tab, gen_id, start, res, last }).is_err() || bad {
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
        let bq = self.bq.clone();
        let use_storage = self.cfg.storage_read_api;
        let billing = self.bill_to();
        let Some(g) = self.grid() else { return };
        let (src, fields, total) = (g.source.clone(), g.fields.clone(), g.total);
        if let (true, Some(src)) = (all, src) {
            self.exporting = Some((0, total));
            self.spawn(|tx| async move {
                let res = async {
                    let mut w = Writer::create(&path, format, &fields)?;
                    let mut n = 0;
                    let mut done_fast = false;
                    if use_storage {
                        let table = match &src {
                            Source::Table(t) => Some(t.clone()),
                            Source::Job(j) => bq.job(j).await.ok().and_then(|j| j.dest),
                        };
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
                                        _ = tx2.send(Msg::ExportProgress(written, total));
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
                                bq.read_table_storage(&billing, &table, &[], None, |f| {
                                    n += f.len as u64;
                                    w.write(&f)?;
                                    _ = tx2.send(Msg::ExportProgress(n, total));
                                    Ok(())
                                })
                                .await
                            };
                            if fast.is_ok() {
                                if format == Format::Parquet {
                                    return anyhow::Ok((path, n));
                                }
                                done_fast = true;
                            } else {
                                // Fall back cleanly to REST pagination if Storage API isn't enabled/permitted.
                                n = 0;
                                w = Writer::create(&path, format, &fields)?;
                            }
                        }
                    }
                    if !done_fast {
                        let mut s = pages(bq, src, fields, 0, total);
                        while let Some((_, r)) = s.next().await {
                            let (f, _) = r?;
                            n += f.len as u64;
                            w = tokio::task::spawn_blocking(move || w.write(&f).map(|()| w)).await??;
                            _ = tx.send(Msg::ExportProgress(n, total));
                        }
                    }
                    w.finish()?;
                    anyhow::Ok((path, n))
                }
                .await;
                _ = tx.send(Msg::ExportDone(res));
            });
            return;
        }
        let s = g.top();
        let (frame, cols, rows) = (s.frame.clone(), s.visible_src(), s.targets());
        self.exporting = Some((0, rows.len() as u64));
        let tx = self.tx.clone();
        self.rt.spawn_blocking(move || {
            let f = frame.take(&cols, &rows);
            let res = crate::export::write_file(&path, format, &f).map(|()| (path, f.len as u64));
            _ = tx.send(Msg::ExportDone(res));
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

    /// Writes (or repairs) a query with the local model. The draft is dry-run
    /// and any error is fed back, twice at most; `bad` says it is still wrong.
    pub fn ask(&mut self, request: &str) {
        if !self.need_ai(Action::Ask) {
            return;
        }
        let words: Vec<String> = request.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2 && !["the", "and", "for", "per", "has", "have", "with", "each", "most", "from", "which", "who", "all"].contains(w)).map(|w| w.trim_end_matches('s').to_string()).collect();
        let project = self.project.clone();
        let tab = self.tab().id;
        let mut tables = vec![];
        let mut current = String::new();
        if let Some(q) = self.q() {
            current = q.statement_text().trim().to_string();
            tables = crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables();
        }
        // Rank the project's tables by name overlap with the request, then use.
        let mut ranked: Vec<(u32, TableRef)> = self
            .cat
            .each_table()
            .filter(|(r, _)| r.project == project && !tables.contains(r))
            .map(|(r, _)| {
                let n = format!("{} {}", r.dataset, r.table).to_lowercase();
                let hits = words.iter().filter(|w| n.contains(w.as_str())).count() as u32;
                (hits * 100 + self.cat.usage.get(&r).copied().unwrap_or(0).min(50), r)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
        // Names alone miss much: the columns of the best ones decide.
        ranked.truncate(24);
        let mut infos: HashMap<TableRef, Arc<TableInfo>> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter_map(|t| Some((t.clone(), self.cat.infos.get(t)?.clone()))).collect();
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
            let missing: Vec<TableRef> = tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| !infos.contains_key(t)).cloned().collect();
            let mut found = futures::stream::iter(missing.into_iter().map(|t| { let bq = bq.clone(); async move { (bq.table(&t).await, t) } })).buffer_unordered(8);
            while let Some((i, t)) = found.next().await {
                if let Ok(i) = i {
                    infos.insert(t.clone(), Arc::new(i.clone()));
                    _ = tx.send(Msg::Table(t, Ok(i)));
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
            let res = async {
                let check = |s: String| {
                    let (bq, project, o) = (bq.clone(), project.clone(), o.clone());
                    async move { bq.dry_run(&project, &s, &o).await.map(|_| ()) }.boxed()
                };
                let (sql, wrong) = ai::draft(&ai, &m, &user, &asked, &values, check, step, write, think).await?;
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
            self.toast(Tone::Info, "The AI model is still working");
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
            q.show_plan = false;
        }
        self.focus = Focus::Editor;
        let prompt = format!(
            "Optimize this BigQuery SQL to eliminate the execution bottlenecks below while keeping the exact same output columns and semantics. Filter early, avoid unnecessary shuffles/skew, and prune unused columns.\n{details}"
        );
        self.ask(&prompt);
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
            let res = ai.chat(&m, "You are a concise senior data engineer. Plain text, no markdown.", &user, 0.1, |s| _ = t.send(Msg::AiText { id, text: s.into() })).await;
            _ = tx.send(Msg::AiDone { id, res, sql: false, bad: false, note: Default::default() });
        });
        self.ai.work = Some(AiWork::new(id, tab, false, "reading the query", 0, stop));
    }
}

type Page = (u64, anyhow::Result<(crate::grid::frame::Frame, u64)>);

/// Ordered stream of row pages, six requests in flight.
pub(super) fn pages(bq: crate::bq::Client, src: Source, fields: Arc<Vec<Field>>, from: u64, to: u64) -> futures::stream::BoxStream<'static, Page> {
    let starts: Vec<u64> = (from..to).step_by(PAGE as usize).collect();
    futures::stream::iter(starts)
        .map(move |s| {
            let (bq, src, fields) = (bq.clone(), src.clone(), fields.clone());
            async move { (s, bq.rows(&src, &fields, s, PAGE.min(to - s)).await) }
        })
        .buffered(6)
        .boxed()
}

/// One line for a model: the table, its columns and its partition.
pub(super) fn schema_note_pub(t: &TableRef, i: &TableInfo, project: &str) -> String {
    schema_note(t, i, project)
}

fn schema_note(t: &TableRef, i: &TableInfo, project: &str) -> String {
    let cols: Vec<_> = i.fields.iter().take(60).map(|f| format!("{} {}", f.name, f.type_label())).collect();
    let by = i.partition.as_ref().map_or(String::new(), |(c, _)| format!(" partitioned by {c}"));
    format!("-- {} ({}){by}\n", t.sql(project), cols.join(", "))
}
