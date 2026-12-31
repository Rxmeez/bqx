//! Named Workspaces / Tab Groups (`Space t w`).
//! Persists separate tab strips (query tabs + open mini-dashboards), active tab,
//! and billing project per workspace in SQLite (`workspaces` + `workspace_tabs`).
use super::overlay::{PickItem, PickKind, PromptKind};
use super::state::*;
use super::App;
use crate::store::SavedTab;
use std::path::PathBuf;

/// Sanitizes a workspace name (`q4-board`, `checkout-bug`, etc.).
pub fn clean_workspace_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') { c } else { '-' })
        .collect::<String>()
        .trim()
        .to_string()
}

impl App {
    /// Captures all persistable tabs (queries + dashboards) for the active workspace.
    pub fn collect_workspace_tabs(&self) -> (Vec<SavedTab>, usize) {
        let sandbox = self.tutorial.as_ref().map(|t| t.sandbox_tab);
        let mut active = 0;
        let mut v = vec![];
        for (i, t) in self.tabs.iter().enumerate() {
            if Some(t.id) == sandbox {
                continue;
            }
            match &t.kind {
                TabKind::Query(q) => {
                    if i <= self.active {
                        active = v.len();
                    }
                    v.push(SavedTab {
                        title: t.title.clone(),
                        sql: q.ed.text().into(),
                        cursor: q.ed.cur,
                        project: q.project.clone(),
                        kind: "query".into(),
                        path: q.file_path.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
                        ai_thread: q.ai_thread.to_store_json(),
                    });
                }
                TabKind::Dashboard(d) => {
                    if i <= self.active {
                        active = v.len();
                    }
                    v.push(SavedTab {
                        title: t.title.clone(),
                        sql: String::new(),
                        cursor: 0,
                        project: d.def.project.clone(),
                        kind: "dashboard".into(),
                        path: d.path.to_string_lossy().into_owned(),
                        ai_thread: String::new(),
                    });
                }
                _ => {}
            }
        }
        (v, active)
    }

    /// Restores a single `SavedTab` (either a `QueryTab` or an open `DashboardTab`).
    pub fn restore_workspace_tab(&mut self, t: SavedTab) {
        if t.kind == "dashboard" {
            let p = PathBuf::from(&t.path);
            if p.is_file() {
                self.open_dashboard_path(p);
            }
            return;
        }
        let path = (!t.path.is_empty()).then(|| PathBuf::from(&t.path));
        self.restore(t);
        if let Some(p) = path
            && let Some(TabKind::Query(q)) = self.tabs.last_mut().map(|tab| &mut tab.kind)
        {
            match std::fs::read_to_string(&p) {
                Ok(text) => q.link(p, text),
                Err(_) => q.file_path = Some(p),
            }
        }
    }

    /// Refreshes the cached workspace count (used by the top bar to stay clutter-free
    /// when only `"default"` exists).
    pub fn sync_workspace_count(&mut self) {
        self.workspace_count = self.store.list_workspaces().map_or(1, |v| v.len().max(1));
    }

    /// Opens the `Space t w` Named Workspaces picker.
    pub fn open_workspaces(&mut self) {
        self.save_tabs();
        let list = self.store.list_workspaces().unwrap_or_default();
        self.workspace_names = list.iter().map(|w| w.name.clone()).collect();
        self.workspace_count = list.len().max(1);
        let mut items = Vec::with_capacity(list.len() + 1);
        items.push(PickItem {
            kind: PickKind::Workspaces,
            icon: "+",
            label: "New workspace…".into(),
            detail: "Fresh tab strip & project (or just type a name)".into(),
            right: "Enter".into(),
            id: usize::MAX,
            also: "create add new group session",
        });
        for (id, w) in list.iter().enumerate() {
            let mut parts = vec![];
            if w.query_tabs > 0 {
                parts.push(format!("{} tab{}", w.query_tabs, if w.query_tabs == 1 { "" } else { "s" }));
            }
            if w.dashboard_tabs > 0 {
                parts.push(format!("{} board{}", w.dashboard_tabs, if w.dashboard_tabs == 1 { "" } else { "s" }));
            }
            if parts.is_empty() {
                parts.push("empty".into());
            }
            if !w.project.is_empty() {
                parts.push(w.project.clone());
            }
            let is_cur = w.name == self.workspace;
            items.push(PickItem {
                kind: PickKind::Workspaces,
                icon: if is_cur { "●" } else { "◈" },
                label: w.name.clone(),
                detail: parts.join(" · "),
                right: if is_cur { "active".into() } else { String::new() },
                id,
                also: "",
            });
        }
        self.pick(PickKind::Workspaces, items);
    }

