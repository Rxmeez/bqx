//! First-run interactive walkthrough with a zero-cost offline sandbox.
//! Turns `tutorial = false` in `config.toml` once completed or skipped so it
//! never interrupts again, while remaining replayable via `Ctrl+K`.
use super::App;
use super::state::*;
use crate::bq::types::{DryRun, Field, Ty};
use crate::editor::{Editor, vim};
use crate::grid::frame::Frame;
use crate::grid::sheet::{Kind as SheetKind, Sheet};
use std::sync::Arc;

pub const STEPS: usize = 5;

pub struct StepInfo {
    pub title: &'static str,
    pub body: &'static str,
    pub try_hint: &'static str,
}

pub const STEP_INFO: [StepInfo; STEPS] = [
    StepInfo {
        title: "Welcome to bqx — The 3-Key Rule",
        body: "You only need 3 habits: Ctrl+Enter runs SQL, Ctrl+K finds or runs anything, and clickable buttons teach their shortcut inline so you grow into keyboard speed naturally.",
        try_hint: "Sample data is loaded ($0 cost). Click Next or press Alt+→",
    },
    StepInfo {
        title: "Write SQL, Fullscreen & Live Cost Guard",
        body: "bqx dry-runs as you type (see the cost chip below the editor) and asks before expensive runs. Click ↗ Full or press Alt+Z to write fullscreen — Esc or running returns to split screen.",
        try_hint: "Try it: press Alt+Z or click ↗ Full (Esc returns to split)",
    },
    StepInfo {
        title: "Slice, Filter & Chart Results ($0 Local)",
        body: "Use the Results bar above the table: click Filter (f), Chart (t), Heat (H), Profile (i), Export (e), or ↗ Full (z). Click any column header to sort, or right-click for column actions.",
        try_hint: "Try it: click Chart t (or press t) to plot the sample rows",
    },
    StepInfo {
        title: "Command Palette, Context Menu & Help",
        body: "No need to memorize 100 keys: Ctrl+K surfaces recent & current-pane commands first, Right-click / ⋯ opens a menu for the item under your cursor, and F1 / ? searches all shortcuts.",
        try_hint: "Try it: press Ctrl+K to search commands, tables, and history",
    },
    StepInfo {
        title: "Mini-Dashboards & You're Ready!",
        body: "Click ⊞ Pin from any query or chart to build a disposable Mini-Dashboard in Widget Studio (KPI tiles, multi-series charts, shared filters, manual refresh). Click ⊞ in the top bar anytime.",
        try_hint: "Click Finish — this walkthrough turns itself off in config.toml",
    },
];

pub struct Tutorial {
    pub step: usize,
    pub sandbox_tab: u64,
    pub tried: [bool; STEPS],
    pub prev_active: usize,
}

impl App {
    /// Auto-starts the walkthrough only on a genuinely fresh interactive session
    /// (never when opening a file, never when history already exists, and never
    /// after `tutorial = false` has been saved).
    #[cfg(test)]
    pub fn maybe_start_tutorial(&mut self) {
        if !self.cfg.tutorial || !self.history.is_empty() || self.store.get("tutorial_done").is_some() {
            return;
        }
        self.start_tutorial();
    }

    /// Launches (or restarts) the interactive walkthrough with a zero-cost sample tab.
    pub fn start_tutorial(&mut self) {
        if self.tutorial.is_some() {
            return;
        }
        self.overlay = None;
        self.layout.zoom = false;
        let prev_active = self.active;
        let id = self.id();
        let sql = "SELECT\n  DATE(created_at) AS day,\n  status,\n  COUNT(*) AS orders,\n  SUM(num_of_item) AS items\nFROM `bigquery-public-data.thelook_ecommerce.orders`\nWHERE created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 30 DAY)\nGROUP BY 1, 2\nORDER BY 1, 2";
        let mut ed = Editor::new(sql);
        ed.cur = sql.len();
        ed.vim.on = self.cfg.vim;
        ed.vim.mode = vim::Mode::Insert;

        let fields = vec![
            Field::new("day", Ty::Date),
            Field::new("status", Ty::String),
            Field::new("orders", Ty::Int),
            Field::new("items", Ty::Int),
        ];
        let mut frame = Frame::new(fields.clone());
        let sample = [
            ("2026-12-22", "Complete", 142, 218),
            ("2026-12-22", "Shipped", 118, 176),
            ("2026-12-22", "Processing", 64, 95),
            ("2026-12-23", "Complete", 156, 241),
            ("2026-12-23", "Shipped", 129, 194),
            ("2026-12-23", "Processing", 71, 108),
            ("2026-12-24", "Complete", 168, 259),
            ("2026-12-24", "Shipped", 137, 206),
            ("2026-12-24", "Processing", 75, 114),
            ("2026-12-25", "Complete", 184, 282),
            ("2026-12-25", "Shipped", 149, 224),
            ("2026-12-25", "Processing", 82, 125),
        ];
        for (day, status, ord, items) in sample {
            frame.cols[0].push_str(day);
            frame.cols[1].push_str(status);
            frame.cols[2].push_int(ord);
            frame.cols[3].push_int(items);
            frame.len += 1;
        }
        let len = frame.len as u64;
        let sheet = Sheet::new("results", SheetKind::Data, Arc::new(frame));
        let grid = Grid {
            sheets: vec![sheet],
            source: None,
            fields: Arc::new(fields.clone()),
            total: len,
            loading: false,
            gen_id: 0,
            profile: None,
            pending: None,
            parent: None,
            drilled: None,
            trail: vec![],
            remote: None,
            truncated: false,
            loaded_only: false,
            slicing: None,
            counting: None,
            took: 142,
            bill: None,
            source_file: None,
        };
        let dry = DryRun {
            bytes: 4_404_019,
            precise: true,
            unknown: false,
            statement: "SELECT".into(),
            fields,
            tables: vec![],
            params: vec![],
        };
        let seen = (ed.version, ed.cur);
        let mut q = QueryTab {
            ed,
            project: self.project.clone(),
            named: true,
            seen,
            dry: Dry::Ok(Arc::new(dry)),
            state: RunState::Done,
            took: 142,
            grid: Some(grid),
            ..Default::default()
        };
        q.dry_key = super::dry_key(&q);
        self.tabs.push(Tab { id, title: "walkthrough".into(), kind: TabKind::Query(Box::new(q)) });
        self.active = self.tabs.len() - 1;
        self.focus = Focus::Editor;
        self.tutorial = Some(Tutorial { step: 0, sandbox_tab: id, tried: [false; STEPS], prev_active });
    }

