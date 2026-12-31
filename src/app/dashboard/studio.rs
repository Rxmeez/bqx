//! Widget Studio live preview workbench (Tile / Line / Bar / Table).
use super::super::overlay::{Input, Overlay};
use super::super::state::*;
use super::super::{App, Msg, Tone};
use super::WidgetRun;
use crate::bq::client::FirstPage;
use crate::dashboard::{self, CardWidth, ChartCfg, DashFilter, DashboardDef, FrameSnap, WidgetDef, WidgetKind};
use crate::editor::Editor;
use crate::grid::chart::{self, Agg, GRAINS, Grain};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind as SheetKind, Sheet};
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::path::PathBuf;
use std::sync::Arc;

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
    /// Rows of the whole answer, of which `frame` has the first ones.
    pub total: u64,
    pub preview: Option<Sheet>,
    pub run_id: u64,
    pub running: bool,
    pub error: Option<String>,
    /// Dashboard date range & filters used when running a preview query.
    pub date_range: String,
    pub filters: Vec<DashFilter>,
    /// Preserved KPI alert thresholds so editing a widget never wipes them.
    pub warn_below: Option<f64>,
    pub warn_above: Option<f64>,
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
            warn_below: self.warn_below,
            warn_above: self.warn_above,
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

impl App {
    // ---- Widget Studio (Preview Environment) ---------------------------

