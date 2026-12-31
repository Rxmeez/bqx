//! Global keybindings, leader sequences, ex commands, pickers and command dispatch.
use super::super::action::{Action, MOVED, PANE_KEYS, SPECS};
use super::super::overlay::*;
use super::super::state::*;
use super::super::{App, web};
use crate::bq::types::*;
use crate::export::to_text;
use crate::grid::sheet::Sheet;
use crate::ui::fx::What;
use crate::ui::theme;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::time::Instant;

impl App {
    /// What Option means on a Mac. Most terminals type a character for it, and
    /// send Option+→ the way a shell wants it, which is Alt+f.
    fn option_key(&mut self, k: KeyEvent) -> KeyEvent {
        if !self.mac {
            return k;
        }
        let K::Char(c) = k.code else { return k };
        if k.modifiers.contains(M::ALT) {
            return match c {
                'f' => KeyEvent::new(K::Right, k.modifiers),
                'b' => KeyEvent::new(K::Left, k.modifiers),
                _ => k,
            };
        }
        // Someone who writes Greek means the letters.
        self.greek |= matches!(c, 'α'..='ω' | 'Α'..='Ω') && !matches!(c, 'π' | 'Ω');
        let text = self.overlay.is_some() || self.typing();
        let to = match c {
            _ if self.overlay.is_some() || self.greek => return k,
            'Ω' => 'z',
            'ƒ' => return KeyEvent::from(K::F(8)),
            '†' => 't',
            'π' => 'p',
            'µ' if !text => 'm',
            _ => return k,
        };
        KeyEvent::new(K::Char(to), M::ALT)
    }

    pub(crate) fn key(&mut self, k: KeyEvent) {
        let k = self.option_key(k);
        if let Some(r) = self.macros.recording.as_mut().filter(|_| !self.macros.playing) {
            r.1.push(k);
        }
        if self.overlay.is_some() {
            return self.overlay_key(k);
        }
        if let Some(p) = self.prefix.take() {
            return self.prefixed(&p, k);
        }
        let ctrl = k.modifiers.contains(M::CONTROL);
        let alt = k.modifiers.contains(M::ALT);
        let shift = k.modifiers.contains(M::SHIFT);
        let cmd = k.modifiers.contains(M::SUPER);
        if ctrl && self.focus == Focus::Editor && self.q().is_some_and(|q| q.popup.is_some()) {
            match k.code {
                // The suggestion on screen promises this key, unless the list is in use.
                K::Char('n') if self.next.as_ref().is_some_and(|n| n.ready) && self.q().is_some_and(|q| q.popup.as_ref().is_some_and(|p| !p.touched)) => return self.act(Action::Next),
                K::Char('n') => return self.editor_key(KeyEvent::from(K::Down)),
                K::Char('p') if !shift => return self.editor_key(KeyEvent::from(K::Up)),
                _ => {}
            }
        }
        if !self.typing() && !ctrl && !alt && !cmd {
            let busy = self.focus == Focus::Editor && self.q().is_some_and(|q| q.ed.vim.busy());
            match k.code {
                K::Char(' ') if !busy => return self.prefix = Some(" ".into()),
                K::Char(':') if !busy => return self.omni("", true),
                K::Char('g') if self.focus != Focus::Editor => return self.prefix = Some("g".into()),
                _ => {}
            }
        }
        if ctrl && k.code == K::Char('x') && !self.typing() && self.focus == Focus::Editor {
            self.prefix = Some("^x".into());
            return;
        }
        let ai_typing = self.focus == Focus::Results && self.q().is_some_and(|q| q.bottom == BottomView::Ai && q.ai_thread.typing);
        if ctrl && k.code == K::Char('w') && (self.cfg.vim || ai_typing) {
            // Vim / AI chat: delete a word while typing, otherwise the window prefix.
            if ai_typing {
                return self.ai_chat_key(k);
            }
            if self.typing() && self.focus == Focus::Editor {
                return self.editor_key(KeyEvent::new(K::Backspace, M::CONTROL));
            }
            self.prefix = Some("^w".into());
            return;
        }
        if ai_typing && ((ctrl && k.code == K::Char('j')) || (alt && k.code == K::Enter)) {
            return self.ai_chat_key(k);
        }
        let global = match k.code {
            K::Char('p' | 'P') if (ctrl || cmd) && shift => Some(Action::Palette),
            K::Char('P') if ctrl => Some(Action::Palette),
            K::Char('k' | 'p') if cmd => Some(Action::Palette),
            K::Char('n') if ctrl => Some(Action::Next),
            K::Char('q') if ctrl => Some(Action::Quit),
            K::Char('k') if ctrl => Some(Action::Palette),
            K::Char('p') if ctrl => Some(Action::Projects),
            K::Char('o') if ctrl => Some(Action::FindTable),
            K::Char('r') if ctrl => Some(Action::History),
            K::Char('t') if ctrl => Some(Action::NewTab),
            K::Char('w') if ctrl => Some(Action::CloseTab),
            K::Char('g') if ctrl => Some(Action::TabList),
            K::Char('b') if ctrl => Some(Action::ToggleExplorer),
            K::Char('e') if ctrl => Some(Action::FocusExplorer),
            K::Char('l') if ctrl => Some(Action::Ask),
            K::Char('s') if ctrl => Some(Action::Save),
            // Terminals without the kitty protocol send Ctrl+Enter as Ctrl+J.
            K::Char('j') if ctrl => Some(Action::Run),
            // macOS and some terminals open their own menu for Ctrl+Shift+Enter.
            // Terminals without the kitty protocol send Ctrl+] as Ctrl+5.
            K::Char(']' | '5') if ctrl => Some(Action::RunCte),
            K::Enter if (ctrl || alt) && shift => Some(Action::RunCte),
            K::Enter if ctrl || alt => Some(Action::Run),
            K::F(5) => Some(Action::Run),
            K::F(1) => Some(Action::Help),
            K::F(2) => Some(Action::RenameTab),
            K::F(3) => Some(Action::Jobs),
            K::F(4) => Some(Action::OpenTableAtCursor),
            K::F(6) => Some(Action::CycleFocus),
            K::F(7) | K::F(11) => Some(Action::Zoom),
            K::F(8) => Some(Action::Format),
            K::F(9) => Some(Action::ExpandStar),
            K::PageDown if ctrl => Some(Action::NextTab),
            K::PageUp if ctrl => Some(Action::PrevTab),
            K::Tab if ctrl => Some(if shift { Action::PrevTab } else { Action::NextTab }),
            K::Char('t') if alt => Some(Action::ReopenTab),
            K::Char('z') if alt => Some(Action::Zoom),
            K::Char('p') if alt => Some(Action::AddPartitionFilter),
            K::Char('m') if alt => Some(Action::ToggleMouse),
            K::Right if alt && self.tutorial.is_some() => return self.tutorial_next(),
            K::Left if alt && self.tutorial.is_some() => return self.tutorial_prev(),
            K::Char('f') if alt && !shift && self.focus == Focus::Editor => Some(Action::Format),
            K::Char(c @ '1'..='9') if alt => return self.switch(c as usize - '1' as usize),
            _ => None,
        };
        if let Some(a) = global {
            return self.act(a);
        }
        if self.focus != Focus::Editor && !self.typing() && !ctrl && !alt {
            let in_ai = self.q().is_some_and(|q| q.bottom == BottomView::Ai);
            match k.code {
                K::Char(']') => return self.act(Action::NextTab),
                K::Char('[') => return self.act(Action::PrevTab),
                K::Char('?') => return self.act(Action::Help),
                K::Char('z') => return self.act(Action::Zoom),
                K::Tab | K::BackTab if !matches!(self.tab().kind, TabKind::Table(_)) || self.focus == Focus::Explorer => return self.act(Action::CycleFocus),
                K::Char(c @ '1'..='9') if !matches!(self.tab().kind, TabKind::Table(_)) && !in_ai => return self.switch(c as usize - '1' as usize),
                _ => {}
            }
        }
        self.pane_key(k);
    }

