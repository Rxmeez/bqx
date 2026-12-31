//! Runtime state, Widget Studio live preview, shared filter dropdowns, and
//! cost-safe parallel refresh for disposable mini-dashboards.
mod filters;
mod studio;
pub use filters::*;
pub use studio::*;

use super::action::Action;
use super::overlay::{Overlay, PickItem, PickKind};
use super::state::*;
use super::{App, Msg, Tone};
use crate::bq::client::{FirstPage, Source};
use crate::bq::types::*;
use crate::dashboard::{self, DashboardDef, FrameSnap, WidgetKind};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind as SheetKind, Sheet};
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};
use std::path::PathBuf;
use std::sync::Arc;


/// Live runtime state of one widget on a `DashboardTab`.
#[derive(Default)]
pub struct WidgetRun {
    pub frame: Option<Arc<Frame>>,
    /// Rows of the whole answer, of which `frame` has the first ones.
    pub total: u64,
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
    /// Ids of the widgets to refresh as soon as all of them have a price.
    waiting: Vec<String>,
    /// Ids of the widgets that the open confirmation is about.
    confirming: Vec<String>,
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

/// Stable filter- and path-aware SQLite cache key for a dashboard widget snapshot.
pub(super) fn dash_cache_key(path: &std::path::Path, def: &DashboardDef, widget_id: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = crate::grid::FxHasher::default();
    path.to_string_lossy().hash(&mut h);
    def.date_range.hash(&mut h);
    for f in &def.filters {
        f.name.hash(&mut h);
        f.value.hash(&mut h);
    }
    format!("dash/{:016x}/{widget_id}", h.finish())
}

impl App {
    pub fn dashboards_dir(&self) -> PathBuf {
        util::expand_home(&self.cfg.dashboards_dir)
    }