    /// Saves the current workspace and swaps instantaneously to `target`.
    pub fn switch_workspace(&mut self, target: &str) {
        let target = clean_workspace_name(target);
        if target.is_empty() {
            return;
        }
        if target == self.workspace {
            return self.toast(Tone::Info, format!("Already in workspace \"{target}\""));
        }
        self.stop_ai();
        self.save_tabs();
        self.timers.ghost_at = None;
        self.timers.dry_at = None;
        // Cancel any running BigQuery queries on outgoing workspace tabs so they don't keep billing.
        let running_jobs: Vec<crate::bq::types::JobId> = self
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Query(q) => match &q.state {
                    RunState::Running { job: Some(j), .. } => Some(j.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        for j in running_jobs {
            self.send_cancel(j);
        }

        let (ws_proj, saved, active) = self.store.load_workspace(&target).unwrap_or_default();
        self.tabs.clear();
        self.closed.clear();
        self.active = 0;
        self.workspace = target.clone();
        self.store.set_active_workspace(&target);
        if !ws_proj.is_empty() && ws_proj != self.project {
            self.project = ws_proj.clone();
            self.store.set("project", &ws_proj);
            self.explorer.open.insert(ws_proj.clone());
            self.open_project(&ws_proj, true);
            self.rebuild_nodes();
        }
        for t in saved {
            self.restore_workspace_tab(t);
        }
        if self.tabs.is_empty() {
            self.new_query("", None);
        }
        self.active = active.min(self.tabs.len().saturating_sub(1));
        self.focus = match &self.tabs[self.active].kind {
            TabKind::Query(_) => Focus::Editor,
            _ => Focus::Results,
        };
        self.layout.zoom = false;
        self.sync_project();
        self.save_tabs();
        self.sync_workspace_count();
        self.after_input();
        let n = self.tabs.len();
        self.toast(Tone::Good, format!("Workspace \"{target}\" ({n} tab{})", if n == 1 { "" } else { "s" }));
    }

    /// Creates a new named workspace (with 1 clean query tab) and switches to it.
    pub fn create_workspace(&mut self, raw: &str) {
        let name = clean_workspace_name(raw);
        if name.is_empty() {
            return self.toast(Tone::Warn, "Workspace name cannot be empty");
        }
        if self.store.list_workspaces().unwrap_or_default().iter().any(|w| w.name == name) {
            return self.switch_workspace(&name);
        }
        self.switch_workspace(&name);
    }

    /// Prompts to rename the selected or active workspace.
    pub fn prompt_rename_workspace(&mut self, old: String) {
        self.workspace_renaming = Some(old.clone());
        self.prompt(PromptKind::RenameWorkspace, &format!("Rename workspace \"{old}\""), "Enter to rename · Esc cancel", old);
    }

    pub fn rename_workspace(&mut self, old: &str, raw_new: &str) {
        let new_name = clean_workspace_name(raw_new);
        if new_name.is_empty() || new_name == old {
            return;
        }
        if self.store.list_workspaces().unwrap_or_default().iter().any(|w| w.name == new_name) {
            return self.toast(Tone::Warn, format!("Workspace \"{new_name}\" already exists"));
        }
        if let Err(e) = self.store.rename_workspace(old, &new_name) {
            return self.toast(Tone::Bad, format!("Rename failed: {e}"));
        }
        if self.workspace == old {
            self.workspace = new_name.clone();
        }
        self.sync_workspace_count();
        self.toast(Tone::Good, format!("Renamed workspace \"{old}\" → \"{new_name}\""));
    }

    pub fn delete_workspace(&mut self, name: &str) {
        let list = self.store.list_workspaces().unwrap_or_default();
        if list.len() <= 1 {
            return self.toast(Tone::Info, "Cannot delete the last remaining workspace");
        }
        if name == self.workspace {
            let fallback = list
                .iter()
                .find(|w| w.name == "default" && w.name != name)
                .or_else(|| list.iter().find(|w| w.name != name))
                .map(|w| w.name.clone())
                .unwrap_or_else(|| "default".into());
            self.switch_workspace(&fallback);
        }
        let _ = self.store.delete_workspace(name);
        self.sync_workspace_count();
        self.toast(Tone::Info, format!("Deleted workspace \"{name}\""));
    }
}