    /// Opens Widget Studio pre-loaded from the active QueryTab's SQL + result + chart.
    pub(crate) fn pin_to_dashboard(&mut self) {
        let title = self.tabs[self.active].title.clone();
        let total = self.grid().map_or(0, |g| g.sheets[0].frame.len.max(g.total as usize) as u64);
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
            total,
            preview: None,
            run_id: 0,
            running: false,
            error: None,
            date_range: "14d".into(),
            filters: vec![],
            warn_below: None,
            warn_above: None,
        };
        studio.ed.vim.on = self.cfg.vim;
        if chart_spec.is_none() {
            studio.auto_pick_axes();
        } else {
            studio.rebuild_preview();
        }
        self.overlay = Some(Overlay::WidgetStudio(Box::new(studio)));
    }

    /// Opens Widget Studio from inside the active DashboardTab to add (`None`) or edit (`Some(i)`).
    pub(crate) fn open_widget_studio(&mut self, edit_idx: Option<usize>) {
        let Some(d) = self.active_dash() else { return };
        let path = d.path.clone();
        let name = d.def.name.clone();
        let range = d.def.date_range.clone();
        let filters = d.def.filters.clone();
        let total = edit_idx.and_then(|i| d.widgets.get(i)).map_or(0, |w| w.total);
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
                    ..Default::default()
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
            total,
            preview: None,
            run_id: 0,
            running: false,
            error: None,
            date_range: range,
            filters,
            warn_below: def.warn_below,
            warn_above: def.warn_above,
        };
        studio.ed.vim.on = self.cfg.vim;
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
        let read_only = self.cfg.read_only_guard;
        let dash_project = self.active_dash().map(|d| d.def.project.clone()).unwrap_or_default();
        let Some(Overlay::WidgetStudio(s)) = &mut self.overlay else { return };
        let sql = s.ed.text().trim().to_string();
        if sql.is_empty() {
            s.error = Some("Enter SQL first, then press F5 / Ctrl+Enter to preview".into());
            return;
        }
        if read_only
            && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sql, "")
        {
            s.error = Some(format!(
                "Blocked by read_only_guard ({}). Widget Studio previews only allow read-only SELECT queries.",
                ops.join(", ")
            ));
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
        let project = if dash_project.is_empty() { self.project.clone() } else { dash_project };
        let today = chrono::Utc::now().date_naive();
        let params = dashboard::bind_params(&sql, &range, &filters, today);
        let o = self.opts(params);
        let max_usd = self.cfg.confirm_above_usd;
        let usd_per_tib = self.cfg.usd_per_tib;
        let bq = self.bq.clone();
        self.spawn(|tx| async move {
            let res = async {
                let dry = bq.dry_run(&project, &sql, &o).await?;
                if read_only
                    && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sql, &dry.statement)
                {
                    anyhow::bail!(
                        "Preview blocked by read_only_guard ({}). Widget Studio only allows read-only SELECT queries.",
                        ops.join(", ")
                    );
                }
                let cost = util::cost(dry.bytes, usd_per_tib);
                if dry.unknown || cost > max_usd {
                    anyhow::bail!(
                        "Preview blocked by cost guard ({}, ~{}). Add a partition filter or raise confirm_above_usd",
                        util::bytes(dry.bytes),
                        util::usd(cost)
                    );
                }
                // It may become a chart, whatever it is now.
                anyhow::Ok(bq.start_rows(&project, &sql, &o, dashboard::rows_for(WidgetKind::Chart)).await?.1)
            }
            .await;
            _ = tx.send(Msg::StudioPreview { run_id, res });
        });
    }

    pub(crate) fn got_studio_preview(&mut self, run_id: u64, res: anyhow::Result<FirstPage>) {
        let Some(Overlay::WidgetStudio(s)) = &mut self.overlay else { return };
        if s.run_id != run_id {
            return;
        }
        s.running = false;
        match res {
            Ok(p) => {
                let had_frame = s.frame.is_some();
                s.total = p.total;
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
        let (frame, total) = (s.frame.clone(), s.total);
        let now = util::now_ms();
        // Saving directly to an existing open DashboardTab if edit_idx is set.
        if let Some(idx) = s.edit_idx {
            let tab = self.tab().id;
            let mut cache_key = None;
            let mut sql_changed = false;
            if let Some(d) = self.active_dash()
                && idx < d.def.widgets.len()
            {
                sql_changed = d.def.widgets[idx].sql != wdef.sql;
                d.def.widgets[idx] = wdef.clone();
                if let Some(f) = &frame {
                    d.widgets[idx].frame = Some(f.clone());
                    d.widgets[idx].total = total;
                    d.widgets[idx].updated_at = now;
                    d.widgets[idx].stale = false;
                    cache_key = Some(super::dash_cache_key(&d.path, &d.def, &wdef.id));
                }
                d.rebuild_widget(idx);
            }
            if let (Some(k), Some(f)) = (cache_key, &frame) {
                self.store.cache_put(&k, &FrameSnap::from_frame(f, total, now));
            }
            self.save_active_dash();
            if sql_changed {
                self.dash_dry_one(tab, idx);
            }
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
                let k = super::dash_cache_key(&target_path, &def, &wdef.id);
                self.store.cache_put(&k, &FrameSnap::from_frame(f, total, now));
            }
        }
        if let Some(i) = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Dashboard(d) if d.path == target_path)) {
            let tab_id = self.tabs[i].id;
            if let TabKind::Dashboard(d) = &mut self.tabs[i].kind {
                d.def.widgets.push(wdef.clone());
                let mut run = WidgetRun { frame: frame.clone(), total, updated_at: if frame.is_some() { now } else { 0 }, ..Default::default() };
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

    pub(crate) fn studio_key(&mut self, k: KeyEvent) {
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
            if s.ed.vim.on && !ctrl && !alt {
                match s.ed.vim_key(k) {
                    crate::editor::vim::Out::Handled => {
                        self.overlay = Some(Overlay::WidgetStudio(s));
                        return;
                    }
                    crate::editor::vim::Out::Yank(y) => {
                        util::copy(&y);
                        self.overlay = Some(Overlay::WidgetStudio(s));
                        return;
                    }
                    _ => {}
                }
            }
            match k.code {
                K::Char('a') if ctrl => s.ed.select_all(),
                K::Char('c') if ctrl => {
                    if let Some(sel) = s.ed.selected() {
                        util::copy(sel);
                        self.toast(Tone::Info, "Copied selection");
                    }
                }
                K::Char('x') if ctrl => {
                    if let Some(sel) = s.ed.selected().map(str::to_string) {
                        util::copy(&sel);
                        s.ed.backspace();
                    }
                }
                K::Char('v') if ctrl => {
                    if let Some(clip) = util::paste() {
                        s.ed.insert(&clip);
                    }
                }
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
}