    pub(crate) fn dashboard_items(&mut self) -> Vec<PickItem> {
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

    pub(crate) fn open_dashboards_picker(&mut self) {
        let items = self.dashboard_items();
        self.pick(PickKind::Dashboards, items);
    }

    pub(crate) fn create_dashboard(&mut self, name: &str) {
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
        let d = DashboardTab { path, def, widgets, sel: 0, scroll: 0, zoomed: None, zoom_grid: None, content_h: 0, view_h: 20, waiting: vec![], confirming: vec![] };
        let id = self.id();
        self.tabs.push(Tab { id, title, kind: TabKind::Dashboard(Box::new(d)) });
        self.switch(self.tabs.len() - 1);
        self.focus = Focus::Results;
        self.dash_dry(id, |w| matches!(w.dry, Dry::Idle));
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
        let mut widgets = Vec::with_capacity(def.widgets.len());
        for w in &def.widgets {
            let mut run = WidgetRun::default();
            let k = dash_cache_key(&path, &def, &w.id);
            if let Some((f, total, at)) = self.store.cache_get::<FrameSnap>(&k).and_then(FrameSnap::into_frame) {
                run.frame = Some(Arc::new(f));
                (run.total, run.updated_at) = (total, at);
            }
            widgets.push(run);
        }
        let title = def.name.clone();
        let mut d = DashboardTab { path, def, widgets, sel: 0, scroll: 0, zoomed: None, zoom_grid: None, content_h: 0, view_h: 20, waiting: vec![], confirming: vec![] };
        for i in 0..d.widgets.len() {
            d.rebuild_widget(i);
        }
        let id = self.id();
        self.tabs.push(Tab { id, title, kind: TabKind::Dashboard(Box::new(d)) });
        self.switch(self.tabs.len() - 1);
        self.focus = Focus::Results;
        self.dash_dry_all(id);
    }

    pub(crate) fn dash_by(&mut self, tab: u64) -> Option<&mut DashboardTab> {
        self.tabs.iter_mut().find(|t| t.id == tab).and_then(|t| match &mut t.kind {
            TabKind::Dashboard(d) => Some(&mut **d),
            _ => None,
        })
    }

    pub(crate) fn active_dash(&mut self) -> Option<&mut DashboardTab> {
        match &mut self.tabs[self.active].kind {
            TabKind::Dashboard(d) => Some(d),
            _ => None,
        }
    }

    /// Persists the active dashboard TOML to disk.
    pub(crate) fn save_active_dash(&mut self) {
        let Some(d) = self.active_dash() else { return };
        if let Err(e) = dashboard::save_at(&d.path, &d.def) {
            self.toast(Tone::Bad, format!("Could not save dashboard: {e}"));
        }
    }

    /// 1-click cross-filtering: sets or toggles a shared `@filter` when clicking a
    /// matching category bar or table cell inside a dashboard widget.
    pub(crate) fn dash_cross_filter(&mut self, wi: usize, filter_name: &str, value: &str) {
        let tab = self.tab().id;
        let cleared;
        let fname;
        {
            let Some(d) = self.active_dash() else { return };
            d.sel = wi.min(d.def.widgets.len().saturating_sub(1));
            let Some(f) = d.def.filters.iter_mut().find(|f| f.name.eq_ignore_ascii_case(filter_name)) else {
                return;
            };
            fname = f.name.clone();
            if f.value == value {
                f.value.clear();
                cleared = true;
            } else {
                f.value = value.to_string();
                cleared = false;
            }
            for w in &mut d.widgets {
                w.stale = true;
            }
        }
        self.save_active_dash();
        self.dash_dry_all(tab);
        if cleared {
            self.toast(Tone::Info, format!("Cleared @{fname} filter · press r or click Refresh"));
        } else {
            self.toast(Tone::Good, format!("Cross-filtered @{fname} = {value} · press r or click Refresh"));
        }
    }

    /// Runs free parallel dry runs for every widget on dashboard `tab` so the
    /// header always displays the exact combined cost before Refresh.
    pub(crate) fn dash_dry_all(&mut self, tab: u64) {
        // A refresh that still waits was meant for what the dashboard was before.
        if let Some(d) = self.dash_by(tab) {
            d.waiting.clear();
        }
        self.dash_dry(tab, |_| true);
    }

    /// Runs a free dry run for a single widget index on dashboard `tab`.
    pub(crate) fn dash_dry_one(&mut self, tab: u64, idx: usize) {
        let key_match = self.dash_by(tab).and_then(|d| d.widgets.get(idx).map(|w| w.dry_key));
        let Some(old_key) = key_match else { return };
        self.dash_dry(tab, |w| w.dry_key == old_key);
    }

    fn dash_dry(&mut self, tab: u64, which: impl Fn(&WidgetRun) -> bool) {
        let fallback_proj = self.project.clone();
        let Some(d) = self.dash_by(tab) else { return };
        let project = if d.def.project.is_empty() { fallback_proj } else { d.def.project.clone() };
        let range = d.def.date_range.clone();
        let filters = d.def.filters.clone();
        let priced = d.def.widgets.iter().zip(&d.widgets).enumerate();
        let sqls: Vec<(usize, String)> = priced.filter(|(_, (def, w))| !def.sql.trim().is_empty() && which(w)).map(|(i, (def, _))| (i, def.sql.clone())).collect();
        let today = chrono::Utc::now().date_naive();
        let mut jobs = vec![];
        for (idx, sql) in sqls {
            let key = self.id();
            if let Some(d) = self.dash_by(tab)
                && let Some(w) = d.widgets.get_mut(idx)
            {
                w.dry_key = key;
                w.dry = Dry::Pending;
            }
            let params = dashboard::bind_params(&sql, &range, &filters, today);
            jobs.push((key, sql, self.opts(params)));
        }
        let bq = self.bq.clone();
        for (key, sql, o) in jobs {
            let (bq, project) = (bq.clone(), project.clone());
            self.spawn(|tx| async move {
                let res = bq.dry_run(&project, &sql, &o).await;
                _ = tx.send(Msg::DashDry { tab, key, res });
            });
        }
    }

    pub(crate) fn got_dash_dry(&mut self, tab: u64, key: u64, res: anyhow::Result<DryRun>) {
        let Some(d) = self.dash_by(tab) else { return };
        // By key, because the widget may have moved meanwhile.
        let Some(w) = d.widgets.iter_mut().find(|w| w.dry_key == key) else { return };
        w.dry = match res {
            Ok(dr) => Dry::Ok(Arc::new(dr)),
            Err(e) => Dry::Err(e.to_string(), None),
        };
        self.dash_run_priced(tab);
    }

    /// Refreshes all widgets of the active dashboard, or one. Nothing runs
    /// before its price is known: `got_dash_dry` goes on when the last one is.
    pub(crate) fn dash_refresh(&mut self, only: Option<usize>) {
        let tab = self.tab().id;
        let Some(d) = self.active_dash() else { return };
        if d.def.widgets.is_empty() {
            return self.toast(Tone::Info, "Press + to add a widget first");
        }
        let asked: Vec<String> = d.def.widgets.iter().enumerate().filter(|(i, w)| only.is_none_or(|o| o == *i) && !w.sql.trim().is_empty()).map(|(_, w)| w.id.clone()).collect();
        let keys: Vec<u64> = d.widgets.iter().zip(&d.def.widgets).filter(|(_, def)| asked.contains(&def.id)).map(|(w, _)| w.dry_key).collect();
        // What could not be priced may only have been offline.
        self.dash_dry(tab, |w| matches!(w.dry, Dry::Idle | Dry::Err(..)) && keys.contains(&w.dry_key));
        if let Some(d) = self.dash_by(tab) {
            d.waiting = asked;
        }
        self.dash_run_priced(tab);
    }

    /// Runs the widgets that wait for a refresh, once all of them have a price
    /// and it is below the limit.
    fn dash_run_priced(&mut self, tab: u64) {
        let (usd_per_tib, limit) = (self.cfg.usd_per_tib, self.cfg.confirm_above_usd);
        let active = self.tab().id == tab;
        let Some(d) = self.dash_by(tab) else { return };
        let mine: Vec<usize> = (0..d.widgets.len()).filter(|&i| d.waiting.contains(&d.def.widgets[i].id)).collect();
        if mine.is_empty() || mine.iter().any(|&i| matches!(d.widgets[i].dry, Dry::Pending)) {
            return;
        }
        let asked = std::mem::take(&mut d.waiting);
        if !active {
            return;
        }
        let (mut run, mut bytes, mut unknown) = (vec![], 0u64, false);
        for i in mine {
            let w = &mut d.widgets[i];
            match &w.dry {
                Dry::Ok(dry) => {
                    bytes = bytes.saturating_add(dry.bytes);
                    unknown |= dry.unknown;
                    run.push(i);
                }
                Dry::Err(m, _) => w.error = Some(m.clone()),
                Dry::Idle | Dry::Pending => {}
            }
        }
        let cost = util::cost(bytes, usd_per_tib);
        if !run.is_empty() && (unknown || cost > limit) {
            d.confirming = asked;
            let mut body = vec![];
            if unknown {
                body.push("One or more widgets have unknown cost (scripts or dynamic SQL).".into());
            }
            let what = if run.len() == 1 { "this widget".into() } else { format!("{} widgets", run.len()) };
            body.push(format!("Refreshing {what} scans {} (~{}).", util::bytes(bytes), util::usd(cost)));
            let title = if d.def.widgets.len() > 1 && run.len() == 1 { "Refresh widget?" } else { "Refresh dashboard?" };
            self.overlay = Some(Overlay::Confirm { title: title.into(), body, yes: Action::ForceDashRefresh });
            return;
        }
        for i in run {
            self.dash_run(tab, i);
        }
    }

    /// The user agreed to the price in the confirmation.
    pub(crate) fn dash_run_confirmed(&mut self) {
        let tab = self.tab().id;
        let Some(d) = self.active_dash() else { return };
        let ids = std::mem::take(&mut d.confirming);
        let run: Vec<usize> = (0..d.widgets.len()).filter(|&i| ids.contains(&d.def.widgets[i].id) && matches!(d.widgets[i].dry, Dry::Ok(_))).collect();
        for i in run {
            self.dash_run(tab, i);
        }
    }

    fn dash_run(&mut self, tab: u64, idx: usize) {
        let fallback_proj = self.project.clone();
        let read_only = self.cfg.read_only_guard;
        let Some(d) = self.dash_by(tab) else { return };
        let Some(wdef) = d.def.widgets.get(idx).cloned() else { return };
        let Dry::Ok(dry) = &d.widgets[idx].dry else { return };
        if read_only
            && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&wdef.sql, &dry.statement)
        {
            if let Some(d) = self.dash_by(tab)
                && let Some(w) = d.widgets.get_mut(idx)
            {
                w.running = false;
                w.error = Some(format!(
                    "Blocked by read_only_guard ({}). Dashboards only execute read-only SELECT queries.",
                    ops.join(", ")
                ));
            }
            self.toast(
                Tone::Warn,
                format!("Widget '{}' blocked by read_only_guard ({})", wdef.title, ops.join(", ")),
            );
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
            let res = bq.start_rows(&project, &wdef.sql, &o, dashboard::rows_for(wdef.kind)).await;
            let took = started_at.elapsed().as_millis() as i64;
            _ = tx.send(Msg::DashResult { tab, run_id, took, res });
        });
    }

