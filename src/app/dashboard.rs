//! Runtime state, Widget Studio live preview, shared filter dropdowns, and
//! cost-safe parallel refresh for disposable mini-dashboards.
use super::action::Action;
use super::overlay::{Input, Overlay, PickItem, PickKind};
use super::state::*;
use super::{App, Msg, Tone};
use crate::bq::client::{FirstPage, Source};
use crate::bq::types::*;
use crate::dashboard::{
    self, CardWidth, ChartCfg, DATE_PRESETS, DashFilter, DashboardDef, FrameSnap, WidgetDef, WidgetKind,
};
use crate::editor::Editor;
use crate::grid::chart::{self, Agg, GRAINS, Grain};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind as SheetKind, Sheet};
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::path::PathBuf;
use std::sync::Arc;

/// Live runtime state of one widget on a `DashboardTab`.
#[derive(Default)]
pub struct WidgetRun {
    pub frame: Option<Arc<Frame>>,
    pub chart_sheet: Option<Sheet>,
    pub dry: Dry,
    pub dry_key: u64,
    pub run_id: u64,
    pub running: bool,
    pub stale: bool,
    pub error: Option<String>,
    pub updated_at: i64,
    pub took: i64,
    pub job_id: Option<JobId>,
}

/// Active mini-dashboard tab.
pub struct DashboardTab {
    pub path: PathBuf,
    pub def: DashboardDef,
    pub widgets: Vec<WidgetRun>,
    pub sel: usize,
    pub scroll: usize,
    /// When zoomed into a widget with `Enter`, this holds its full interactive `Grid`.
    pub zoomed: Option<usize>,
    pub zoom_grid: Option<Grid>,
    /// Last rendered total content height (rows), for scroll clamping.
    pub content_h: usize,
    pub view_h: usize,
}

impl DashboardTab {
    pub fn total_dry(&self) -> (u64, bool, bool) {
        let mut bytes = 0u64;
        let mut unknown = false;
        let mut pending = false;
        for w in &self.widgets {
            match &w.dry {
                Dry::Ok(d) => {
                    bytes = bytes.saturating_add(d.bytes);
                    unknown |= d.unknown;
                }
                Dry::Pending => pending = true,
                _ => {}
            }
        }
        (bytes, unknown, pending)
    }

    pub fn any_running(&self) -> bool {
        self.widgets.iter().any(|w| w.running)
    }

    pub fn any_stale(&self) -> bool {
        self.widgets.iter().any(|w| w.stale)
    }

    pub fn last_updated(&self) -> i64 {
        self.widgets.iter().map(|w| w.updated_at).max().unwrap_or(0)
    }

    /// Rebuilds the cached chart `Sheet` for widget `i` from its current `Frame` & config.
    pub fn rebuild_widget(&mut self, i: usize) {
        let Some(def) = self.def.widgets.get(i) else { return };
        let Some(run) = self.widgets.get_mut(i) else { return };
        run.chart_sheet = if def.kind == WidgetKind::Chart
            && let Some(f) = &run.frame
        {
            let cfg = def.chart.clone().unwrap_or_default();
            dashboard::build_chart_sheet(f, &cfg)
        } else {
            None
        };
    }