    /// Second and later keys of a sequence: Space (leader), `g` or Ctrl+W.
    fn prefixed(&mut self, p: &str, k: KeyEvent) {
        if p == "^x" {
            if k.code == K::Char('e') && k.modifiers.contains(M::CONTROL) {
                self.act(Action::ExternalEditor);
            }
            return;
        }
        let K::Char(c) = k.code else {
            if k.code == K::Backspace && p.len() > 1 && p.starts_with(' ') {
                self.prefix = Some(p[..p.len() - 1].into());
            }
            return;
        };
        use Action as A;
        let a = match (p, c) {
            ("g", 'g') => return self.pane_key(KeyEvent::from(K::Char('g'))),
            ("g", _) => return self.go_to(c),
            ("^w", 'h') => A::FocusExplorer,
            ("^w", 'j') => A::FocusResults,
            ("^w", 'k' | 'l') => A::FocusEditor,
            ("^w", 'w') => A::CycleFocus,
            ("^w", 'o') => A::Zoom,
            ("^w", 'c' | 'q') => A::CloseTab,
            ("^w", _) => return,
            _ => {
                let seq = format!("{p}{c}");
                let s = &seq[1..];
                if let Some(x) = SPECS.iter().find(|x| x.leader == s) {
                    x.action
                } else {
                    if SPECS.iter().any(|x| x.leader.starts_with(s)) {
                        self.prefix = Some(seq);
                    } else if let Some(x) = MOVED.iter().find(|m| m.0 == s).and_then(|m| SPECS.iter().find(|x| x.leader == m.1)) {
                        let keys: Vec<_> = x.leader.chars().map(String::from).collect();
                        self.toast(Tone::Info, format!("{} is now Space {}", x.name.trim_end_matches('…'), keys.join(" ")));
                    } else {
                        self.toast(Tone::Info, format!("Space {s} is not a command. Space Space finds them all"));
                    }
                    return;
                }
            }
        };
        if a == A::FocusExplorer && self.focus == Focus::Explorer {
            return;
        }
        self.act(a);
    }

    /// Vim's `g` commands that leave the text alone.
    pub(super) fn go_to(&mut self, c: char) {
        // `=`: half a statement has no layout of its own, so all of it is formatted.
        if c == '=' {
            let Some(q) = self.q() else { return };
            let (cur, (a, b)) = (q.ed.cur, q.ed.statement());
            q.ed.go(a, false);
            q.ed.go(b, true);
            self.act(Action::Format);
            if let Some(q) = self.q() {
                q.ed.go(cur, false);
            }
            return;
        }
        self.act(match c {
            't' => Action::NextTab,
            'T' => Action::PrevTab,
            'd' => Action::OpenTableAtCursor,
            'x' => Action::WebConsole,
            _ => return,
        });
    }

    /// Vim's command line. Returns false when `s` is not an ex command.
    pub(super) fn ex(&mut self, s: &str) -> bool {
        let s = s.trim();
        if let Ok(n) = s.parse::<usize>() {
            if let Some(q) = self.q() {
                let p = q.ed.line(n.clamp(1, q.ed.line_count()) - 1).start;
                q.ed.go(p, false);
            } else if let Some(g) = self.grid() {
                g.top().row = 0;
                g.top().move_row(n.max(1) as isize - 1);
            }
            return true;
        }
        if let Some(b) = s.strip_prefix("%s/") {
            let mut it = b.splitn(3, '/');
            let (a, z) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
            if !a.is_empty() {
                self.submit(PromptKind::Replace, &format!("{a} => {z}"), false);
            }
            return true;
        }
        self.act(match s {
            "w" => Action::Save,
            "q" | "bd" | "tabc" | "tabclose" => Action::CloseTab,
            "qa" | "q!" | "qa!" | "wqa" | "xa" => Action::Quit,
            "e" | "tabnew" | "enew" | "new" => Action::NewTab,
            "ls" | "b" | "buffers" => Action::TabList,
            "bn" | "tabn" => Action::NextTab,
            "bp" | "tabp" => Action::PrevTab,
            "h" | "help" => Action::Help,
            "colo" | "colorscheme" => Action::Theme,
            "noh" => {
                if let Some(q) = self.q() {
                    q.ed.search.clear();
                }
                return true;
            }
            _ => return false,
        });
        true
    }