    pub(crate) fn got_dash_result(&mut self, tab: u64, run_id: u64, took: i64, res: anyhow::Result<(JobId, FirstPage)>) {
        let now = util::now_ms();
        // By run, because the widget may have moved meanwhile.
        let Some(idx) = self.dash_by(tab).and_then(|d| d.widgets.iter().position(|w| w.run_id == run_id)) else { return };
        let cache_key = self.dash_by(tab).and_then(|d| {
            let wid = &d.def.widgets.get(idx)?.id;
            Some(dash_cache_key(&d.path, &d.def, wid))
        });
        let Some(d) = self.dash_by(tab) else { return };
        let Some(w) = d.widgets.get_mut(idx) else { return };
        w.running = false;
        w.took = took;
        match res {
            Ok((job_id, first)) => {
                let frame = Arc::new(first.frame);
                w.job_id = Some(job_id);
                w.total = first.total;
                w.frame = Some(frame.clone());
                w.stale = false;
                w.error = None;
                w.updated_at = now;
                d.rebuild_widget(idx);
                if let Some(k) = cache_key {
                    self.store.cache_put(&k, &FrameSnap::from_frame(&frame, first.total, now));
                }
            }
            Err(e) => {
                w.error = Some(e.to_string());
            }
        }
    }

    // ---- Dashboard Keyboard Navigation ---------------------------------

