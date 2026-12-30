//! Shared dashboard filters overlay (built-in date range + custom `@param` dropdowns).
use super::super::overlay::{Input, Overlay};
use super::super::{App, Msg, Tone};
use crate::dashboard::{self, DATE_PRESETS, DashFilter};
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};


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
    // ---- Shared Filters Overlay ----------------------------------------

    pub(crate) fn open_dash_filter(&mut self, mode: FilterMode) {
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

    pub(crate) fn dash_filter_key(&mut self, k: KeyEvent) {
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
        let read_only = self.cfg.read_only_guard;
        if read_only
            && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sql, "")
        {
            if let Some(Overlay::DashFilter(o)) = &mut self.overlay {
                o.error = Some(format!("Filter options_sql blocked by read_only_guard ({})", ops.join(", ")));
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
                if read_only
                    && let crate::sql::WriteKind::Mutating(ops) = crate::sql::classify_write(&sql, &d.statement)
                {
                    anyhow::bail!("Filter options_sql blocked by read_only_guard ({})", ops.join(", "));
                }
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

    pub(crate) fn got_dash_filter_options(&mut self, tab: u64, idx: usize, res: anyhow::Result<Vec<String>>) {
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
}
