//! Settings: the dialog, and following the config file while bqx runs.
use super::overlay::{Input, Overlay};
use super::state::*;
use super::{App, Tone};
use crate::config::{self, Config, Kind, SETTINGS};
use crate::editor::vim;
use crate::ui::theme::{NAMES, Theme};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};

#[derive(Default)]
pub struct Dialog {
    pub sel: usize,
    pub top: usize,
    pub edit: Option<Input>,
    pub filter: Input,
    pub filtering: bool,
    pub preview_theme: bool,
    pub error: Option<String>,
}

impl Dialog {
    /// Returns indices into [`SETTINGS`] matching the current filter query.
    pub fn visible_indices(&self) -> Vec<usize> {
        let q = self.filter.text.trim();
        if q.is_empty() {
            return (0..SETTINGS.len()).collect();
        }
        SETTINGS
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                q.split_whitespace().all(|w| {
                    crate::util::contains_ci(s.name, w)
                        || crate::util::contains_ci(s.section, w)
                        || crate::util::contains_ci(s.help, w)
                        || crate::util::contains_ci(s.key, w)
                })
            })
            .map(|(i, _)| i)
            .collect()
    }
}

impl App {
    /// Changes are written here from now on. Theme and vim keys chosen in older
    /// versions were kept elsewhere and won over the file; they move into it.
    pub fn use_config_file(&mut self, p: std::path::PathBuf) {
        self.config_file = Some(p);
        for (key, old) in [("theme", self.store.get("theme")), ("vim", self.store.get("vim").map(|v| if v == "1" { "true" } else { "false" }.to_string()))] {
            let Some(v) = old.filter(|v| !v.is_empty()) else { continue };
            // What cannot be written stays where it was.
            if self.cfg.get(key) == v || matches!(self.set_setting(key, &v), Ok(true) | Err(_)) {
                self.store.set(key, "");
            }
        }
    }