    pub fn tutorial_next(&mut self) {
        let Some(t) = &mut self.tutorial else { return };
        if t.step + 1 >= STEPS {
            return self.finish_tutorial(true);
        }
        t.step += 1;
        let step = t.step;
        self.tutorial_sync_focus(step);
    }

    pub fn tutorial_prev(&mut self) {
        let Some(t) = &mut self.tutorial else { return };
        if t.step == 0 {
            return;
        }
        t.step -= 1;
        let step = t.step;
        self.tutorial_sync_focus(step);
    }

    fn tutorial_sync_focus(&mut self, step: usize) {
        self.layout.zoom = false;
        // Return to the sandbox tab if the user wandered off.
        if let Some(tid) = self.tutorial.as_ref().map(|t| t.sandbox_tab)
            && let Some(idx) = self.tabs.iter().position(|t| t.id == tid)
        {
            self.active = idx;
        }
        self.focus = match step {
            0 | 1 => Focus::Editor,
            _ => Focus::Results,
        };
    }

    /// Detects when the user organically tries the current walkthrough step live.
    pub(super) fn tutorial_observe(&mut self) {
        let Some(t) = &self.tutorial else { return };
        let step = t.step;
        let hit = match step {
            0 => self.overlay.is_some(),
            1 => self.layout.zoom && self.focus == Focus::Editor,
            2 => self.grid().is_some_and(|g| g.top().chart.is_some() || !g.top().filters.is_empty() || !g.top().sorts.is_empty()),
            3 => matches!(
                self.overlay,
                Some(super::overlay::Overlay::Picker(_) | super::overlay::Overlay::Menu { .. } | super::overlay::Overlay::Help { .. })
            ),
            4 => matches!(self.overlay, Some(super::overlay::Overlay::WidgetStudio(_))) || matches!(self.tabs[self.active].kind, TabKind::Dashboard(_)),
            _ => false,
        };
        if hit && let Some(t) = &mut self.tutorial {
            t.tried[step] = true;
        }
    }

    /// Finishes or skips the walkthrough, persists `tutorial = false` into `config.toml`
    /// (and SQLite fallback), and cleans up the sandbox tab.
    pub fn finish_tutorial(&mut self, completed: bool) {
        let Some(tut) = self.tutorial.take() else { return };
        self.layout.zoom = false;
        self.cfg.tutorial = false;
        self.store.set("tutorial_done", "1");
        self.persist_tutorial_off();

        if let Some(idx) = self.tabs.iter().position(|t| t.id == tut.sandbox_tab) {
            self.tabs.remove(idx);
            if self.tabs.is_empty() {
                self.new_query("", None);
            } else {
                self.active = tut.prev_active.min(self.tabs.len() - 1);
                self.focus = match self.tabs[self.active].kind {
                    TabKind::Query(_) => Focus::Editor,
                    _ => Focus::Results,
                };
            }
        }
        let msg = if completed {
            "Walkthrough complete — replay anytime via Ctrl+K → Start walkthrough"
        } else {
            "Walkthrough dismissed — replay anytime via Ctrl+K → Start walkthrough"
        };
        self.toast(Tone::Good, msg);
    }

    fn persist_tutorial_off(&self) {
        let Some(path) = &self.config_file else { return };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let Ok(updated) = crate::config::edit(&text, "tutorial", "false") else { return };
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(path, updated);
    }
}