    /// One box that finds anything: commands, tabs, projects, tables and past
    /// queries. `>`, `@` and `#` narrow it to commands, tables or queries.
    pub(crate) fn omni(&mut self, query: &str, ex: bool) {
        let mut items = vec![];
        if let Some(n) = self.next.as_ref().filter(|n| n.ready) {
            items.push(PickItem { label: n.label.clone(), detail: "suggested".into(), right: "Ctrl+N".into(), icon: "▸", kind: PickKind::Next, ..Default::default() });
        }
        items.extend(self.command_items());
        items.extend(self.tab_items().into_iter().filter(|i| i.id != self.active));
        items.extend(self.project_items());
        let above = items.len();
        items.extend(self.dataset_items());
        items.extend(self.field_items());
        items.extend(self.dashboard_items());
        items.extend(self.saved_file_items());
        let offer = Offer { items, above, tables: self.cat.names(&self.project, true), past: self.past() };
        let mut p = Picker::new(PickKind::Anything, offer, Input::new(query), &self.history);
        p.ex = ex;
        self.overlay = Some(Overlay::Picker(Box::new(p)));
    }

    /// Past queries that the filters of the history let through.
    fn past(&self) -> Vec<usize> {
        let ok = |h: &crate::store::HistoryItem| (self.hist_all || h.project == self.project) && (!self.hist_bqx_only || h.from_bqx);
        (0..self.history.len()).filter(|&i| ok(&self.history[i])).collect()
    }

    /// A line of a picker, with everything that is shown of it.
    pub fn pick_item(&self, p: &Picker, row: Row) -> PickItem {
        match row {
            Row::Item(i) => p.offer.items[i].clone(),
            Row::Table(i) => {
                let r = p.offer.tables.get(i);
                let t = self.cat.listed(&r).unwrap_or_default();
                let view = t.kind.contains("VIEW");
                // Size and freshness tell similar names apart.
                let mut right = vec![];
                if view || t.modified == 0 {
                    right.push(t.kind.to_lowercase().replace('_', " "));
                } else {
                    right.push(format!("{} rows · {}", util::short_count(t.rows as u64), util::bytes(t.bytes as u64)));
                }
                right.extend(t.partition.as_ref().map(|p| p.to_lowercase()));
                if t.modified > 0 {
                    right.push(util::ago(t.modified));
                }
                PickItem { also: "", label: p.offer.tables.label(i).into(), detail: p.offer.tables.full(i).into(), right: right.join(" · "), icon: if view { "◫" } else { "▦" }, id: i, kind: PickKind::Tables }
            }
            Row::Past(i) => {
                let h = &self.history[i];
                let icon = if h.starred { "★" } else if h.error.is_some() { "✗" } else if h.from_bqx { "✦" } else { "·" };
                PickItem { also: "", label: past_label(h), detail: String::new(), right: util::ago(h.at), icon, id: i, kind: PickKind::History }
            }
        }
    }

    fn command_items(&self) -> Vec<PickItem> {
        let keys = |s: &super::super::action::Spec| match (s.key, s.leader) {
            (k, "") => k.to_string(),
            ("", l) => format!("Space {l}"),
            (k, l) => format!("{k}  Space {l}"),
        };
        let edits = self.focus == Focus::Editor;
        let pane = match &self.tabs[self.active].kind {
            _ if self.focus == Focus::Explorer => "Explorer",
            TabKind::Jobs(_) => "Jobs",
            TabKind::Dashboard(_) if matches!(&self.tabs[self.active].kind, TabKind::Dashboard(d) if d.zoomed.is_none()) => "Dashboard",
            TabKind::Table(t) if t.page != TablePage::Preview => "Table",
            TabKind::Query(q) if q.bottom == BottomView::Ai => "AI chat",
            TabKind::Query(q) if q.grid.is_none() || q.bottom != BottomView::Results => "",
            k if k.grid().is_some_and(|g| g.sheets.last().is_some_and(|s| s.chart.is_some())) => "Chart",
            _ => "Grid",
        };
        // Context-curated actions that are most likely wanted right now.
        let top_actions: &[Action] = if edits {
            &[Action::Run, Action::Format, Action::History, Action::FindTable, Action::Ask, Action::Save, Action::PinToDashboard, Action::Dashboards, Action::Versus]
        } else if pane == "Grid" {
            &[Action::Chart, Action::Export, Action::PinToDashboard, Action::SaveTable, Action::Freq, Action::Group, Action::Describe, Action::Compare, Action::Profile]
        } else if pane == "Chart" {
            &[Action::Export, Action::PinToDashboard, Action::Compare, Action::Dashboards]
        } else if pane == "Dashboard" {
            &[Action::Dashboards, Action::Refresh, Action::Config, Action::Help]
        } else {
            &[Action::FindTable, Action::Dashboards, Action::History, Action::Jobs, Action::Projects, Action::Config]
        };

        let mut out = Vec::with_capacity(SPECS.len() + 24);
        let mut seen_spec = vec![false; SPECS.len()];

        // 1. Recently used commands first so repeated tasks are Ctrl+K -> Enter.
        for &a in self.recent_actions.iter().take(3) {
            if let Some((id, s)) = SPECS.iter().enumerate().find(|(_, s)| s.action == a)
                && !seen_spec[id]
            {
                seen_spec[id] = true;
                out.push(PickItem { label: s.name.into(), also: s.action.also(), detail: "recent".into(), right: keys(s), icon: "↺", id, kind: PickKind::Commands });
            }
        }

        const FIRST: [&str; 3] = ["f", "s", "S"];
        // 2. Top actions for the current pane (mixing key pane actions like Filter/Sort).
        if !edits && pane == "Grid" {
            for want in FIRST {
                if let Some((id, c)) = PANE_KEYS.iter().enumerate().find(|(_, c)| c.0 == "Grid" && c.1 == want) {
                    out.push(PickItem { label: c.2.into(), also: c.3, detail: "Grid".into(), right: c.1.into(), icon: "›", id, kind: PickKind::Keys });
                }
            }
        }
        for &a in top_actions {
            if let Some((id, s)) = SPECS.iter().enumerate().find(|(_, s)| s.action == a)
                && !seen_spec[id]
            {
                seen_spec[id] = true;
                out.push(PickItem { label: s.name.into(), also: s.action.also(), detail: s.group.into(), right: keys(s), icon: "›", id, kind: PickKind::Commands });
            }
        }

        // 3. Remaining keys of the active pane, then every other global command.
        for (id, c) in PANE_KEYS.iter().enumerate().filter(|(_, c)| c.0 == pane || (edits && c.0 == "Editor")) {
            if !edits && pane == "Grid" && FIRST.contains(&c.1) {
                continue;
            }
            out.push(PickItem { label: c.2.into(), also: c.3, detail: c.0.into(), right: c.1.into(), icon: "›", id, kind: PickKind::Keys });
        }
        for (id, s) in SPECS.iter().enumerate() {
            if !seen_spec[id] {
                out.push(PickItem { label: s.name.into(), also: s.action.also(), detail: s.group.into(), right: keys(s), icon: "›", id, kind: PickKind::Commands });
            }
        }
        out
    }