    /// Auto-harvests distinct values from already-loaded widget frames whose
    /// column name matches `filter_name` (free dropdown backup!).
    pub fn harvested_values(&self, filter_name: &str) -> Vec<String> {
        let mut vals = vec![];
        for w in &self.widgets {
            let Some(f) = &w.frame else { continue };
            let Some(ci) = f.fields.iter().position(|c| c.name.eq_ignore_ascii_case(filter_name)) else { continue };
            for r in 0..f.len.min(500) {
                if !f.cols[ci].is_null(r) {
                    let v = f.text(ci, r);
                    if !v.is_empty() && !vals.contains(&v) {
                        vals.push(v);
                        if vals.len() >= 40 {
                            return vals;
                        }
                    }
                }
            }
        }
        vals.sort();
        vals
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StudioFocus {
    Controls,
    Sql,
}

/// Interactive preview workbench for creating or editing a dashboard widget
/// (both from "Pin to dashboard" in a query tab and `+`/`e` inside a dashboard).
pub struct WidgetStudio {
    /// Target dashboard path if pinned to an existing dashboard (`None` creates a new one).
    pub dash_path: Option<PathBuf>,
    pub dash_choices: Vec<(Option<PathBuf>, String)>,
    pub dash_sel: usize,
    pub new_dash_name: Input,
    /// `Some(idx)` when editing an existing widget on the active dashboard tab.
    pub edit_idx: Option<usize>,
    pub id: String,
    pub title: Input,
    pub kind: WidgetKind,
    /// Line (`false`) vs Bar (`true`) when `kind == Chart`.
    pub bars: bool,
    pub width: CardWidth,
    pub x: usize,
    /// Selected Y column indices (1 for single/long-series, multiple for wide multi-series).
    pub ys: Vec<usize>,
    /// Optional series split column index (for long multi-series data).
    pub split: Option<usize>,
    pub agg: Agg,
    pub grain: Option<Grain>,
    pub ed: Editor,
    pub focus: StudioFocus,
    pub ctrl_sel: usize,
    pub editing_text: bool,
    pub frame: Option<Arc<Frame>>,
    pub preview: Option<Sheet>,
    pub run_id: u64,
    pub running: bool,
    pub error: Option<String>,
    /// Dashboard date range & filters used when running a preview query.
    pub date_range: String,
    pub filters: Vec<DashFilter>,
}

impl WidgetStudio {
    pub fn rebuild_preview(&mut self) {
        let Some(f) = &self.frame else {
            self.preview = None;
            return;
        };
        if f.cols.is_empty() || f.len == 0 {
            self.preview = None;
            return;
        }
        self.x = self.x.min(f.cols.len() - 1);
        self.ys.retain(|&c| c < f.cols.len());
        if let Some(sp) = self.split
            && (sp >= f.cols.len() || sp == self.x || self.ys.contains(&sp))
        {
            self.split = None;
        }
        if self.kind == WidgetKind::Chart {
            let base = Sheet::new("preview", SheetKind::Data, f.clone());
            let sp = if self.ys.len() > 1 { None } else { self.split };
            self.preview = chart::build_multi(&base, self.x, &self.ys, sp, self.agg, self.grain, self.bars);
        } else {
            self.preview = None;
        }
    }

    pub fn auto_pick_axes(&mut self) {
        let Some(f) = &self.frame else { return };
        let base = Sheet::new("preview", SheetKind::Data, f.clone());
        if let Some(spec) = chart::suggest(&base) {
            self.x = spec.x;
            self.ys = spec.y.into_iter().collect();
            self.split = spec.split;
            self.agg = spec.agg;
            self.grain = spec.grain;
            self.bars = spec.bars;
        } else {
            self.x = 0;
            self.ys = (0..f.fields.len()).filter(|&i| f.fields[i].ty.numeric() && !f.fields[i].repeated).take(1).collect();
            self.split = None;
        }
        self.rebuild_preview();
    }

    pub fn to_widget_def(&self) -> WidgetDef {
        let col_name = |i: usize| self.frame.as_ref().and_then(|f| f.fields.get(i)).map(|c| c.name.clone()).unwrap_or_default();
        let chart = (self.kind == WidgetKind::Chart).then(|| ChartCfg {
            bars: self.bars,
            x: col_name(self.x),
            y: self.ys.iter().map(|&i| col_name(i)).filter(|s| !s.is_empty()).collect(),
            split: if self.ys.len() > 1 { None } else { self.split.map(col_name).filter(|s| !s.is_empty()) },
            agg: ChartCfg::agg_str(self.agg),
            grain: ChartCfg::grain_str(self.grain),
        });
        let title = self.title.text.trim();
        WidgetDef {
            id: self.id.clone(),
            title: if title.is_empty() { "Untitled widget".into() } else { title.into() },
            kind: self.kind,
            width: self.width,
            sql: self.ed.text().trim().to_string(),
            chart,
        }
    }

    pub fn control_rows(&self) -> Vec<&'static str> {
        let mut r = vec![];
        if self.edit_idx.is_none() {
            r.push("dashboard");
        }
        r.push("title");
        r.push("view");
        if self.kind != WidgetKind::Tile {
            r.push("width");
        }
        if self.kind == WidgetKind::Chart {
            r.extend(["x", "y", "split", "agg", "grain"]);
        }
        r
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    Date,
    Param(usize),
    AddNew,
}

/// Overlay for editing the built-in Date Range or any custom `@param` shared filter
/// (with static, auto-harvested, or `options_sql`-backed dropdown values).
pub struct DashFilterOverlay {
    pub mode: FilterMode,
    pub sel: usize,
    pub custom_input: Input,
    pub editing: bool,
    /// For `AddNew`: `(name, ty_idx, options_sql)` inputs.
    pub new_name: Input,
    pub new_ty: usize,
    pub new_sql: Input,
    pub new_field: usize,
    /// Combined dropdown values currently shown for `Param(i)`: `""` (All) first.
    pub choices: Vec<String>,
    pub loading_choices: bool,
    pub error: Option<String>,
}

const FILTER_TYPES: &[&str] = &["STRING", "INT64", "DATE", "BOOL"];

impl App {
    pub fn dashboards_dir(&self) -> PathBuf {
        util::expand_home(&self.cfg.dashboards_dir)
    }

    pub(super) fn dashboard_items(&mut self) -> Vec<PickItem> {
        self.dashboards = dashboard::list(&self.dashboards_dir());
        let mut items = vec![
            PickItem {
                also: "ai new create dashboard blueprint generate monitor claude codex ollama",
                label: "✦ New dashboard with AI…".into(),
                detail: format!("Describe your problem → Blueprint Preview ({})", self.ai.client.provider().badge()),
                right: "AI".into(),
                icon: "✦",
                id: usize::MAX - 1,
                kind: PickKind::Dashboards,
            },
            PickItem {
                also: "new create dashboard mini temp blank",
                label: "+ New blank mini-dashboard…".into(),
                detail: "Create an empty disposable monitoring dashboard".into(),
                right: String::new(),
                icon: "+",
                id: usize::MAX,
                kind: PickKind::Dashboards,
            },
        ];
        items.extend(self.dashboards.iter().enumerate().map(|(id, d)| PickItem {
            also: "dashboard board mini monitor",
            label: d.def.name.clone(),
            detail: format!("{} widgets · {}", d.def.widgets.len(), dashboard::date_range_label(&d.def.date_range)),
            right: util::ago(d.modified),
            icon: "◫",
            id,
            kind: PickKind::Dashboards,
        }));
        items
    }

    pub(super) fn open_dashboards_picker(&mut self) {
        let items = self.dashboard_items();
        self.pick(PickKind::Dashboards, items);
    }

    pub(super) fn create_dashboard(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let def = DashboardDef { name: name.into(), project: self.project.clone(), ..Default::default() };
        match dashboard::save_new(&self.dashboards_dir(), &def) {
            Ok(path) => {
                self.open_dashboard_path(path);
                self.toast(Tone::Good, format!("Created dashboard \"{name}\". Press + to add a widget"));
            }
            Err(e) => self.toast(Tone::Bad, format!("Could not create dashboard: {e}")),
        }
    }

    /// Opens a freshly generated AI dashboard with pre-populated dry-run estimates (un-run, $0 spent).
    pub fn open_dashboard_with_drys(&mut self, path: PathBuf, def: DashboardDef, drys: Vec<Option<DryRun>>) {
        let mut widgets = Vec::with_capacity(def.widgets.len());
        for (i, _) in def.widgets.iter().enumerate() {
            let mut run = WidgetRun { stale: true, ..Default::default() };
            if let Some(Some(d)) = drys.get(i) {
                run.dry = Dry::Ok(Arc::new(d.clone()));
            }
            widgets.push(run);
        }
        let title = def.name.clone();
        let d = DashboardTab { path, def, widgets, sel: 0, scroll: 0, zoomed: None, zoom_grid: None, content_h: 0, view_h: 20 };
        let id = self.id();
        self.tabs.push(Tab { id, title, kind: TabKind::Dashboard(Box::new(d)) });
        self.switch(self.tabs.len() - 1);
        self.focus = Focus::Results;
    }

    pub fn open_dashboard_path(&mut self, path: PathBuf) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Dashboard(d) if d.path == path)) {
            self.switch(i);
            self.focus = Focus::Results;
            return;
        }
        let def = match dashboard::load(&path) {
            Ok(d) => d,
            Err(e) => return self.toast(Tone::Bad, e.to_string()),
        };
        let slug = path.file_stem().map_or_else(|| "dash".into(), |s| s.to_string_lossy().into_owned());
        let mut widgets = Vec::with_capacity(def.widgets.len());
        for w in &def.widgets {
            let mut run = WidgetRun::default();
            if let Some(snap) = self.store.cache_get::<FrameSnap>(&format!("dash/{slug}/{}", w.id)) {
                let (f, at) = snap.into_frame();
                run.frame = Some(Arc::new(f));
                run.updated_at = at;
            }
            widgets.push(run);
        }
        let title = def.name.clone();
        let mut d = DashboardTab { path, def, widgets, sel: 0, scroll: 0, zoomed: None, zoom_grid: None, content_h: 0, view_h: 20 };
        for i in 0..d.widgets.len() {
            d.rebuild_widget(i);
        }
        let id = self.id();
        self.tabs.push(Tab { id, title, kind: TabKind::Dashboard(Box::new(d)) });
        self.switch(self.tabs.len() - 1);
        self.focus = Focus::Results;
        self.dash_dry_all(id);
    }

    pub(super) fn dash_by(&mut self, tab: u64) -> Option<&mut DashboardTab> {
        self.tabs.iter_mut().find(|t| t.id == tab).and_then(|t| match &mut t.kind {
            TabKind::Dashboard(d) => Some(&mut **d),
            _ => None,
        })
    }

    pub(super) fn active_dash(&mut self) -> Option<&mut DashboardTab> {
        match &mut self.tabs[self.active].kind {
            TabKind::Dashboard(d) => Some(d),
            _ => None,
        }
    }

    /// Persists the active dashboard TOML to disk.
    fn save_active_dash(&mut self) {
        let Some(d) = self.active_dash() else { return };
        if let Err(e) = dashboard::save_at(&d.path, &d.def) {
            self.toast(Tone::Bad, format!("Could not save dashboard: {e}"));
        }
    }

    /// Runs free parallel dry runs for every widget on dashboard `tab` so the
    /// header always displays the exact combined cost before Refresh.
    pub(super) fn dash_dry_all(&mut self, tab: u64) {
        let fallback_proj = self.project.clone();
        let Some(d) = self.dash_by(tab) else { return };
        let project = if d.def.project.is_empty() { fallback_proj } else { d.def.project.clone() };
        let range = d.def.date_range.clone();
        let filters = d.def.filters.clone();
        let sqls: Vec<String> = d.def.widgets.iter().map(|w| w.sql.clone()).collect();
        let today = chrono::Utc::now().date_naive();
        let mut jobs = vec![];
        for (idx, sql) in sqls.into_iter().enumerate() {
            if sql.trim().is_empty() {
                continue;
            }
            let key = self.id();
            if let Some(d) = self.dash_by(tab)
                && let Some(w) = d.widgets.get_mut(idx)
            {
                w.dry_key = key;
                w.dry = Dry::Pending;
            }
            let params = dashboard::bind_params(&sql, &range, &filters, today);
            jobs.push((idx, key, sql, self.opts(params)));
        }
        let bq = self.bq.clone();
        for (idx, key, sql, o) in jobs {
            let (bq, project) = (bq.clone(), project.clone());
            self.spawn(|tx| async move {
                let res = bq.dry_run(&project, &sql, &o).await;
                _ = tx.send(Msg::DashDry { tab, idx, key, res });
            });
        }
    }

    pub(super) fn got_dash_dry(&mut self, tab: u64, idx: usize, key: u64, res: anyhow::Result<DryRun>) {
        let Some(d) = self.dash_by(tab) else { return };
        let Some(w) = d.widgets.get_mut(idx).filter(|w| w.dry_key == key) else { return };
        w.dry = match res {
            Ok(dr) => Dry::Ok(Arc::new(dr)),
            Err(e) => Dry::Err(e.to_string(), None),
        };
    }

    /// Refreshes all widgets on the active dashboard (cost-guarded!).
    pub(super) fn dash_refresh_all(&mut self, forced: bool) {
        let tab = self.tab().id;
        let (usd_per_tib, limit) = (self.cfg.usd_per_tib, self.cfg.confirm_above_usd);
        let Some(d) = self.active_dash() else { return };
        if d.def.widgets.is_empty() {
            return self.toast(Tone::Info, "Press + to add a widget first");
        }
        let (bytes, unknown, _pending) = d.total_dry();
        let n = d.def.widgets.len();
        let cost = util::cost(bytes, usd_per_tib);
        if !forced && (unknown || cost > limit) {
            let mut body = vec![];
            if unknown {
                body.push("One or more widgets have unknown cost (scripts or dynamic SQL).".into());
            }
            body.push(format!(
                "Refreshing {n} widgets scans {} (~{}).",
                util::bytes(bytes),
                util::usd(cost)
            ));
            self.overlay = Some(Overlay::Confirm { title: "Refresh dashboard?".into(), body, yes: Action::ForceDashRefresh });
            return;
        }
        for i in 0..n {
            self.dash_refresh_one(tab, i);
        }
    }

    pub(super) fn dash_refresh_one(&mut self, tab: u64, idx: usize) {
        let fallback_proj = self.project.clone();
        let Some(d) = self.dash_by(tab) else { return };
        let Some(wdef) = d.def.widgets.get(idx).cloned() else { return };
        if wdef.sql.trim().is_empty() {
            return;
        }
        let project = if d.def.project.is_empty() { fallback_proj } else { d.def.project.clone() };
        let range = d.def.date_range.clone();
        let filters = d.def.filters.clone();
        let run_id = self.id();
        if let Some(d) = self.dash_by(tab)
            && let Some(w) = d.widgets.get_mut(idx)
        {
            w.run_id = run_id;
            w.running = true;
            w.error = None;
        }
        let today = chrono::Utc::now().date_naive();
        let params = dashboard::bind_params(&wdef.sql, &range, &filters, today);
        let o = self.opts(params);
        let bq = self.bq.clone();
        let started_at = std::time::Instant::now();
        self.spawn(|tx| async move {
            let res = async {
                let s = bq.start(&project, &wdef.sql, &o, 2000).await?;
                let first = match s.first {
                    Some(p) => p,
                    None => bq.wait(&s.job, 2000).await?,
                };
                anyhow::Ok((s.job, first))
            }
            .await;
            let took = started_at.elapsed().as_millis() as i64;
            _ = tx.send(Msg::DashResult { tab, idx, run_id, took, res });
        });
    }

    pub(super) fn got_dash_result(&mut self, tab: u64, idx: usize, run_id: u64, took: i64, res: anyhow::Result<(JobId, FirstPage)>) {
        let now = util::now_ms();
        let cache_key = self.dash_by(tab).and_then(|d| {
            let slug = d.path.file_stem()?.to_string_lossy().into_owned();
            Some(format!("dash/{slug}/{}", d.def.widgets.get(idx)?.id))
        });
        let Some(d) = self.dash_by(tab) else { return };
        let Some(w) = d.widgets.get_mut(idx).filter(|w| w.run_id == run_id) else { return };
        w.running = false;
        w.took = took;
        match res {
            Ok((job_id, first)) => {
                let frame = Arc::new(first.frame);
                w.job_id = Some(job_id);
                w.frame = Some(frame.clone());
                w.stale = false;
                w.error = None;
                w.updated_at = now;
                d.rebuild_widget(idx);
                if let Some(k) = cache_key {
                    self.store.cache_put(&k, &FrameSnap::from_frame(&frame, now));
                }
            }
            Err(e) => {
                w.error = Some(e.to_string());
            }
        }
    }

    // ---- Widget Studio (Preview Environment) ---------------------------

    /// Opens Widget Studio pre-loaded from the active QueryTab's SQL + result + chart.
    pub(super) fn pin_to_dashboard(&mut self) {
        let title = self.tabs[self.active].title.clone();
        let (sql, frame, chart_spec) = match &self.tabs[self.active].kind {
            TabKind::Query(q) => {
                let sql = if !q.sql.trim().is_empty() { q.sql.clone() } else { q.statement_text().to_string() };
                let (frame, spec) = match &q.grid {
                    Some(g) => {
                        let top = g.sheets.last();
                        let spec = top.and_then(|s| s.chart.as_ref().map(|c| c.spec.clone()));
                        let f = g.sheets.first().map(|s| s.frame.clone());
                        (f, spec)
                    }
                    None => (None, None),
                };
                (sql, frame, spec)
            }
            TabKind::File(g) => (String::new(), Some(g.sheets[0].frame.clone()), None),
            _ => return self.toast(Tone::Info, "Open a query tab to pin a widget to a dashboard"),
        };
        if sql.trim().is_empty() && frame.is_none() {
            return self.toast(Tone::Info, "Write or run a query first, then pin it to a dashboard");
        }
        let existing = dashboard::list(&self.dashboards_dir());
        let mut dash_choices: Vec<(Option<PathBuf>, String)> = existing.iter().map(|d| (Some(d.path.clone()), d.def.name.clone())).collect();
        dash_choices.push((None, "+ New dashboard".into()));
        let dash_path = dash_choices.first().and_then(|x| x.0.clone());
        let mut studio = WidgetStudio {
            dash_path,
            dash_choices,
            dash_sel: 0,
            new_dash_name: Input::new("Mini dashboard"),
            edit_idx: None,
            id: format!("w{}", util::now_ms() % 1_000_000),
            title: Input::new(title),
            kind: if chart_spec.is_some() {
                WidgetKind::Chart
            } else {
                frame.as_deref().map_or(WidgetKind::Chart, dashboard::infer_widget_kind)
            },
            bars: chart_spec.as_ref().is_some_and(|s| s.bars),
            width: CardWidth::Half,
            x: chart_spec.as_ref().map_or(0, |s| s.x),
            ys: chart_spec.as_ref().and_then(|s| s.y).into_iter().collect(),
            split: chart_spec.as_ref().and_then(|s| s.split),
            agg: chart_spec.as_ref().map_or(Agg::Sum, |s| s.agg),
            grain: chart_spec.as_ref().and_then(|s| s.grain),
            ed: Editor::new(&sql),
            focus: StudioFocus::Controls,
            ctrl_sel: 0,
            editing_text: false,
            frame,
            preview: None,
            run_id: 0,
            running: false,
            error: None,
            date_range: "14d".into(),
            filters: vec![],
        };
        if chart_spec.is_none() {
            studio.auto_pick_axes();
        } else {
            studio.rebuild_preview();
        }
        self.overlay = Some(Overlay::WidgetStudio(Box::new(studio)));
    }

    /// Opens Widget Studio from inside the active DashboardTab to add (`None`) or edit (`Some(i)`).
    pub(super) fn open_widget_studio(&mut self, edit_idx: Option<usize>) {
        let Some(d) = self.active_dash() else { return };
        let path = d.path.clone();
        let name = d.def.name.clone();
        let range = d.def.date_range.clone();
        let filters = d.def.filters.clone();
        let (def, frame) = match edit_idx {
            Some(i) => (
                d.def.widgets.get(i).cloned().unwrap_or_default(),
                d.widgets.get(i).and_then(|w| w.frame.clone()),
            ),
            None => (
                WidgetDef {
                    id: format!("w{}", util::now_ms() % 1_000_000),
                    title: format!("Widget {}", d.def.widgets.len() + 1),
                    kind: WidgetKind::Chart,
                    width: CardWidth::Half,
                    sql: String::new(),
                    chart: None,
                },
                None,
            ),
        };
        let mut studio = WidgetStudio {
            dash_path: Some(path.clone()),
            dash_choices: vec![(Some(path), name)],
            dash_sel: 0,
            new_dash_name: Input::default(),
            edit_idx,
            id: def.id,
            title: Input::new(def.title),
            kind: def.kind,
            bars: def.chart.as_ref().is_some_and(|c| c.bars),
            width: def.width,
            x: 0,
            ys: vec![],
            split: None,
            agg: def.chart.as_ref().map_or(Agg::Sum, ChartCfg::agg_enum),
            grain: def.chart.as_ref().and_then(ChartCfg::grain_enum),
            ed: Editor::new(&def.sql),
            focus: if def.sql.trim().is_empty() { StudioFocus::Sql } else { StudioFocus::Controls },
            ctrl_sel: 0,
            editing_text: false,
            frame: frame.clone(),
            preview: None,
            run_id: 0,
            running: false,
            error: None,
            date_range: range,
            filters,
        };
        if let (Some(f), Some(cfg)) = (&frame, &def.chart) {
            let idx = |n: &str| f.fields.iter().position(|c| c.name.eq_ignore_ascii_case(n));
            if let Some(xi) = idx(&cfg.x) {
                studio.x = xi;
            }
            studio.ys = cfg.y.iter().filter_map(|n| idx(n)).collect();
            studio.split = cfg.split.as_deref().and_then(idx);
            studio.rebuild_preview();
        } else {
            studio.auto_pick_axes();
        }
        self.overlay = Some(Overlay::WidgetStudio(Box::new(studio)));
    }

    fn studio_run_preview(&mut self) {
        let Some(Overlay::WidgetStudio(s)) = &mut self.overlay else { return };
        let sql = s.ed.text().trim().to_string();
        if sql.is_empty() {
            s.error = Some("Enter SQL first, then press F5 / Ctrl+Enter to preview".into());
            return;
        }
        let range = s.date_range.clone();
        let filters = s.filters.clone();
        let run_id = self.id();
        if let Some(Overlay::WidgetStudio(s)) = &mut self.overlay {
            s.run_id = run_id;
            s.running = true;
            s.error = None;
        }
        let project = self.project.clone();
        let today = chrono::Utc::now().date_naive();
        let params = dashboard::bind_params(&sql, &range, &filters, today);
        let o = self.opts(params);
        let max_usd = self.cfg.confirm_above_usd;
        let usd_per_tib = self.cfg.usd_per_tib;
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            let res = async {
                let dry = bq.dry_run(&project, &sql, &o).await?;
                let cost = util::cost(dry.bytes, usd_per_tib);
                if dry.unknown || cost > max_usd {
                    anyhow::bail!(
                        "Preview blocked by cost guard ({}, ~{}). Add a partition filter or raise confirm_above_usd",
                        util::bytes(dry.bytes),
                        util::usd(cost)
                    );
                }
                let st = bq.start(&project, &sql, &o, 2000).await?;
                let first = match st.first {
                    Some(p) => p,
                    None => bq.wait(&st.job, 2000).await?,
                };
                anyhow::Ok(first)
            }
            .await;
            _ = tx.send(Msg::StudioPreview { run_id, res });
        });
    }

    pub(super) fn got_studio_preview(&mut self, run_id: u64, res: anyhow::Result<FirstPage>) {
        let Some(Overlay::WidgetStudio(s)) = &mut self.overlay else { return };
        if s.run_id != run_id {
            return;
        }
        s.running = false;
        match res {
            Ok(p) => {
                let had_frame = s.frame.is_some();
                s.frame = Some(Arc::new(p.frame));
                s.error = None;
                if !had_frame {
                    s.kind = dashboard::infer_widget_kind(s.frame.as_ref().unwrap());
                    s.auto_pick_axes();
                } else {
                    s.rebuild_preview();
                }
                s.focus = StudioFocus::Controls;
            }
            Err(e) => s.error = Some(e.to_string()),
        }
    }

    fn studio_save(&mut self, s: WidgetStudio) {
        let wdef = s.to_widget_def();
        let frame = s.frame.clone();
        let now = util::now_ms();
        // Saving directly to an existing open DashboardTab if edit_idx is set.
        if let Some(idx) = s.edit_idx {
            let tab = self.tab().id;
            let mut cache_key = None;
            if let Some(d) = self.active_dash()
                && idx < d.def.widgets.len()
            {
                let slug = d.path.file_stem().map_or_else(|| "dash".into(), |x| x.to_string_lossy().into_owned());
                d.def.widgets[idx] = wdef.clone();
                if let Some(f) = &frame {
                    d.widgets[idx].frame = Some(f.clone());
                    d.widgets[idx].updated_at = now;
                    d.widgets[idx].stale = false;
                    cache_key = Some(format!("dash/{slug}/{}", wdef.id));
                }
                d.rebuild_widget(idx);
            }
            if let (Some(k), Some(f)) = (cache_key, &frame) {
                self.store.cache_put(&k, &FrameSnap::from_frame(f, now));
            }
            self.save_active_dash();
            self.dash_dry_all(tab);
            self.toast(Tone::Good, format!("Updated widget \"{}\"", wdef.title));
            return;
        }

        // Adding a new widget (either from Pin-to-Dashboard or `+` inside Dashboard).
        let target_path = match s.dash_choices.get(s.dash_sel).and_then(|c| c.0.clone()) {
            Some(p) => p,
            None => {
                let name = if s.new_dash_name.text.trim().is_empty() { "Mini dashboard" } else { s.new_dash_name.text.trim() };
                let def = DashboardDef { name: name.into(), project: self.project.clone(), ..Default::default() };
                match dashboard::save_new(&self.dashboards_dir(), &def) {
                    Ok(p) => p,
                    Err(e) => return self.toast(Tone::Bad, format!("Could not create dashboard: {e}")),
                }
            }
        };

        // Update disk TOML and any open DashboardTab for `target_path`.
        if let Ok(mut def) = dashboard::load(&target_path) {
            def.widgets.push(wdef.clone());
            if let Err(e) = dashboard::save_at(&target_path, &def) {
                return self.toast(Tone::Bad, format!("Could not save dashboard: {e}"));
            }
            if let Some(f) = &frame {
                let slug = target_path.file_stem().map_or_else(|| "dash".into(), |x| x.to_string_lossy().into_owned());
                self.store.cache_put(&format!("dash/{slug}/{}", wdef.id), &FrameSnap::from_frame(f, now));
            }
        }
        if let Some(i) = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Dashboard(d) if d.path == target_path)) {
            let tab_id = self.tabs[i].id;
            if let TabKind::Dashboard(d) = &mut self.tabs[i].kind {
                d.def.widgets.push(wdef.clone());
                let mut run = WidgetRun { frame: frame.clone(), updated_at: if frame.is_some() { now } else { 0 }, ..Default::default() };
                if frame.is_some() {
                    run.stale = false;
                }
                d.widgets.push(run);
                let last = d.widgets.len() - 1;
                d.rebuild_widget(last);
                d.sel = last;
            }
            self.switch(i);
            self.dash_dry_all(tab_id);
        } else {
            self.open_dashboard_path(target_path);
        }
        self.toast(Tone::Good, format!("Saved \"{}\" to dashboard", wdef.title));
    }

    pub(super) fn studio_key(&mut self, k: KeyEvent) {
        let Some(Overlay::WidgetStudio(mut s)) = self.overlay.take() else { return };
        let ctrl = k.modifiers.contains(M::CONTROL);
        let alt = k.modifiers.contains(M::ALT);
        let shift = k.modifiers.contains(M::SHIFT);
        // Global Studio shortcuts: Ctrl+S saves, F5/Ctrl+Enter runs preview!
        if (ctrl && k.code == K::Char('s')) || (ctrl && k.code == K::Char('w') && s.focus != StudioFocus::Sql) {
            return self.studio_save(*s);
        }
        if k.code == K::F(5) || (k.code == K::Enter && ctrl) || (k.code == K::Char('j') && ctrl) {
            self.overlay = Some(Overlay::WidgetStudio(s));
            return self.studio_run_preview();
        }
        if k.code == K::Tab && !s.editing_text {
            s.focus = if s.focus == StudioFocus::Controls { StudioFocus::Sql } else { StudioFocus::Controls };
            self.overlay = Some(Overlay::WidgetStudio(s));
            return;
        }
        if s.focus == StudioFocus::Sql {
            match k.code {
                K::Char('a') if ctrl => s.ed.select_all(),
                K::Char('z') if ctrl => s.ed.undo(),
                K::Char('y') if ctrl => s.ed.redo(),
                K::Char('u') if ctrl => s.ed.delete_to_start(),
                K::Char('w') if ctrl => s.ed.delete_word_back(),
                K::Enter => s.ed.newline(),
                K::Backspace if ctrl || alt => s.ed.delete_word_back(),
                K::Backspace => s.ed.backspace(),
                K::Delete => s.ed.delete(),
                K::Left if ctrl || alt => s.ed.go(s.ed.word_left(s.ed.cur), shift),
                K::Right if ctrl || alt => s.ed.go(s.ed.word_right(s.ed.cur), shift),
                K::Left => s.ed.left(shift),
                K::Right => s.ed.right(shift),
                K::Up => s.ed.vertical_row(-1, shift),
                K::Down => s.ed.vertical_row(1, shift),
                K::PageUp => s.ed.vertical(-8, shift),
                K::PageDown => s.ed.vertical(8, shift),
                K::Home if ctrl => s.ed.go(0, shift),
                K::End if ctrl => s.ed.go(usize::MAX, shift),
                K::Home => s.ed.home(shift),
                K::End => s.ed.end(shift),
                K::Char(c) if !ctrl && !alt => s.ed.type_char(c),
                K::Char(c) if alt && !c.is_ascii_alphanumeric() => s.ed.type_char(c),
                _ => {}
            }
            self.overlay = Some(Overlay::WidgetStudio(s));
            return;
        }

        // Controls focus
        let rows = s.control_rows();
        s.ctrl_sel = s.ctrl_sel.min(rows.len().saturating_sub(1));
        let row = rows[s.ctrl_sel];
        if s.editing_text {
            match k.code {
                K::Enter => s.editing_text = false,
                _ => match row {
                    "title" => _ = s.title.key(k),
                    "dashboard" => _ = s.new_dash_name.key(k),
                    _ => s.editing_text = false,
                },
            }
            self.overlay = Some(Overlay::WidgetStudio(s));
            return;
        }
        let step: isize = if matches!(k.code, K::Left | K::Char('h')) { -1 } else { 1 };
        match k.code {
            K::Down | K::Char('j') => s.ctrl_sel = (s.ctrl_sel + 1) % rows.len(),
            K::Up | K::Char('k') => s.ctrl_sel = (s.ctrl_sel + rows.len() - 1) % rows.len(),
            K::Char('e') => s.focus = StudioFocus::Sql,
            // Direct hotkeys for rapid preview tweaking
            K::Char('v') => {
                (s.kind, s.bars) = match (s.kind, s.bars) {
                    (WidgetKind::Tile, _) => (WidgetKind::Chart, false),
                    (WidgetKind::Chart, false) => (WidgetKind::Chart, true),
                    (WidgetKind::Chart, true) => (WidgetKind::Table, false),
                    (WidgetKind::Table, _) => (WidgetKind::Tile, false),
                };
                s.rebuild_preview();
            }
            K::Char('w') => s.width = s.width.toggle(),
            K::Enter | K::Char(' ' | 'h' | 'l') | K::Left | K::Right => match row {
                "dashboard" => {
                    if !s.dash_choices.is_empty() {
                        if k.code == K::Enter && s.dash_choices[s.dash_sel].0.is_none() {
                            s.editing_text = true;
                        } else {
                            let n = s.dash_choices.len() as isize;
                            s.dash_sel = (s.dash_sel as isize + step).rem_euclid(n) as usize;
                            s.dash_path = s.dash_choices[s.dash_sel].0.clone();
                        }
                    }
                }
                "title" => s.editing_text = true,
                "view" => {
                    let states = [(WidgetKind::Tile, false), (WidgetKind::Chart, false), (WidgetKind::Chart, true), (WidgetKind::Table, false)];
                    let cur = states.iter().position(|x| *x == (s.kind, s.bars)).unwrap_or(1) as isize;
                    let next = states[(cur + step).rem_euclid(states.len() as isize) as usize];
                    (s.kind, s.bars) = next;
                    s.rebuild_preview();
                }
                "width" => s.width = s.width.toggle(),
                "x" => {
                    if let Some(f) = &s.frame
                        && !f.cols.is_empty()
                    {
                        s.x = (s.x as isize + step).rem_euclid(f.cols.len() as isize) as usize;
                        s.rebuild_preview();
                    }
                }
                "y" => {
                    if let Some(f) = &s.frame {
                        let nums: Vec<usize> = (0..f.fields.len()).filter(|&i| f.fields[i].ty.numeric() && !f.fields[i].repeated && i != s.x).collect();
                        if !nums.is_empty() {
                            if k.code == K::Char(' ') {
                                // Space adds/cycles multi-series wide Y columns!
                                if let Some(&next) = nums.iter().find(|c| !s.ys.contains(c)) {
                                    s.ys.push(next);
                                    s.split = None;
                                } else if s.ys.len() > 1 {
                                    s.ys.truncate(1);
                                }
                            } else {
                                // Left/Right/Enter cycles single Y (or resets to next single Y)
                                let cur = s.ys.first().and_then(|y| nums.iter().position(|c| c == y)).unwrap_or(0) as isize;
                                let next = nums[(cur + step).rem_euclid(nums.len() as isize) as usize];
                                s.ys = vec![next];
                            }
                            s.rebuild_preview();
                        }
                    }
                }
                "split" => {
                    if let Some(f) = &s.frame {
                        let mut opts: Vec<Option<usize>> = vec![None];
                        opts.extend((0..f.fields.len()).filter(|&i| i != s.x && !s.ys.contains(&i) && !f.fields[i].repeated).map(Some));
                        let cur = opts.iter().position(|o| *o == s.split).unwrap_or(0) as isize;
                        s.split = opts[(cur + step).rem_euclid(opts.len() as isize) as usize];
                        if s.split.is_some() && s.ys.len() > 1 {
                            s.ys.truncate(1);
                        }
                        s.rebuild_preview();
                    }
                }
                "agg" => {
                    let aggs = [Agg::Sum, Agg::Avg, Agg::Min, Agg::Max, Agg::Count];
                    let cur = aggs.iter().position(|a| *a == s.agg).unwrap_or(0) as isize;
                    s.agg = aggs[(cur + step).rem_euclid(aggs.len() as isize) as usize];
                    s.rebuild_preview();
                }
                "grain" => {
                    let mut opts: Vec<Option<Grain>> = vec![None];
                    opts.extend(GRAINS.iter().copied().map(Some));
                    let cur = opts.iter().position(|g| *g == s.grain).unwrap_or(0) as isize;
                    s.grain = opts[(cur + step).rem_euclid(opts.len() as isize) as usize];
                    s.rebuild_preview();
                }
                _ => {}
            },
            // Number keys 1..6 toggle wide Y columns directly when on the Y row!
            K::Char(c @ '1'..='6') if row == "y" => {
                if let Some(f) = &s.frame {
                    let nums: Vec<usize> = (0..f.fields.len()).filter(|&i| f.fields[i].ty.numeric() && !f.fields[i].repeated && i != s.x).collect();
                    if let Some(&col) = nums.get((c as u8 - b'1') as usize) {
                        if let Some(pos) = s.ys.iter().position(|&y| y == col) {
                            if s.ys.len() > 1 {
                                s.ys.remove(pos);
                            }
                        } else {
                            s.ys.push(col);
                            s.split = None;
                        }
                        s.rebuild_preview();
                    }
                }
            }
            _ => {}
        }
        self.overlay = Some(Overlay::WidgetStudio(s));
    }

    // ---- Shared Filters Overlay ----------------------------------------

    pub(super) fn open_dash_filter(&mut self, mode: FilterMode) {
        let Some(d) = self.active_dash() else { return };
        let mut choices = vec![];
        let mut custom = String::new();
        let mut sel = 0;
        match mode {
            FilterMode::Date => {
                custom = d.def.date_range.clone();
                sel = DATE_PRESETS.iter().position(|(k, _)| *k == d.def.date_range).unwrap_or(DATE_PRESETS.len());
            }
            FilterMode::Param(i) => {
                if let Some(f) = d.def.filters.get(i) {
                    custom = f.value.clone();
                    choices.push(String::new()); // "" = All
                    for o in &f.options {
                        if !choices.contains(o) {
                            choices.push(o.clone());
                        }
                    }
                    for v in d.harvested_values(&f.name) {
                        if !choices.contains(&v) {
                            choices.push(v);
                        }
                    }
                    sel = choices.iter().position(|v| *v == f.value).unwrap_or(0);
                }
            }
            FilterMode::AddNew => {}
        }
        self.overlay = Some(Overlay::DashFilter(Box::new(DashFilterOverlay {
            mode,
            sel,
            custom_input: Input::new(custom),
            editing: false,
            new_name: Input::default(),
            new_ty: 0,
            new_sql: Input::default(),
            new_field: 0,
            choices,
            loading_choices: false,
            error: None,
        })));
    }

    pub(super) fn dash_filter_key(&mut self, k: KeyEvent) {
        let Some(Overlay::DashFilter(mut o)) = self.overlay.take() else { return };
        match o.mode {
            FilterMode::Date => {
                if o.editing {
                    match k.code {
                        K::Enter => {
                            let val = o.custom_input.text.trim().to_string();
                            if !val.is_empty() {
                                self.apply_dash_date(val);
                                return;
                            }
                            o.editing = false;
                        }
                        _ => _ = o.custom_input.key(k),
                    }
                    self.overlay = Some(Overlay::DashFilter(o));
                    return;
                }
                let n = DATE_PRESETS.len() + 1; // presets + Custom
                match k.code {
                    K::Down | K::Char('j') => o.sel = (o.sel + 1) % n,
                    K::Up | K::Char('k') => o.sel = (o.sel + n - 1) % n,
                    K::Tab => {
                        if self.active_dash().is_some_and(|d| !d.def.filters.is_empty()) {
                            return self.open_dash_filter(FilterMode::Param(0));
                        }
                        return self.open_dash_filter(FilterMode::AddNew);
                    }
                    K::Char('+') => return self.open_dash_filter(FilterMode::AddNew),
                    K::Enter => {
                        if o.sel < DATE_PRESETS.len() {
                            self.apply_dash_date(DATE_PRESETS[o.sel].0.into());
                            return;
                        }
                        o.editing = true;
                    }
                    _ => {}
                }
            }
            FilterMode::Param(idx) => {
                if o.editing {
                    match k.code {
                        K::Enter => {
                            let val = o.custom_input.text.trim().to_string();
                            self.apply_dash_param(idx, val);
                            return;
                        }
                        _ => _ = o.custom_input.key(k),
                    }
                    self.overlay = Some(Overlay::DashFilter(o));
                    return;
                }
                let n = o.choices.len().max(1);
                match k.code {
                    K::Down | K::Char('j') => o.sel = (o.sel + 1) % n,
                    K::Up | K::Char('k') => o.sel = (o.sel + n - 1) % n,
                    K::Char('e') => o.editing = true,
                    K::Char('+') => return self.open_dash_filter(FilterMode::AddNew),
                    K::Char('d') => {
                        let tab = self.tab().id;
                        if let Some(d) = self.active_dash()
                            && idx < d.def.filters.len()
                        {
                            d.def.filters.remove(idx);
                            self.save_active_dash();
                            self.mark_dash_stale(tab);
                            return;
                        }
                    }
                    K::Char('r') => {
                        // Backup: load dropdown choices via options_sql in BigQuery!
                        self.overlay = Some(Overlay::DashFilter(o));
                        return self.fetch_filter_options(idx);
                    }
                    K::Tab => {
                        let total = self.active_dash().map_or(0, |d| d.def.filters.len());
                        if idx + 1 < total {
                            return self.open_dash_filter(FilterMode::Param(idx + 1));
                        }
                        return self.open_dash_filter(FilterMode::Date);
                    }
                    K::Enter => {
                        if let Some(val) = o.choices.get(o.sel).cloned() {
                            self.apply_dash_param(idx, val);
                            return;
                        }
                    }
                    _ => {}
                }
            }
            FilterMode::AddNew => match k.code {
                K::Tab | K::Down => o.new_field = (o.new_field + 1) % 3,
                K::BackTab | K::Up => o.new_field = (o.new_field + 2) % 3,
                K::Left | K::Right if o.new_field == 1 => {
                    let step: isize = if k.code == K::Left { -1 } else { 1 };
                    o.new_ty = (o.new_ty as isize + step).rem_euclid(FILTER_TYPES.len() as isize) as usize;
                }
                K::Enter if o.new_field < 2 && o.new_name.text.trim().is_empty() => {
                    o.error = Some("Enter a parameter name (e.g. region)".into());
                }
                K::Enter => {
                    let name = o.new_name.text.trim().trim_start_matches('@').to_string();
                    if name.is_empty() {
                        o.error = Some("Enter a parameter name (e.g. region)".into());
                    } else {
                        let f = DashFilter {
                            name,
                            ty: FILTER_TYPES[o.new_ty].into(),
                            value: String::new(),
                            options: vec![],
                            options_sql: o.new_sql.text.trim().into(),
                        };
                        let tab = self.tab().id;
                        if let Some(d) = self.active_dash() {
                            d.def.filters.push(f);
                            self.save_active_dash();
                            self.mark_dash_stale(tab);
                        }
                        return;
                    }
                }
                _ => match o.new_field {
                    0 => _ = o.new_name.key(k),
                    2 => _ = o.new_sql.key(k),
                    _ => {}
                },
            },
        }
        self.overlay = Some(Overlay::DashFilter(o));
    }

    fn apply_dash_date(&mut self, range: String) {
        let tab = self.tab().id;
        if let Some(d) = self.active_dash() {
            d.def.date_range = range;
            self.save_active_dash();
        }
        self.mark_dash_stale(tab);
    }

    fn apply_dash_param(&mut self, idx: usize, val: String) {
        let tab = self.tab().id;
        if let Some(d) = self.active_dash()
            && let Some(f) = d.def.filters.get_mut(idx)
        {
            f.value = val;
            self.save_active_dash();
        }
        self.mark_dash_stale(tab);
    }

    /// Marks widgets stale after a filter change and re-runs free dry runs —
    /// waits for the user to click Refresh (`r`) before running queries!
    fn mark_dash_stale(&mut self, tab: u64) {
        if let Some(d) = self.dash_by(tab) {
            for w in &mut d.widgets {
                w.stale = true;
            }
        }
        self.dash_dry_all(tab);
        self.toast(Tone::Info, "Filters updated. Press r or click Refresh to re-run widgets");
    }

    fn fetch_filter_options(&mut self, idx: usize) {
        let tab = self.tab().id;
        let fallback_proj = self.project.clone();
        let Some((project, sql)) = self.active_dash().and_then(|d| {
            let f = d.def.filters.get(idx)?;
            let p = if d.def.project.is_empty() { fallback_proj } else { d.def.project.clone() };
            Some((p, f.options_sql.clone()))
        }) else { return };
        if sql.trim().is_empty() {
            if let Some(Overlay::DashFilter(o)) = &mut self.overlay {
                o.error = Some("No options_sql set on this filter. Type a value with e, or edit the dashboard TOML".into());
            }
            return;
        }
        if let Some(Overlay::DashFilter(o)) = &mut self.overlay {
            o.loading_choices = true;
            o.error = None;
        }
        let (bq, o_opts) = (self.bq.clone(), self.opts(vec![]));
        let (max_usd, usd_per_tib) = (self.cfg.confirm_above_usd, self.cfg.usd_per_tib);
        self.spawn(|tx| async move {
            let res = async {
                let d = bq.dry_run(&project, &sql, &o_opts).await?;
                let cost = util::cost(d.bytes, usd_per_tib);
                if d.unknown || cost > max_usd {
                    anyhow::bail!("Filter query costs ~{}, above limit", util::usd(cost));
                }
                let s = bq.start(&project, &sql, &o_opts, 100).await?;
                let f = match s.first {
                    Some(p) => p.frame,
                    None => bq.wait(&s.job, 100).await?.frame,
                };
                let mut vals = vec![];
                if !f.cols.is_empty() {
                    for r in 0..f.len {
                        if !f.cols[0].is_null(r) {
                            let v = f.text(0, r);
                            if !v.is_empty() && !vals.contains(&v) {
                                vals.push(v);
                            }
                        }
                    }
                }
                anyhow::Ok(vals)
            }
            .await;
            _ = tx.send(Msg::DashFilterOptions { tab, idx, res });
        });
    }

    pub(super) fn got_dash_filter_options(&mut self, tab: u64, idx: usize, res: anyhow::Result<Vec<String>>) {
        match res {
            Ok(vals) => {
                if let Some(d) = self.dash_by(tab)
                    && let Some(f) = d.def.filters.get_mut(idx)
                {
                    f.options = vals.clone();
                    _ = dashboard::save_at(&d.path, &d.def);
                }
                if let Some(Overlay::DashFilter(o)) = &mut self.overlay {
                    o.loading_choices = false;
                    o.choices = std::iter::once(String::new()).chain(vals).collect();
                    o.sel = 0;
                }
            }
            Err(e) => {
                if let Some(Overlay::DashFilter(o)) = &mut self.overlay {
                    o.loading_choices = false;
                    o.error = Some(e.to_string());
                }
            }
        }
    }

    // ---- Dashboard Keyboard Navigation ---------------------------------

    pub(super) fn dashboard_key(&mut self, k: KeyEvent) {
        // When zoomed into a widget's full interactive Grid/Chart, route to grid_key (q/Esc unzooms).
        let is_zoomed = matches!(&self.tabs[self.active].kind, TabKind::Dashboard(d) if d.zoomed.is_some());
        if is_zoomed {
            let unzoom = matches!(k.code, K::Char('q') | K::Esc)
                && self.active_dash().and_then(|d| d.zoom_grid.as_ref()).is_some_and(|g| g.sheets.len() <= 1);
            if unzoom {
                if let Some(d) = self.active_dash() {
                    d.zoomed = None;
                    d.zoom_grid = None;
                }
                return;
            }
            return self.grid_key(k);
        }

        let tab = self.tab().id;
        let Some(d) = self.active_dash() else { return };
        let n = d.def.widgets.len();
        match k.code {
            K::Right | K::Char('l') | K::Tab if n > 0 => d.sel = (d.sel + 1) % n,
            K::Left | K::Char('h') | K::BackTab if n > 0 => d.sel = (d.sel + n - 1) % n,
            K::Down | K::Char('j') => {
                if n > 0 && d.sel + 1 < n {
                    d.sel += 1;
                } else {
                    d.scroll = (d.scroll + 3).min(d.content_h.saturating_sub(d.view_h));
                }
            }
            K::Up | K::Char('k') => {
                if d.sel > 0 {
                    d.sel -= 1;
                } else {
                    d.scroll = d.scroll.saturating_sub(3);
                }
            }
            K::PageDown => d.scroll = (d.scroll + d.view_h.max(6)).min(d.content_h.saturating_sub(d.view_h)),
            K::PageUp => d.scroll = d.scroll.saturating_sub(d.view_h.max(6)),
            K::Char('r') => self.dash_refresh_all(false),
            K::Char('R') if n > 0 => {
                let i = d.sel;
                self.dash_refresh_one(tab, i);
            }
            K::Char('+') => self.open_widget_studio(None),
            K::Char('a') => self.open_ai_dashboard(true),
            K::Char('e') if n > 0 => {
                let i = d.sel;
                self.open_widget_studio(Some(i));
            }
            K::Char('f') => self.open_dash_filter(FilterMode::Date),
            K::Char('w') if n > 0 => {
                let i = d.sel;
                d.def.widgets[i].width = d.def.widgets[i].width.toggle();
                self.save_active_dash();
            }
            K::Char('v') if n > 0 => {
                let i = d.sel;
                let w = &mut d.def.widgets[i];
                w.kind = match w.kind {
                    WidgetKind::Tile => WidgetKind::Chart,
                    WidgetKind::Chart => WidgetKind::Table,
                    WidgetKind::Table => WidgetKind::Tile,
                };
                d.rebuild_widget(i);
                self.save_active_dash();
            }
            K::Char('{' | 'H') if n > 1 && d.sel > 0 => {
                let i = d.sel;
                self.dash_move_widget(i, -1);
            }
            K::Char('}' | 'L') if n > 1 && d.sel + 1 < n => {
                let i = d.sel;
                self.dash_move_widget(i, 1);
            }
            K::Char('M') => self.dash_copy_markdown(),
            K::Char('d') if n > 0 => {
                let i = d.sel;
                let title = d.def.widgets.remove(i).title;
                d.widgets.remove(i);
                d.sel = d.sel.min(d.def.widgets.len().saturating_sub(1));
                self.save_active_dash();
                self.toast(Tone::Info, format!("Removed widget \"{title}\""));
            }
            K::Enter if n > 0 => {
                let i = d.sel;
                self.dash_zoom(i);
            }
            K::Char('q') => self.close_tab(),
            _ => {}
        }
    }

    /// Moves widget `idx` left (`-1`) or right (`+1`) in the active dashboard and saves TOML.
    pub(super) fn dash_move_widget(&mut self, idx: usize, dir: isize) {
        let Some(d) = self.active_dash() else { return };
        let n = d.def.widgets.len();
        let next = idx as isize + dir;
        if next < 0 || next as usize >= n {
            return;
        }
        let next = next as usize;
        d.def.widgets.swap(idx, next);
        d.widgets.swap(idx, next);
        d.sel = next;
        self.save_active_dash();
    }

    /// Copies a GitHub-Flavored Markdown snapshot of the active dashboard to the clipboard.
    pub(super) fn dash_copy_markdown(&mut self) {
        let Some(d) = self.active_dash() else {
            return self.toast(Tone::Info, "Open a dashboard tab first to copy a Markdown snapshot");
        };
        let frames: Vec<Option<&Frame>> = d.widgets.iter().map(|w| w.frame.as_deref()).collect();
        let md = dashboard::snapshot_markdown(&d.def, &frames);
        let name = d.def.name.clone();
        util::copy(&md);
        self.toast(Tone::Good, format!("Copied Markdown snapshot for \"{name}\""));
    }

    pub(super) fn dash_zoom(&mut self, idx: usize) {
        let gen_id = self.id();
        let Some(d) = self.active_dash() else { return };
        let Some(w) = d.widgets.get(idx) else { return };
        let Some(frame) = w.frame.clone() else {
            self.toast(Tone::Info, "Refresh this widget first (R) to inspect its rows");
            return;
        };
        let title = d.def.widgets[idx].title.clone();
        let src = w.job_id.clone().map(Source::Job);
        let sheet = if d.def.widgets[idx].kind == WidgetKind::Chart
            && let Some(cs) = w.chart_sheet.clone()
        {
            cs
        } else {
            Sheet::new(title, SheetKind::Data, frame.clone())
        };
        let total = frame.len as u64;
        d.zoomed = Some(idx);
        d.zoom_grid = Some(Grid::new(sheet, src, total, gen_id));
    }
}