    pub(crate) fn dashboard_key(&mut self, k: KeyEvent) {
        // When zoomed into a widget's full interactive Grid/Chart, route to grid_key (q/Esc unzooms).
        let is_zoomed = matches!(&self.tabs[self.active].kind, TabKind::Dashboard(d) if d.zoomed.is_some());
        if is_zoomed {
            let unzoom = matches!(k.code, K::Char('q') | K::Esc)
                && self.active_dash().is_some_and(|d| {
                    // The chart of a chart widget is where the zoom began.
                    let own = d.zoomed.and_then(|i| d.def.widgets.get(i)).is_some_and(|w| w.kind == WidgetKind::Chart);
                    d.zoom_grid.as_ref().is_some_and(|g| !g.inside() || own && g.sheets.len() == 2 && g.parent.is_none() && g.sheets[1].chart.is_some())
                });
            if unzoom {
                if let Some(d) = self.active_dash() {
                    d.zoomed = None;
                    d.zoom_grid = None;
                }
                return;
            }
            return self.grid_key(k);
        }

        let Some(d) = self.active_dash() else { return };
        let n = d.def.widgets.len();
        let ensure_visible = |d: &mut DashboardTab| {
            // Keep selected widget within the visible scroll window (approximate row band).
            let approx_row = d.sel * 8;
            let max_s = d.content_h.saturating_sub(d.view_h);
            if approx_row < d.scroll {
                d.scroll = approx_row;
            } else if d.view_h > 0 && approx_row + 8 > d.scroll + d.view_h {
                d.scroll = (approx_row + 8).saturating_sub(d.view_h).min(max_s);
            }
        };
        match k.code {
            K::Right | K::Char('l') | K::Tab if n > 0 => {
                d.sel = (d.sel + 1) % n;
                ensure_visible(d);
            }
            K::Left | K::Char('h') | K::BackTab if n > 0 => {
                d.sel = (d.sel + n - 1) % n;
                ensure_visible(d);
            }
            K::Down | K::Char('j') => {
                if n > 0 && d.sel + 1 < n {
                    d.sel += 1;
                    ensure_visible(d);
                } else {
                    d.scroll = (d.scroll + 3).min(d.content_h.saturating_sub(d.view_h));
                }
            }
            K::Up | K::Char('k') => {
                if d.sel > 0 {
                    d.sel -= 1;
                    ensure_visible(d);
                } else {
                    d.scroll = d.scroll.saturating_sub(3);
                }
            }
            K::PageDown => d.scroll = (d.scroll + d.view_h.max(6)).min(d.content_h.saturating_sub(d.view_h)),
            K::PageUp => d.scroll = d.scroll.saturating_sub(d.view_h.max(6)),
            K::Char('r') => self.dash_refresh(None),
            K::Char('R') if n > 0 => {
                let i = d.sel;
                self.dash_refresh(Some(i));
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
                let title = d.def.widgets[i].title.clone();
                self.overlay = Some(Overlay::Confirm {
                    title: format!("Remove widget \"{title}\"?"),
                    body: vec!["This removes the widget from the dashboard TOML file.".into()],
                    yes: crate::app::Action::ConfirmDeleteWidget,
                });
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
    pub(crate) fn dash_move_widget(&mut self, idx: usize, dir: isize) {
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
    pub(crate) fn dash_copy_markdown(&mut self) {
        let Some(d) = self.active_dash() else {
            return self.toast(Tone::Info, "Open a dashboard tab first to copy a Markdown snapshot");
        };
        let frames: Vec<Option<(&Frame, u64)>> = d.widgets.iter().map(|w| Some((w.frame.as_deref()?, w.total))).collect();
        let md = dashboard::snapshot_markdown(&d.def, &frames);
        let name = d.def.name.clone();
        util::copy(&md);
        self.toast(Tone::Good, format!("Copied Markdown snapshot for \"{name}\""));
    }

    pub(crate) fn dash_zoom(&mut self, idx: usize) {
        let gen_id = self.id();
        let Some(d) = self.active_dash() else { return };
        let Some(w) = d.widgets.get(idx) else { return };
        let Some(frame) = w.frame.clone() else {
            self.toast(Tone::Info, "Refresh this widget first (R) to inspect its rows");
            return;
        };
        let title = d.def.widgets[idx].title.clone();
        let src = w.job_id.clone().map(Source::Job);
        let mut g = Grid::new(Sheet::new(title, SheetKind::Data, frame), src, w.total, gen_id);
        // A chart lies on its rows, as everywhere: its keys and Enter need them.
        if d.def.widgets[idx].kind == WidgetKind::Chart {
            g.sheets.extend(w.chart_sheet.clone());
        }
        d.zoomed = Some(idx);
        d.zoom_grid = Some(g);
    }
}