    fn project_items(&self) -> Vec<PickItem> {
        let mut all: Vec<String> = self.known_project().then(|| self.project.clone()).into_iter().collect();
        // Public data can be read from any project but never billed.
        let extra = self.cfg.extra_projects.iter().filter(|p| *p != "bigquery-public-data" && !self.cat.projects.contains(p));
        all.extend(self.cat.projects.iter().chain(extra).filter(|p| **p != self.project).cloned());
        all.into_iter()
            .enumerate()
            .map(|(id, p)| {
                let n = self.cat.datasets.get(&p).map(Vec::len);
                let right = if p == self.project { "current".into() } else { n.map_or(String::new(), |n| format!("{n} datasets")) };
                PickItem { also: "", label: p, right, detail: String::new(), icon: "◆", id, kind: PickKind::Projects }
            })
            .collect()
    }

    fn dataset_items(&self) -> Vec<PickItem> {
        let mut all: Vec<_> = self.cat.datasets.iter().flat_map(|(p, v)| v.iter().map(move |d| (*p != self.project, p, &d.id))).collect();
        all.sort();
        all.into_iter()
            .map(|(other, p, d)| {
                let n = self.cat.tables.get(&(p.clone(), d.clone())).map_or("dataset".into(), |t| format!("dataset · {} tables", util::count(t.len() as u64)));
                PickItem { also: "", label: if other { format!("{p}.{d}") } else { d.clone() }, detail: format!("{p}.{d}"), right: n, icon: "▸", id: 0, kind: PickKind::Datasets }
            })
            .collect()
    }

    /// Columns of every table whose schema is known, those of the current
    /// query first.
    fn field_items(&mut self) -> Vec<PickItem> {
        let scope = self.scope_tables();
        let own = &self.project;
        let mut infos: Vec<_> = self.cat.infos.values().collect();
        infos.sort_by_cached_key(|i| (!scope.contains(&i.r), std::cmp::Reverse(self.cat.usage.get(&i.r).copied().unwrap_or(0)), i.r.full()));
        infos
            .into_iter()
            .flat_map(|i| i.fields.iter().map(move |f| (i, f)))
            .take(20_000)
            .map(|(i, f)| PickItem { also: "", label: f.name.clone(), detail: if i.r.project == *own { format!("{}.{}", i.r.dataset, i.r.table) } else { i.r.full() }, right: f.type_label().to_lowercase(), icon: "│", id: 0, kind: PickKind::Fields })
            .collect()
    }

    pub(crate) fn insert_column(&mut self, r: &TableRef, name: &str) {
        let by = self.qualifier(r);
        if let Some(q) = self.q() {
            q.ed.insert_name(name, by.as_deref());
            q.popup = None;
            q.ghost = None;
        }
        self.focus = Focus::Editor;
    }