    /// Applies a setting and writes it to the file. False when it only holds
    /// until bqx is closed.
    pub(super) fn set_setting(&mut self, key: &str, value: &str) -> Result<bool, String> {
        let text = match &self.config_file {
            None => None,
            Some(p) => match std::fs::read_to_string(p) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("{}: {e}", p.display())),
            },
        };
        // Without a file, what is in effect is what a change starts from.
        let base = match (&text, &self.config_file) {
            (Some(t), _) => t.clone(),
            (None, Some(_)) => String::new(),
            (None, None) => toml::to_string(&self.cfg).unwrap_or_default(),
        };
        let new = config::edit(&base, key, value)?;
        let cfg = Config::parse(&new)?;
        let kept = self.config_file.as_ref().is_some_and(|p| {
            _ = p.parent().map(std::fs::create_dir_all);
            // Atomic temp-file + rename so crashes never leave a truncated config.toml.
            let tmp = p.with_extension(format!("toml.tmp.{}", std::process::id()));
            if std::fs::write(&tmp, &new).is_ok() {
                if std::fs::rename(&tmp, p).is_ok() {
                    true
                } else {
                    let _ = std::fs::remove_file(&tmp);
                    std::fs::write(p, &new).is_ok()
                }
            } else {
                false
            }
        });
        self.apply(cfg);
        Ok(kept)
    }

    /// A setting changed by a command rather than in the dialog.
    pub(super) fn change(&mut self, key: &str, value: &str, said: &str) {
        match self.set_setting(key, value) {
            Ok(kept) if kept || self.config_file.is_none() => self.toast(Tone::Info, said),
            Ok(_) => self.toast(Tone::Info, format!("{said} until you quit: the config file cannot be written")),
            Err(e) => self.toast(Tone::Bad, e),
        }
    }

    /// The file changed. It is read here, so an older state never wins.
    pub(super) fn reload_config(&mut self) {
        let Some(text) = self.config_file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        match Config::parse(&text) {
            Ok(c) => {
                let changed = self.apply(c);
                if !NAMES.contains(&self.cfg.theme.as_str()) {
                    self.toast(Tone::Bad, format!("There is no theme {}. Try one of: {}", self.cfg.theme, NAMES.join(", ")));
                } else if !changed.is_empty() {
                    self.toast(Tone::Good, format!("Settings applied: {}", changed.join(", ").to_lowercase()));
                }
            }
            Err(e) => self.toast(Tone::Bad, format!("Config file not applied, {e}")),
        }
    }

    /// Puts settings into effect and names those that changed.
    fn apply(&mut self, new: Config) -> Vec<&'static str> {
        let old = std::mem::replace(&mut self.cfg, new);
        let changed: Vec<_> = SETTINGS.iter().filter(|s| old.get(s.key) != self.cfg.get(s.key)).map(|s| s.name).collect();
        if old.theme != self.cfg.theme {
            self.theme = Theme::named(&self.cfg.theme);
        }
        if old.vim != self.cfg.vim {
            let on = self.cfg.vim;
            for t in &mut self.tabs {
                if let TabKind::Query(q) = &mut t.kind {
                    q.ed.vim.on = on;
                    q.ed.vim.mode = if on { vim::Mode::Normal } else { vim::Mode::Insert };
                }
            }
        }
        if old.extra_projects != self.cfg.extra_projects {
            self.cat.extra = self.cfg.extra_projects.clone();
            self.rebuild_nodes();
        }
        if (&old.location, old.max_gb_billed) != (&self.cfg.location, self.cfg.max_gb_billed) {
            // Dry runs were made under the old rules.
            for t in &mut self.tabs {
                if let TabKind::Query(q) = &mut t.kind {
                    (q.dry_key, q.seen) = (0, (u64::MAX, 0));
                }
            }
            self.after_input();
        }
        let (a, z) = (&old.ai, &self.cfg.ai);
        if (a.enabled, &a.provider, &a.url, &a.api_key_env, &a.complete_model, &a.ask_model, &a.effort)
            != (z.enabled, &z.provider, &z.url, &z.api_key_env, &z.complete_model, &z.ask_model, &z.effort)
        {
            if (&a.provider, &a.url, &a.api_key_env, &a.effort) != (&z.provider, &z.url, &z.api_key_env, &z.effort) {
                self.ai.client = crate::ai::Ai::configured(&z.url, &z.provider, &z.api_key_env, &z.effort);
                self.ai.models.clear();
                if a.provider != z.provider || a.url != z.url {
                    self.ai.confirmed_remote = None;
                }
            }
            (self.ai.ready, self.ai.ask_ready) = (false, false);
            if self.cfg.ai.enabled {
                self.fetch_models();
            }
        }
        // It must not read another row.
        if old.ai.read_results && !self.cfg.ai.read_results && self.ai.work.as_ref().is_some_and(|w| w.notes.is_some()) {
            self.stop_ai();
        }
        if !self.cfg.ai.enabled || !self.cfg.ai.ghost {
            self.timers.ghost_at = None;
        }
        changed
    }

    pub(super) fn settings_key(&mut self, k: KeyEvent, d: &mut Dialog) {
        if d.filtering {
            match k.code {
                K::Enter => {
                    d.filtering = false;
                }
                K::Down | K::Tab => {
                    let vis = d.visible_indices();
                    if !vis.is_empty() {
                        let pos = vis.iter().position(|&i| i == d.sel).map_or(0, |p| (p + 1) % vis.len());
                        d.sel = vis[pos];
                        d.preview_theme = false;
                    }
                }
                K::Up | K::BackTab => {
                    let vis = d.visible_indices();
                    if !vis.is_empty() {
                        let pos = vis.iter().position(|&i| i == d.sel).map_or(0, |p| (p + vis.len() - 1) % vis.len());
                        d.sel = vis[pos];
                        d.preview_theme = false;
                    }
                }
                _ => {
                    d.filter.key(k);
                    let vis = d.visible_indices();
                    if !vis.is_empty() && !vis.contains(&d.sel) {
                        d.sel = vis[0];
                    }
                    d.top = 0;
                    d.preview_theme = false;
                }
            }
            return;
        }
        let vis = d.visible_indices();
        if !vis.is_empty() && !vis.contains(&d.sel) {
            d.sel = vis[0];
        }
        let set = &SETTINGS[d.sel];
        if let Some(i) = &mut d.edit {
            match k.code {
                K::Enter => {
                    let v = i.text.clone();
                    d.error = self.enter(set.key, &v);
                    if d.error.is_none() {
                        d.edit = None;
                    }
                }
                _ => {
                    d.error = None;
                    i.key(k);
                }
            }
            return;
        }
        d.error = None;
        if k.code == K::Char('/') {
            d.filtering = true;
            d.preview_theme = false;
            return;
        }
        let now = self.cfg.get(set.key);
        // The value next to the one in effect, of a list that has a few.
        let turn = |v: &[String], by: isize| {
            let i = v.iter().position(|x| *x == now).map_or(0, |i| (i as isize + by).rem_euclid(v.len() as isize) as usize);
            v.get(i).cloned()
        };
        let by = if matches!(k.code, K::Left | K::Char('h')) { -1 } else { 1 };
        match k.code {
            K::Down | K::Char('j') | K::Tab => {
                if !vis.is_empty() {
                    let pos = vis.iter().position(|&i| i == d.sel).map_or(0, |p| (p + 1) % vis.len());
                    d.sel = vis[pos];
                    if d.sel != 0 {
                        d.preview_theme = false;
                    }
                }
            }
            K::Up | K::Char('k') | K::BackTab => {
                if !vis.is_empty() {
                    let pos = vis.iter().position(|&i| i == d.sel).map_or(0, |p| (p + vis.len() - 1) % vis.len());
                    d.sel = vis[pos];
                    if d.sel != 0 {
                        d.preview_theme = false;
                    }
                }
            }
            K::Home | K::Char('g') => {
                if let Some(&first) = vis.first() {
                    d.sel = first;
                    if d.sel != 0 {
                        d.preview_theme = false;
                    }
                }
            }
            K::End | K::Char('G') => {
                if let Some(&last) = vis.last() {
                    d.sel = last;
                    if d.sel != 0 {
                        d.preview_theme = false;
                    }
                }
            }
            K::Char('r') => {
                d.error = self.enter(set.key, "");
                if set.key == "theme" {
                    d.preview_theme = true;
                }
            }
            K::Char('y') => {
                crate::util::copy(&config::config_path().display().to_string());
                self.toast(Tone::Good, "Copied the path of the config file");
            }
            K::Enter | K::Char(' ' | 'h' | 'l') | K::Left | K::Right => {
                if vis.is_empty() {
                    return;
                }
                let step = k.code != K::Enter;
                let v = match set.kind {
                    Kind::Bool => Some((now != "true").to_string()),
                    Kind::Choice(v) => turn(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>(), by),
                    Kind::Model if step => turn(&self.ai.models, by),
                    _ => None,
                };
                match v {
                    Some(v) => {
                        d.error = self.enter(set.key, &v);
                        if set.key == "theme" {
                            d.preview_theme = true;
                        }
                    }
                    None if step && k.code != K::Char(' ') => {}
                    None => d.edit = Some(Input::new(now)),
                }
            }
            _ => {}
        }
    }

    pub(super) fn enter(&mut self, key: &str, v: &str) -> Option<String> {
        match self.set_setting(key, v) {
            Ok(kept) if kept || self.config_file.is_none() => None,
            Ok(_) => Some("In effect until you quit: the config file cannot be written".into()),
            Err(e) => Some(e),
        }
    }

    pub(super) fn settings(&mut self) {
        self.overlay = Some(Overlay::Settings(Default::default()));
        // What is installed may have changed since the start.
        if self.cfg.ai.enabled {
            self.fetch_models();
        }
    }
}