    fn tab_items(&self) -> Vec<PickItem> {
        let detail = |t: &Tab| match &t.kind {
            TabKind::Query(q) => util::one_line(q.ed.text(), 80),
            TabKind::Table(t) => t.r.full(),
            _ => String::new(),
        };
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| PickItem { also: "", label: format!("{} {}", i + 1, t.title), detail: detail(t), icon: "▪", id: i, kind: PickKind::Tabs, right: String::new() })
            .collect()
    }

    fn saved_file_items(&mut self) -> Vec<PickItem> {
        let dir = util::expand_home(&self.cfg.queries_dir);
        self.saved_files = crate::queries::list(&dir, std::mem::take(&mut self.saved_files));
        self.saved_files
            .iter()
            .enumerate()
            .map(|(id, f)| PickItem {
                also: "sql snippet file",
                label: f.rel.clone(),
                detail: f.preview.clone(),
                right: util::ago(f.modified),
                icon: "◇",
                id,
                kind: PickKind::Files,
            })
            .collect()
    }

    // ---- commands ------------------------------------------------------

    pub fn act(&mut self, a: Action) {
        use Action as A;
        if !matches!(a, A::Palette | A::Help | A::Tutorial | A::Quit | A::FocusExplorer | A::FocusEditor | A::FocusResults | A::CycleFocus | A::NextTab | A::PrevTab | A::ForceRun | A::ForceDashRefresh | A::ConfirmRemoteAi | A::SwitchAi | A::Menu) {
            self.recent_actions.retain(|&x| x != a);
            self.recent_actions.insert(0, a);
            self.recent_actions.truncate(4);
        }
        match a {
            A::Run => {
                if let Some(q) = self.q() {
                    if q.cte_override.is_some() {
                        q.cte_override = None;
                        q.dry_key = super::super::dry_key(q);
                        q.dry = Dry::Pending;
                    }
                    self.run(false);
                }
            }
            A::RunCte => self.run_cte(),
            A::ForceRun => self.run(true),
            A::Cancel => {
                let tab = self.tab().id;
                if self.ai.work.as_ref().is_some_and(|w| w.tab == tab) {
                    self.stop_ai();
                    self.toast(Tone::Info, "Draft cancelled");
                } else if !self.cancel_slice(tab) {
                    self.do_cancel();
                }
            }
            A::Quit => {
                let mut reasons = vec![];
                let dirty_files: Vec<String> = self
                    .tabs
                    .iter()
                    .filter_map(|t| match &t.kind {
                        TabKind::Query(q) if q.file_path.is_some() && q.saved_version.is_some_and(|v| v != q.ed.version) => Some(t.title.clone()),
                        _ => None,
                    })
                    .collect();
                if !dirty_files.is_empty() {
                    reasons.push(format!("Unsaved file changes in: {}", dirty_files.join(", ")));
                }
                if self.exporting.is_some() {
                    reasons.push("An export is currently writing to disk (quitting will leave a partial file).".into());
                }
                let running_q = self
                    .tabs
                    .iter()
                    .filter(|t| matches!(&t.kind, TabKind::Query(q) if matches!(q.state, RunState::Running { .. })))
                    .count();
                if running_q > 0 {
                    reasons.push(format!("{running_q} BigQuery {} still running.", if running_q == 1 { "query is" } else { "queries are" }));
                }
                if reasons.is_empty() {
                    self.quit = true;
                } else {
                    self.overlay = Some(Overlay::Confirm { title: "Quit bqx?".into(), body: reasons, yes: Action::ForceQuit });
                }
            }
            A::ForceQuit => self.quit = true,
            A::ConfirmDeleteWidget => {
                if let Some(d) = self.active_dash()
                    && !d.def.widgets.is_empty()
                {
                    let i = d.sel.min(d.def.widgets.len() - 1);
                    let title = d.def.widgets.remove(i).title;
                    d.widgets.remove(i);
                    d.sel = d.sel.min(d.def.widgets.len().saturating_sub(1));
                    self.save_active_dash();
                    self.toast(Tone::Info, format!("Removed widget \"{title}\""));
                }
            }
            A::ConfirmClearAiChat => self.clear_ai_thread(),
            A::Palette => self.omni("", false),
            A::Projects => {
                let items = self.project_items();
                self.pick(PickKind::Projects, items);
            }
            A::FindTable => self.offer(PickKind::Tables, Offer { tables: self.cat.names(&self.project, true), ..Default::default() }, ""),
            A::History => self.history_picker(""),
            A::TabList => {
                let items = self.tab_items();
                self.pick(PickKind::Tabs, items);
                let active = self.active;
                if let Some(Overlay::Picker(p)) = &mut self.overlay {
                    p.sel = active;
                }
            }
            A::NewTab => self.new_query("", None),
            A::CloseTab => self.close_tab(),
            A::ReopenTab => self.reopen(),
            A::NextTab => self.switch((self.active + 1) % self.tabs.len()),
            A::PrevTab => self.switch((self.active + self.tabs.len() - 1) % self.tabs.len()),
            A::RenameTab => {
                let t = self.tab().title.clone();
                self.prompt(PromptKind::Rename, "Rename tab", "", t);
            }
            A::Jobs => self.open_jobs(),
            A::Help => self.overlay = Some(Overlay::Help { top: 0, filter: Input::default() }),
            A::Tutorial => self.start_tutorial(),
            A::SetupWizard => self.open_setup_wizard(false),
            A::ToggleExplorer => {
                self.layout.show_explorer = !self.layout.show_explorer;
                self.store.set("explorer_pinned", if self.layout.show_explorer { "1" } else { "0" });
                if self.layout.show_explorer && self.layout.area.width < 100 {
                    self.toast(Tone::Info, "Pinned. The sidebar shows once the window is 100 columns wide");
                } else if self.layout.area.width < 100 {
                    self.toast(Tone::Info, "Not pinned. The explorer opens with Ctrl+E");
                }
                if !self.layout.show_explorer && self.focus == Focus::Explorer {
                    self.focus_main();
                }
            }
            A::FocusExplorer => {
                if self.focus == Focus::Explorer {
                    self.focus_main();
                } else {
                    self.focus = Focus::Explorer;
                    // A heading is no place to start.
                    if self.explorer.sel == 0 && matches!(self.explorer.nodes.first(), Some(Node::Group(..))) && self.explorer.nodes.len() > 1 {
                        self.explorer.sel = 1;
                        self.timers.peek_at = Some(Instant::now());
                    }
                }
            }
            A::Filters => self.filter_menu(None),
            A::Compare => self.compare(),
            A::CompareWith => self.compare_menu(),
            A::Versus => self.versus(),
            A::VerifyRefactor => self.verify_refactor(),
            A::ForceVerifyRefactor => self.launch_verify_refactor(),
            A::SchemaDiff => {
                let seed = match &self.tab().kind {
                    TabKind::Table(t) => format!("{} ", t.r.full()),
                    _ => self.table_at_cursor().map_or_else(String::new, |r| format!("{} ", r.full())),
                };
                self.prompt(
                    PromptKind::SchemaDiff,
                    "Schema diff ($0 metadata)",
                    "project.dataset.tableA  project.dataset.tableB",
                    seed,
                );
            }
            A::Cheaper => self.cheaper(),
            A::Config => self.settings(),
            A::FocusEditor => self.focus_main(),
            A::FocusResults => self.focus = Focus::Results,
            A::CycleFocus => {
                let query = self.q().is_some();
                self.layout.zoom = false;
                self.focus = match self.focus {
                    Focus::Explorer if query => Focus::Editor,
                    Focus::Editor => Focus::Results,
                    Focus::Results if self.layout.show_explorer => Focus::Explorer,
                    _ if query => Focus::Editor,
                    _ => Focus::Results,
                };
            }
            A::Zoom => self.layout.zoom = !self.layout.zoom,
            A::Format => {
                if let Some(q) = self.q() {
                    let r = q.ed.selection().unwrap_or(0..q.ed.text().len());
                    let whole = r.len() == q.ed.text().len();
                    let new = crate::sql::format::format(&q.ed.text()[r.clone()]);
                    let new = if whole { new.as_str() } else { new.trim_end() };
                    let cur = q.ed.cur;
                    if q.ed.text()[r.clone()] != *new {
                        q.ed.replace(r, new);
                        q.ed.cur = cur.min(q.ed.text().len());
                        while !q.ed.text().is_char_boundary(q.ed.cur) {
                            q.ed.cur -= 1;
                        }
                    }
                }
            }
            A::ExpandStar => self.expand_star(),
            A::Complete => self.suggest(true),
            A::Find => {
                let s = self.q().map(|q| q.ed.selected().unwrap_or(&q.ed.search).to_string()).unwrap_or_default();
                self.prompt(PromptKind::Find, "Find", "Enter: next   Shift+Enter: previous", s);
            }
            A::Replace => {
                let Some(q) = self.q() else { return };
                let s = q.ed.selected().map_or_else(|| q.ed.text()[q.ed.word_at(q.ed.cur)].to_string(), Into::into);
                self.prompt(PromptKind::Replace, "Replace all", "old => new", if s.is_empty() { s } else { format!("{s} => ") });
            }
            A::Comment => {
                if let Some(q) = self.q() {
                    q.ed.toggle_comment();
                }
            }
            A::Save => {
                if let Some(path) = self.q().and_then(|q| q.file_path.clone()) {
                    let sql = self.q().map(|q| q.ed.text().to_string()).unwrap_or_default();
                    let body = if sql.ends_with('\n') { sql } else { format!("{sql}\n") };
                    match std::fs::write(&path, body) {
                        Ok(()) => self.toast(Tone::Good, format!("Saved {}", path.display())),
                        Err(e) => self.toast(Tone::Bad, e.to_string()),
                    }
                } else if self.q().is_some() {
                    let named = self.q().is_some_and(|q| q.named);
                    let t = if named { self.tab().title.clone() } else { String::new() };
                    self.prompt(PromptKind::SaveAs, "Save query as", "Saved queries are starred in history (Ctrl+R)", t);
                }
            }
            A::SaveFile => {
                let dir = util::expand_home(&self.cfg.queries_dir);
                let title = self.tabs[self.active].title.clone();
                if let Some(q) = self.q() {
                    let def = q
                        .file_path
                        .as_ref()
                        .and_then(|p| p.strip_prefix(&dir).ok())
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|| format!("{}.sql", title.trim().replace(' ', "_")));
                    self.prompt(PromptKind::SaveFile, "Save SQL file", "Relative path inside queries_dir (subfolders allowed)", def);
                }
            }
            A::SavedFiles => {
                let items = self.saved_file_items();
                if items.is_empty() {
                    self.toast(Tone::Info, format!("No .sql files in {} yet. Save one with Space q S", self.cfg.queries_dir));
                } else {
                    self.pick(PickKind::Files, items);
                }
            }
            A::ExternalEditor => {
                if self.q().is_some() {
                    self.edit_external = true;
                } else {
                    self.toast(Tone::Info, "Switch to a query tab to edit in $EDITOR");
                }
            }
            A::SaveTable => self.save_table_dialog(),
            A::ScriptJobs => self.open_script_jobs(),
            A::ConfirmRemoteAi => {
                self.ai.confirmed_remote = self.ai_remote_key();
                if let Some(a) = self.ai.want.take() {
                    self.act(a);
                }
            }
            A::SwitchAi => self.switch_ai(),
            A::AiStepBack => self.give_step_back(),
            A::AiData => self.toggle_ai_data(),
            A::Notes | A::KeepNote => self.notes_action(a),
            A::ConfirmAiData => self.set_ai_data(true),
            A::AiProvider => self.open_ai_provider_picker(),
            A::AiDashboard => self.open_ai_dashboard(false),
            A::Dashboards => self.open_dashboards_picker(),
            A::Workspaces => self.open_workspaces(),
            A::PinToDashboard => self.pin_to_dashboard(),
            A::ForceDashRefresh => self.dash_run_confirmed(),
            // Before anything is typed, as it would be lost.
            A::Ask | A::Fix if !self.need_ai(a) => {}
            A::Ask => self.open_ai_pane(),
            A::Fix => {
                let e = self.q().and_then(|q| match (&q.state, &q.dry) {
                    (RunState::Failed(m), _) => Some(m.clone()),
                    (_, Dry::Err(m, _)) => Some(m.clone()),
                    _ => None,
                });
                match e {
                    Some(e) => {
                        let sugg = self.error_suggestions(&e);
                        let hint = if sugg.is_empty() {
                            String::new()
                        } else {
                            format!(" (Likely column match: {})", sugg.join(", "))
                        };
                        let prompt = format!("Fix this BigQuery error without changing what the query does: {e}{hint}");
                        self.ask_thread("Fix BigQuery error", &prompt);
                    }
                    None => self.toast(Tone::Info, "No error to fix"),
                }
            }
            A::AddPartitionFilter => self.add_partition_filter(),
            A::EditParams => self.open_params_overlay(None),
            A::ToggleMouse => {
                self.cfg.mouse = !self.cfg.mouse;
                let msg = if self.cfg.mouse {
                    "Mouse mode: App (clicks & wheel active)"
                } else {
                    "Mouse mode: Select text (drag to copy natively · Alt+M to restore)"
                };
                self.toast(Tone::Info, msg);
            }
            A::DashCopyMarkdown => self.dash_copy_markdown(),
            A::Explain => self.explain(),
            A::ToggleGhost => {
                let on = !self.cfg.ai.ghost;
                self.change("ai.ghost", if on { "true" } else { "false" }, if on { "AI ghost text on" } else { "AI ghost text off" });
            }
            A::ToggleVim => {
                let on = !self.cfg.vim;
                self.change("vim", if on { "true" } else { "false" }, if on { "Vim keys on" } else { "Vim keys off" });
            }
            A::Theme => {
                let items = theme::NAMES.iter().enumerate().map(|(id, n)| PickItem { also: "", label: (*n).into(), icon: "◐", id, ..Default::default() }).collect();
                self.pick(PickKind::Themes, items);
            }
            A::OpenTableAtCursor => match self.table_at_cursor() {
                Some(t) => self.open_table(t, TablePage::Schema),
                None => self.toast(Tone::Info, "No table under the cursor"),
            },
            A::Export => self.export_dialog(),
            A::Refresh => self.refresh(),
            A::LoadAll => {
                let id = self.tab().id;
                self.load_rows(id, u64::MAX);
            }
            A::CopySql => {
                if let Some(q) = self.q() {
                    util::copy(q.ed.text());
                    let (all, version) = (0..q.ed.text().len(), q.ed.version);
                    self.show(What::Text(vec![all], version));
                    self.toast(Tone::Good, "Query copied");
                }
            }
            A::CopyAs => self.open_copy_as(),
            A::FacetFilter => self.open_facet_filter(),
            A::ToggleHeatmap => {
                if let Some(g) = self.grid() {
                    let s = g.top();
                    s.heatmap = !s.heatmap;
                    let on = s.heatmap;
                    self.toast(Tone::Info, if on { "Heatmap & distribution sparklines ON" } else { "Heatmap OFF" });
                } else {
                    self.toast(Tone::Info, "Run a query first to enable Results heatmap");
                }
            }
            A::RecipeSql => {
                let base_sql = self.q().map(|q| q.sql.clone()).filter(|s| !s.trim().is_empty());
                let compiled = self.grid().and_then(|g| g.top().recipe_sql(base_sql.as_deref()));
                match compiled {
                    Some(sql) => {
                        let formatted = crate::sql::format::format(&sql);
                        self.new_query(&formatted, Some("recipe".into()));
                        self.toast(Tone::Good, "Compiled Results actions into runnable BigQuery SQL");
                    }
                    None => self.toast(Tone::Info, "Apply a filter, sort, or hide a column in Results first"),
                }
            }
            A::SavingsVault => {
                let stats = self.store.vault_stats(&self.history, &self.cat.usage);
                self.overlay = Some(Overlay::Vault(Box::new(stats)));
                if self.cfg.animations {
                    self.fx.start(What::Shimmer(0));
                }
            }
            A::CopyTsv => self.copy_rows("tsv"),
            A::CopyMarkdown => self.copy_rows("markdown"),
            A::CopyJson => self.copy_rows("json"),
            A::CopyIn => self.copy_rows("in"),
            A::Freq | A::Group | A::Describe => self.aggregate(a),
            A::Chart => self.chart(),
            A::Profile => self.layout.show_profile = Some(!self.layout.profiling),
            A::GotoColumn => {
                let Some(g) = self.grid() else { return };
                let s = g.top();
                let items = s.cols.iter().map(|c| (c.src, &s.frame.fields[c.src])).map(|(id, c)| PickItem { also: "", label: c.name.clone(), right: c.type_label(), icon: "│", id, ..Default::default() }).collect();
                self.pick(PickKind::Columns, items);
            }
            A::Browse => self.browse(),
            A::Columns => {
                self.layout.show_columns = !self.layout.show_columns;
                self.store.set("columns", if self.layout.show_columns { "1" } else { "0" });
                if self.layout.show_columns && self.layout.area.width > 0 && self.layout.area.width < 100 {
                    self.toast(Tone::Info, "Schema sidebar needs ≥ 100 columns — widen terminal to display it");
                }
            }
            A::Next => self.do_next(),
            A::WebConsole => self.open_web(),
            A::Menu => self.open_menu(None),
            A::Peek => match self.table_at_cursor() {
                Some(r) => {
                    self.fetch_table(&r, false);
                    self.overlay = Some(Overlay::Peek(r));
                }
                None => self.toast(Tone::Info, "No table under the cursor"),
            },
            A::Plan => {
                if let Some(q) = self.q() {
                    q.bottom = if q.bottom == BottomView::Plan { BottomView::Results } else { BottomView::Plan };
                    q.plan_top = 0;
                    self.focus = Focus::Results;
                }
            }
            A::OptimizePlan => self.optimize_plan(),
            A::ShowThought => {
                let tab = self.tab().id;
                if let Some(w) = self
                    .ai
                    .work
                    .as_mut()
                    .filter(|w| w.tab == tab && (!w.thinking.trim().is_empty() || !w.full_thinking.trim().is_empty()))
                {
                    w.show_thinking = !w.show_thinking;
                    return;
                }
                let found = self.q().and_then(|q| q.last_thought.clone());
                match found {
                    Some((ms, badge, text)) => {
                        let title = format!("AI Thinking · {badge} ({:.1}s)", ms as f64 / 1000.0);
                        self.overlay = Some(Overlay::Cell(Box::new(super::super::cell_view::CellView::plain(title, text, false))));
                    }
                    None => self.toast(Tone::Info, "No AI thinking trace recorded for this tab yet"),
                }
            }
        }
    }

    /// Opens whatever is in front of the user in the Google Cloud console.
    fn open_web(&mut self) {
        let project = self.project.clone();
        let node = (self.focus == Focus::Explorer).then(|| self.explorer.nodes.get(self.explorer.sel).cloned()).flatten();
        let mut copied = false;
        let browsed = self.browsed();
        let url = match (node, &self.tabs[self.active].kind) {
            (Some(Node::Table(r, ..)), _) => web::table(&project, &self.cat.concrete(&r)),
            (Some(Node::Dataset(p, d)), _) => web::table(&project, &TableRef::new(&p, &d, "")),
            (Some(Node::Project(p)), _) => web::workspace(&p),
            (_, TabKind::Table(t)) => web::table(&project, &t.r),
            (_, TabKind::Jobs(j)) => j.current().map_or_else(|| web::workspace(&project), |j| web::job(&j.id)),
            (_, TabKind::Query(q)) => match &q.job_id {
                // The job shows exactly this query only until the text changes.
                Some(j) if q.sql == q.statement_text() => web::job(j),
                _ => {
                    copied = !q.statement_text().trim().is_empty();
                    if copied {
                        util::copy(q.statement_text());
                    }
                    web::workspace(&q.project)
                }
            },
            _ => browsed.map_or_else(|| web::workspace(&project), |r| web::table(&project, &self.cat.concrete(&r))),
        };
        match web::open(&url) {
            Ok(()) if copied => self.toast(Tone::Good, "Opened the console. This query has not run, so its SQL is on your clipboard"),
            Ok(()) => self.toast(Tone::Good, "Opened in the web console"),
            Err(_) => {
                util::copy(&url);
                self.toast(Tone::Info, "No browser found, so the link was copied");
            }
        }
    }

    pub(crate) fn focus_main(&mut self) {
        self.focus = if self.q().is_some() { Focus::Editor } else { Focus::Results };
    }

    pub(crate) fn pick(&mut self, kind: PickKind, items: Vec<PickItem>) {
        self.offer(kind, Offer { items, ..Default::default() }, "");
    }

    fn offer(&mut self, kind: PickKind, offer: Offer, query: &str) {
        self.overlay = Some(Overlay::Picker(Box::new(Picker::new(kind, offer, Input::new(query), &self.history))));
    }

    pub(crate) fn prompt(&mut self, kind: PromptKind, title: &str, hint: &'static str, text: impl Into<String>) {
        self.overlay = Some(Overlay::Prompt { kind, title: title.into(), hint, input: Input::new(text) });
    }

    pub(crate) fn history_picker(&mut self, query: &str) {
        self.offer(PickKind::History, Offer { past: self.past(), ..Default::default() }, query);
    }

    fn refresh(&mut self) {
        match &self.tabs[self.active].kind {
            TabKind::Jobs(_) if self.focus == Focus::Results => return self.reload_jobs(),
            TabKind::Table(t) if self.focus == Focus::Results => {
                let (r, page) = (t.r.clone(), t.page);
                if let TabKind::Table(t) = &mut self.tab().kind {
                    t.grid = None;
                    t.error = None;
                }
                self.fetch_table(&r, true);
                self.set_page(page);
            }
            _ => {
                self.fetch_projects();
                let mut open: Vec<String> = self.explorer.open.iter().filter(|k| !k.contains('.')).cloned().collect();
                open.push(self.project.clone());
                for p in open {
                    self.explorer.loading.remove(&p);
                    self.open_project(&p, false);
                }
            }
        }
        self.toast(Tone::Info, "Refreshing");
    }

    fn expand_star(&mut self) {
        let project = self.project.clone();
        let Self { tabs, active, cat, .. } = self;
        let TabKind::Query(q) = &mut tabs[*active].kind else { return };
        match crate::sql::complete::expand_star(q.ed.text(), q.ed.toks(), q.ed.cur, q.ed.statement(), cat, &project) {
            Ok((r, s)) => q.ed.replace(r.0..r.1, &s),
            Err(missing) if missing.is_empty() => self.toast(Tone::Info, "No SELECT * here"),
            Err(missing) => {
                missing.iter().for_each(|t| self.fetch_table(t, false));
                self.toast(Tone::Info, "Loading table schema. Press F9 again");
            }
        }
    }

    pub(crate) fn derive(&mut self, f: impl Fn(&Sheet) -> Option<Sheet>) {
        if let Some(g) = self.grid()
            && let Some(s) = f(g.top())
        {
            g.sheets.push(s);
            self.focus = Focus::Results;
        }
    }

    pub(crate) fn copy_rows(&mut self, style: &'static str) {
        let Some(g) = self.grid() else { return };
        let s = g.top();
        let cols = if style == "in" { s.src().into_iter().collect() } else { s.visible_src() };
        let rows = s.targets();
        let n = rows.len();
        util::copy(&to_text(&s.frame.take(&cols, &rows), style));
        self.show(What::CopiedRows);
        let lbl = match style {
            "markdown" => "as Markdown",
            "in" => "as SQL IN (…)",
            "unnest" => "as SQL UNNEST CTE",
            "csv" => "as CSV",
            "json" => "as JSON",
            _ => "as TSV",
        };
        self.toast(Tone::Good, format!("Copied {} rows {lbl}", util::count(n as u64)));
    }

    pub(crate) fn open_copy_as(&mut self) {
        if self.grid().is_none() {
            return self.toast(Tone::Info, "Run a query first to copy results");
        }
        self.overlay = Some(Overlay::CopyAs { sel: 0 });
    }

    pub(crate) fn open_facet_filter(&mut self) {
        let Some(g) = self.grid() else {
            return self.toast(Tone::Info, "Run a query first to filter column values");
        };
        let s = g.top();
        let Some(col) = s.src() else { return };
        let st = super::super::facet::FacetState::from_sheet(s, col);
        self.overlay = Some(Overlay::Facet(Box::new(st)));
    }

    fn export_dialog(&mut self) {
        let title = self.tab().title.clone();
        let dir = self.cfg.export_dir.trim_end_matches('/').to_string();
        let Some(g) = self.grid() else { return self.toast(Tone::Info, "Run a query first, then export") };
        if g.reading() {
            return self.toast(Tone::Info, "The file is still being read");
        }
        let total = g.total;
        // Filters, sorts or hidden columns mean the user wants what they see.
        let root = g.sheets.len() == 1;
        let s = g.top();
        let changed = !s.filters.is_empty() || !s.sorts.is_empty() || !s.selected.is_empty() || s.cols.iter().any(|c| c.hidden);
        let view_rows = s.targets().len();
        let can_all = g.source.is_some();
        let stem: String = title.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let path = Input::new(format!("{dir}/{stem}-{stamp}.csv"));
        self.overlay = Some(Overlay::Export { format: 0, all: can_all && root && !changed, can_all, path, view_rows, total });
    }
}
