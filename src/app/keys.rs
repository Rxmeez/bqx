//! Input handling: overlays first, then global keys, then the focused pane.
use super::action::{Action, PANE_KEYS, SPECS};
use super::overlay::*;
use super::state::*;
use super::slice::Slice;
use super::{App, Msg, web};
use crate::bq::types::*;
use crate::editor::vim;
use crate::export::{Format, to_text};
use crate::grid::join::Role;
use crate::grid::ops;
use crate::grid::sheet::{Filter, Kind, Op, Sheet};
use crate::ui::fx::What;
use crate::ui::theme;
use crate::util;
use ratatui::crossterm::event::{Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseEventKind};
use std::time::{Duration, Instant};

impl App {
    pub(super) fn input(&mut self, e: Event) {
        match e {
            Event::FocusGained => return self.focused = Some(true),
            Event::FocusLost => return self.focused = Some(false),
            // Input proves it, whatever was reported last.
            Event::Key(_) => self.focused = self.focused.map(|_| true),
            _ => {}
        }
        self.touched = Instant::now();
        // Whoever goes on working has seen enough.
        if !matches!(&e, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Up(_))) {
            self.fx.skip();
        }
        match e {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k),
            Event::Paste(s) => self.paste(&s),
            Event::Mouse(m) => self.mouse(m),
            _ => {}
        }
    }

    fn paste(&mut self, s: &str) {
        match &mut self.overlay {
            Some(Overlay::Picker(p)) => {
                p.input.paste(s);
                p.refresh();
            }
            Some(Overlay::Prompt { input, .. } | Overlay::Export { path: input, .. }) => input.paste(s),
            Some(Overlay::Params { items, sel }) => items[*sel].1.paste(s),
            Some(Overlay::Settings(d)) => {
                if let Some(i) = &mut d.edit {
                    i.paste(s);
                }
            }
            Some(_) => {}
            None => {
                if let (Focus::Editor, Some(q)) = (self.focus, self.q()) {
                    q.ed.insert(s);
                    q.popup = None;
                    q.ghost = None;
                }
            }
        }
    }

    /// Whether plain characters are text right now rather than commands.
    pub(super) fn typing(&mut self) -> bool {
        match self.focus {
            Focus::Editor => self.q().is_some_and(|q| q.ed.vim.typing()),
            _ => self.is_filtering(),
        }
    }

    pub(super) fn key(&mut self, k: KeyEvent) {
        if let Some(r) = self.recording.as_mut().filter(|_| !self.playing) {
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
        if ctrl && k.code == K::Char('w') && self.cfg.vim {
            // Vim: delete a word while typing, otherwise the window prefix.
            if self.typing() && self.focus == Focus::Editor {
                return self.editor_key(KeyEvent::new(K::Backspace, M::CONTROL));
            }
            self.prefix = Some("^w".into());
            return;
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
            K::Enter if ctrl || alt => Some(Action::Run),
            K::F(5) => Some(Action::Run),
            K::F(1) => Some(Action::Help),
            K::F(2) => Some(Action::RenameTab),
            K::F(3) => Some(Action::Jobs),
            K::F(4) => Some(Action::OpenTableAtCursor),
            K::F(6) => Some(Action::CycleFocus),
            K::F(7) => Some(Action::Zoom),
            K::F(8) => Some(Action::Format),
            K::F(9) => Some(Action::ExpandStar),
            K::PageDown if ctrl => Some(Action::NextTab),
            K::PageUp if ctrl => Some(Action::PrevTab),
            K::Tab if ctrl => Some(if shift { Action::PrevTab } else { Action::NextTab }),
            K::Char('t') if alt => Some(Action::ReopenTab),
            K::Char('f') if alt && !shift && self.focus == Focus::Editor => Some(Action::Format),
            K::Char(c @ '1'..='9') if alt => return self.switch(c as usize - '1' as usize),
            _ => None,
        };
        if let Some(a) = global {
            return self.act(a);
        }
        if self.focus != Focus::Editor && !self.is_filtering() && !ctrl && !alt {
            match k.code {
                K::Char(']') => return self.act(Action::NextTab),
                K::Char('[') => return self.act(Action::PrevTab),
                K::Char('?') => return self.act(Action::Help),
                K::Char('z') => return self.act(Action::Zoom),
                K::Tab | K::BackTab if !matches!(self.tab().kind, TabKind::Table(_)) || self.focus == Focus::Explorer => return self.act(Action::CycleFocus),
                K::Char(c @ '1'..='9') if !matches!(self.tab().kind, TabKind::Table(_)) => return self.switch(c as usize - '1' as usize),
                _ => {}
            }
        }
        self.pane_key(k);
    }

    /// Sends a key to the focused pane.
    pub(super) fn pane_key(&mut self, k: KeyEvent) {
        match self.focus {
            Focus::Explorer => self.explorer_key(k),
            Focus::Editor => self.editor_key(k),
            Focus::Results => match &self.tab().kind {
                TabKind::Jobs(_) => self.jobs_key(k),
                TabKind::Table(t) => {
                    if t.page == TablePage::Preview && !matches!(k.code, K::Tab | K::BackTab | K::Char('1'..='3')) { self.grid_key(k) } else { self.table_key(k) }
                }
                TabKind::Query(q) if q.show_plan => self.plan_key(k),
                _ => self.grid_key(k),
            },
        }
    }

    fn is_filtering(&self) -> bool {
        match (self.focus, &self.tabs[self.active].kind) {
            (Focus::Explorer, _) => self.explorer.filtering,
            (_, TabKind::Table(t)) => t.filtering,
            (_, TabKind::Jobs(j)) => j.filtering,
            _ => false,
        }
    }

    /// Second and later keys of a sequence: Space (leader), `g` or Ctrl+W.
    fn prefixed(&mut self, p: &str, k: KeyEvent) {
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
    fn go_to(&mut self, c: char) {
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
    fn ex(&mut self, s: &str) -> bool {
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
    pub(super) fn omni(&mut self, query: &str, ex: bool) {
        let mut items = vec![];
        if let Some(n) = self.next.as_ref().filter(|n| n.ready) {
            items.push(PickItem { label: n.label.clone(), detail: "suggested".into(), right: "Ctrl+N".into(), icon: "▸", kind: PickKind::Next, ..Default::default() });
        }
        items.extend(self.command_items());
        items.extend(self.tab_items().into_iter().filter(|i| i.id != self.active));
        items.extend(self.project_items());
        items.extend(self.table_items());
        items.extend(self.dataset_items());
        items.extend(self.field_items());
        items.extend(self.history_items());
        self.pick(PickKind::Anything, items);
        if let Some(Overlay::Picker(p)) = &mut self.overlay {
            p.ex = ex;
            p.input = Input::new(query);
            p.refresh();
        }
    }

    fn command_items(&self) -> Vec<PickItem> {
        let keys = |s: &super::action::Spec| match (s.key, s.leader) {
            (k, "") => k.to_string(),
            ("", l) => format!("␣{l}"),
            (k, l) => format!("{k}  ␣{l}"),
        };
        let all = SPECS.iter().enumerate().map(|(id, s)| PickItem { label: s.name.into(), also: s.action.also(), detail: s.group.into(), right: keys(s), icon: "›", id, kind: PickKind::Commands });
        // Keys of the pane in use are commands too, and win a tie.
        let edits = self.focus == Focus::Editor;
        let pane = match &self.tabs[self.active].kind {
            _ if self.focus == Focus::Explorer => "Explorer",
            TabKind::Jobs(_) => "Jobs",
            TabKind::Table(t) if t.page != TablePage::Preview => "Table",
            TabKind::Query(q) if q.grid.is_none() || q.show_plan => "",
            k if k.grid().is_some_and(|g| g.sheets.last().is_some_and(|s| s.chart.is_some())) => "Chart",
            _ => "Grid",
        };
        PANE_KEYS.iter().enumerate().filter(|(_, c)| c.0 == pane || (edits && c.0 == "Editor")).map(|(id, c)| PickItem { label: c.2.into(), also: c.3, detail: c.0.into(), right: c.1.into(), icon: "›", id, kind: PickKind::Keys }).chain(all).collect()
    }

    fn project_items(&self) -> Vec<PickItem> {
        let mut all: Vec<String> = Some(self.project.clone()).filter(|_| self.known_project()).into_iter().collect();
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

    fn table_items(&self) -> Vec<PickItem> {
        let mut all: Vec<_> = self.cat.each_listed().collect();
        all.sort_by_cached_key(|(r, _)| (std::cmp::Reverse(self.cat.usage.get(r).copied().unwrap_or(0)), r.project != self.project, r.full()));
        all.into_iter()
            .enumerate()
            .map(|(id, (r, t))| {
                // Size and freshness tell similar names apart.
                let mut right = vec![];
                if t.kind.contains("VIEW") || t.modified == 0 {
                    right.push(t.kind.to_lowercase().replace('_', " "));
                } else {
                    right.push(format!("{} rows · {}", util::short_count(t.rows as u64), util::bytes(t.bytes as u64)));
                }
                right.extend(t.partition.as_ref().map(|p| p.to_lowercase()));
                if t.modified > 0 {
                    right.push(util::ago(t.modified));
                }
                let own = r.project == self.project;
                let label = if own { format!("{}.{}", r.dataset, r.table) } else { r.full() };
                PickItem { also: "", label, detail: r.full(), right: right.join(" · "), icon: if t.kind.contains("VIEW") { "◫" } else { "▦" }, id, kind: PickKind::Tables }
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

    pub(super) fn insert_column(&mut self, r: &TableRef, name: &str) {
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

    fn history_items(&self) -> Vec<PickItem> {
        self.history
            .iter()
            .enumerate()
            .filter(|(_, h)| self.hist_all || h.project == self.project)
            .map(|(id, h)| {
                let sql = util::one_line(crate::sql::skip_comments(&h.sql), 4000);
                PickItem {
                    also: "",
                    label: h.name.as_ref().map_or_else(|| sql.clone(), |n| format!("{n} · {sql}")),
                    detail: String::new(),
                    right: util::ago(h.at),
                    icon: if h.starred { "★" } else if h.error.is_some() { "✗" } else { "·" },
                    id,
                    kind: PickKind::History,
                }
            })
            .collect()
    }

    // ---- commands ------------------------------------------------------

    pub fn act(&mut self, a: Action) {
        use Action as A;
        match a {
            A::Run => {
                if self.q().is_some() {
                    self.run(false);
                }
            }
            A::ForceRun => self.run(true),
            A::Cancel => {
                let tab = self.tab().id;
                if self.ai_work.as_ref().is_some_and(|w| w.tab == tab) {
                    self.stop_ai();
                    self.toast(Tone::Info, "Draft cancelled");
                } else if !self.cancel_slice(tab) {
                    self.do_cancel();
                }
            }
            A::Quit => self.quit = true,
            A::Palette => self.omni("", false),
            A::Projects => {
                let items = self.project_items();
                self.pick(PickKind::Projects, items);
            }
            A::FindTable => {
                let items = self.table_items();
                self.pick(PickKind::Tables, items);
            }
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
            A::Help => self.overlay = Some(Overlay::Help { top: 0 }),
            A::ToggleExplorer => {
                self.show_explorer = !self.show_explorer;
                self.store.set("explorer_pinned", if self.show_explorer { "1" } else { "0" });
                if self.show_explorer && self.area.width < 100 {
                    self.toast(Tone::Info, "Pinned. The sidebar shows once the window is 100 columns wide");
                } else if self.area.width < 100 {
                    self.toast(Tone::Info, "Not pinned. The explorer opens with Ctrl+E");
                }
                if !self.show_explorer && self.focus == Focus::Explorer {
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
                        self.peek_at = Some(Instant::now());
                    }
                }
            }
            A::Filters => self.filter_menu(None),
            A::Compare => self.compare(),
            A::CompareWith => self.compare_menu(),
            A::Versus => self.versus(),
            A::Cheaper => self.cheaper(),
            A::Config => self.settings(),
            A::FocusEditor => self.focus_main(),
            A::FocusResults => self.focus = Focus::Results,
            A::CycleFocus => {
                let query = self.q().is_some();
                self.zoom = false;
                self.focus = match self.focus {
                    Focus::Explorer if query => Focus::Editor,
                    Focus::Editor => Focus::Results,
                    Focus::Results if self.show_explorer => Focus::Explorer,
                    _ if query => Focus::Editor,
                    _ => Focus::Results,
                };
            }
            A::Zoom => self.zoom = !self.zoom,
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
                if self.q().is_some() {
                    let named = self.q().is_some_and(|q| q.named);
                    let t = if named { self.tab().title.clone() } else { String::new() };
                    self.prompt(PromptKind::SaveAs, "Save query as", "Saved queries are starred in history (Ctrl+R)", t);
                }
            }
            // Before anything is typed, as it would be lost.
            A::Ask | A::Fix if !self.need_ai(a) => {}
            A::Ask => {
                if self.q().is_none() {
                    self.new_query("", None);
                }
                self.prompt(PromptKind::Ask, "Ask", "Describe the query, or a change to this one. Runs locally", "");
            }
            A::Fix => {
                let e = self.q().and_then(|q| match &q.dry {
                    Dry::Err(m, _) => Some(m.clone()),
                    _ => None,
                });
                match e {
                    Some(e) => self.ask(&format!("Fix this error without changing what the query does: {e}")),
                    None => self.toast(Tone::Info, "No error to fix"),
                }
            }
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
            A::CopyTsv => self.copy_rows("tsv"),
            A::CopyMarkdown => self.copy_rows("markdown"),
            A::CopyJson => self.copy_rows("json"),
            A::CopyIn => self.copy_rows("in"),
            A::Freq | A::Group | A::Describe => self.aggregate(a),
            A::Chart => self.chart(),
            A::Profile => self.show_profile = Some(!self.profiling),
            A::GotoColumn => {
                let Some(g) = self.grid() else { return };
                let s = g.top();
                let items = s.cols.iter().map(|c| (c.src, &s.frame.fields[c.src])).map(|(id, c)| PickItem { also: "", label: c.name.clone(), right: c.type_label(), icon: "│", id, ..Default::default() }).collect();
                self.pick(PickKind::Columns, items);
            }
            A::Browse => self.browse(),
            A::Columns => {
                self.show_columns = !self.show_columns;
                self.store.set("columns", if self.show_columns { "1" } else { "0" });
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
                    q.show_plan = !q.show_plan;
                    q.plan_top = 0;
                    self.focus = Focus::Results;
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

    pub(super) fn focus_main(&mut self) {
        self.focus = if self.q().is_some() { Focus::Editor } else { Focus::Results };
    }

    pub(super) fn pick(&mut self, kind: PickKind, items: Vec<PickItem>) {
        self.overlay = Some(Overlay::Picker(Box::new(Picker::new(kind, items))));
    }

    fn prompt(&mut self, kind: PromptKind, title: &str, hint: &'static str, text: impl Into<String>) {
        self.overlay = Some(Overlay::Prompt { kind, title: title.into(), hint, input: Input::new(text) });
    }

    pub(super) fn history_picker(&mut self, query: &str) {
        let items = self.history_items();
        self.pick(PickKind::History, items);
        if let Some(Overlay::Picker(p)) = &mut self.overlay
            && !query.is_empty()
        {
            p.input = Input::new(query);
            p.refresh();
        }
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

    pub(super) fn derive(&mut self, f: impl Fn(&Sheet) -> Option<Sheet>) {
        if let Some(g) = self.grid()
            && let Some(s) = f(g.top())
        {
            g.sheets.push(s);
            self.focus = Focus::Results;
        }
    }

    fn copy_rows(&mut self, style: &'static str) {
        let Some(g) = self.grid() else { return };
        let s = g.top();
        let cols = if style == "in" { s.src().into_iter().collect() } else { s.visible_src() };
        let rows = s.targets();
        let n = rows.len();
        util::copy(&to_text(&s.frame.take(&cols, &rows), style));
        self.show(What::CopiedRows);
        self.toast(Tone::Good, format!("Copied {} rows", util::count(n as u64)));
    }

    fn export_dialog(&mut self) {
        let title = self.tab().title.clone();
        let dir = self.cfg.export_dir.trim_end_matches('/').to_string();
        let Some(g) = self.grid() else { return self.toast(Tone::Info, "Run a query first, then export") };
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

    // ---- overlays ------------------------------------------------------

    pub(super) fn overlay_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        if k.code == K::Char('q') && ctrl {
            self.quit = true;
            return;
        }
        let Some(mut o) = self.overlay.take() else { return };
        if let Overlay::Settings(d) = &mut o
            && k.code == K::Esc
            && d.edit.take().is_some()
        {
            d.error = None;
            return self.overlay = Some(o);
        }
        if k.code == K::Esc || (k.code == K::Char('c') && ctrl) {
            if let Overlay::Picker(p) = &o
                && p.kind == PickKind::Themes
            {
                self.theme = theme::Theme::named(&self.cfg.theme);
            }
            if matches!(&o, Overlay::Cell { title, .. } if title == "Explain") {
                self.stop_ai();
            }
            if matches!(&o, Overlay::Scope(_)) {
                let tab = self.tab().id;
                self.undrill(tab);
            }
            return;
        }
        match &mut o {
            Overlay::Picker(p) => {
                match k.code {
                    K::Down => p.step(1),
                    K::Up => p.step(-1),
                    K::Char('n' | 'j') if ctrl => p.step(1),
                    K::Char('p' | 'k') if ctrl => p.step(-1),
                    K::PageDown => p.step(p.page as isize),
                    K::PageUp => p.step(-(p.page as isize)),
                    // VS Code habits: `>` in any list finds commands.
                    K::Char('>') if p.input.text.is_empty() && p.kind != PickKind::Anything => return self.omni(">", false),
                    K::Backspace if p.input.text.is_empty() && p.kind != PickKind::Anything => return self.omni("", false),
                    K::Enter if p.ex && self.ex(&p.input.text.clone()) => return,
                    K::Enter => {
                        let alt = !(k.modifiers & (M::ALT | M::SHIFT | M::CONTROL)).is_empty();
                        let hit = p.current().cloned();
                        let kind = if p.kind == PickKind::Anything { hit.as_ref().map_or(p.kind, |i| i.kind) } else { p.kind };
                        if let Some(i) = hit {
                            self.picked(kind, i, alt);
                        }
                        return;
                    }
                    // Tab digits jump straight away.
                    K::Char(c @ '1'..='9') if p.kind == PickKind::Tabs && p.input.text.is_empty() => {
                        return self.switch(c as usize - '1' as usize);
                    }
                    K::Tab if p.kind == PickKind::History => {
                        self.hist_all = !self.hist_all;
                        let q = p.input.text.clone();
                        return self.history_picker(&q);
                    }
                    K::Char('s') if ctrl && p.kind == PickKind::History => {
                        if let Some(id) = p.current().map(|i| i.id) {
                            let h = &mut self.history[id];
                            h.starred = !h.starred;
                            let _ = self.store.star(h.id, h.starred);
                            let on = h.starred;
                            let i = p.view[p.sel];
                            p.items[i].icon = if on { "★" } else { "·" };
                        }
                    }
                    K::Char('d') if ctrl && p.kind == PickKind::History => {
                        if let Some(id) = p.current().map(|i| i.id) {
                            let _ = self.store.delete(self.history[id].id);
                            let i = p.view.remove(p.sel);
                            p.items[i].label.clear();
                            p.sel = p.sel.min(p.view.len().saturating_sub(1));
                        }
                    }
                    K::Char('y') if ctrl => {
                        if let Some(i) = p.current() {
                            let s = match i.kind {
                                PickKind::History => self.history[i.id].sql.clone(),
                                PickKind::Tables => i.detail.clone(),
                                _ => i.label.clone(),
                            };
                            util::copy(&s);
                            self.toast(Tone::Good, "Copied");
                            return;
                        }
                    }
                    _ => {
                        if p.input.key(k) {
                            p.refresh();
                        }
                    }
                }
                if p.kind == PickKind::Themes
                    && let Some(i) = p.current()
                {
                    self.theme = theme::Theme::named(&i.label);
                }
            }
            Overlay::Prompt { kind, input, .. } => {
                if k.code == K::Enter {
                    let (kind, text) = (*kind, input.text.clone());
                    return self.submit(kind, &text, k.modifiers.contains(M::SHIFT));
                }
                let changed = input.key(k);
                let text = input.text.clone();
                if changed {
                    match kind {
                        PromptKind::Find => {
                            if let Some(q) = self.q() {
                                q.ed.search = text;
                                q.ed.find(false, true);
                            }
                        }
                        PromptKind::SearchGrid => {
                            if let Some(g) = self.grid() {
                                g.top().search = text;
                                g.top().find(false, true);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Overlay::Params { items, sel } => match k.code {
                K::Enter if *sel + 1 == items.len() || ctrl => {
                    let vals: Vec<(Param, String)> = items.iter().map(|(p, i)| (p.clone(), i.text.clone())).collect();
                    if let Some(i) = vals.iter().position(|v| v.1.is_empty()) {
                        *sel = i;
                        self.toast(Tone::Info, format!("@{} needs a value", vals[i].0.name));
                    } else if let Some(i) = vals.iter().position(|(p, v)| !p.ty.accepts(v)) {
                        *sel = i;
                        self.toast(Tone::Bad, format!("@{} is {}, and {} is not", vals[i].0.name, vals[i].0.ty.sql(), util::fit(&vals[i].1, 24)));
                    } else {
                        for (p, v) in &vals {
                            self.store.set(&format!("param/{}", p.name), v);
                        }
                        if let Some(q) = self.q() {
                            for (p, v) in vals {
                                q.params.insert(p.name, (p.ty, v));
                            }
                            q.params_ok = true;
                            q.run_after_dry = true;
                            q.dry = Dry::Pending;
                        }
                        self.start_dry();
                        return;
                    }
                }
                K::Enter | K::Down | K::Tab => *sel = (*sel + 1) % items.len(),
                K::Up | K::BackTab => *sel = (*sel + items.len() - 1) % items.len(),
                K::Char('t') if ctrl => {
                    let p = &mut items[*sel].0;
                    let i = PARAM_TYPES.iter().position(|t| *t == p.ty).unwrap_or(0);
                    p.ty = PARAM_TYPES[(i + 1) % PARAM_TYPES.len()];
                }
                _ => _ = items[*sel].1.key(k),
            },
            Overlay::Export { format, all, can_all, path, .. } => match k.code {
                K::Enter => {
                    let (f, all, p) = (Format::ALL[*format], *all, util::expand_home(path.text.trim()));
                    self.export(f, all, p);
                    return;
                }
                K::Tab | K::BackTab => {
                    *format = (*format + if k.code == K::Tab { 1 } else { 2 }) % 3;
                    let stem = path.text.rsplit_once('.').map_or(path.text.as_str(), |x| x.0).to_string();
                    *path = Input::new(format!("{stem}.{}", Format::ALL[*format].ext()));
                }
                K::Up | K::Down if *can_all => *all = !*all,
                _ => _ = path.key(k),
            },
            Overlay::Confirm { yes, .. } => match k.code {
                K::Enter | K::Char('y') => {
                    let a = *yes;
                    return self.act(a);
                }
                K::Char('n' | 'q') => return,
                K::Char('c') if *yes == Action::ForceRun && self.best_saving().is_some() => return self.cheaper(),
                _ => {}
            },
            Overlay::Settings(d) if d.edit.is_none() && k.code == K::Char('q') => return,
            Overlay::Settings(d) => self.settings_key(k, d),
            Overlay::Cheaper { sel } => {
                let n = self.found().and_then(|f| f.list.as_ref()).map_or(0, |l| l.len());
                match k.code {
                    K::Down | K::Char('j') | K::Tab => *sel = (*sel + 1).min(n.saturating_sub(1)),
                    K::Up | K::Char('k') => *sel = sel.saturating_sub(1),
                    K::Char('q') => return,
                    K::Enter if n > 0 => {
                        let i = *sel;
                        return self.use_saving(i);
                    }
                    _ => {}
                }
            }
            Overlay::Cell { text, top, .. } => match k.code {
                K::Down | K::Char('j') => *top += 1,
                K::Up | K::Char('k') => *top = top.saturating_sub(1),
                K::PageDown | K::Char(' ') => *top += 15,
                K::PageUp => *top = top.saturating_sub(15),
                K::Char('g') => *top = 0,
                K::Char('y') => {
                    util::copy(text);
                    self.toast(Tone::Good, "Copied");
                }
                K::Char('q') | K::Enter => return,
                _ => {}
            },
            Overlay::Scope(s) => {
                match k.code {
                    K::Up | K::Down | K::Tab | K::Char('j' | 'k') => (s.all, s.go, s.armed) = (!s.all, false, false),
                    _ => {}
                }
                self.overlay = Some(o);
                match k.code {
                    K::Enter => self.accept_scope(),
                    K::Char('e') => self.scope_as_query(),
                    _ => {}
                }
                return;
            }
            Overlay::Versus(v) => {
                let n = v.cols.as_ref().map_or(0, |c| c.len());
                match k.code {
                    K::Down | K::Char('j') => v.sel = (v.sel + 1).min(n.saturating_sub(1)),
                    K::Up | K::Char('k') => v.sel = v.sel.saturating_sub(1),
                    K::PageDown => v.sel = (v.sel + 10).min(n.saturating_sub(1)),
                    K::PageUp => v.sel = v.sel.saturating_sub(10),
                    K::Char('g') | K::Home => v.sel = 0,
                    K::Char('G') | K::End => v.sel = n.saturating_sub(1),
                    _ => {}
                }
                let i = v.sel;
                self.overlay = Some(o);
                match k.code {
                    K::Char(' ') | K::Tab => self.versus_role(i, None),
                    K::Char('m') => self.versus_role(i, Some(Role::Match)),
                    K::Char('c') => self.versus_role(i, Some(Role::Compare)),
                    K::Char('x') => self.versus_role(i, Some(Role::Skip)),
                    K::Char('s') => self.versus_swap(),
                    K::Enter => self.versus_go(true),
                    K::Char('e') => self.versus_go(false),
                    _ => {}
                }
                return;
            }
            Overlay::Peek(r) => {
                let r = r.clone();
                match k.code {
                    K::Enter => self.open_table(r, TablePage::Schema),
                    K::Char('p') => self.open_table(r, TablePage::Preview),
                    K::Char('s') => self.select_from(&r),
                    _ => {}
                }
                return;
            }
            Overlay::Menu { items, sel, .. } => {
                let n = items.len();
                let go = match k.code {
                    K::Down | K::Char('j') if !items.iter().any(|i| i.key == 'j') => {
                        *sel = (*sel + 1) % n;
                        None
                    }
                    K::Up | K::Char('k') if !items.iter().any(|i| i.key == 'k') => {
                        *sel = (*sel + n - 1) % n;
                        None
                    }
                    K::Enter => Some(*sel),
                    K::Char(c) => match items.iter().position(|i| i.key == c) {
                        Some(i) => Some(i),
                        None => return,
                    },
                    _ => None,
                };
                if let Some(i) = go {
                    let d = items[i].what.clone();
                    return self.menu_do(d);
                }
            }
            Overlay::Help { top } => match k.code {
                K::Down | K::Char('j') => *top += 1,
                K::Up | K::Char('k') => *top = top.saturating_sub(1),
                K::PageDown | K::Char(' ') => *top += 15,
                K::PageUp => *top = top.saturating_sub(15),
                K::Char('q' | '?') | K::Enter | K::F(1) => return,
                _ => {}
            },
        }
        // A command above may have opened its own overlay; keep the newer one.
        if self.overlay.is_none() {
            self.overlay = Some(o);
        }
    }

    fn picked(&mut self, kind: PickKind, i: PickItem, alt: bool) {
        match kind {
            PickKind::Anything => {}
            PickKind::Next => self.do_next(),
            PickKind::Commands => self.act(SPECS[i.id].action),
            PickKind::Keys => {
                let (pane, label, ..) = PANE_KEYS[i.id];
                let Some((c, m)) = crate::ui::key_of(label) else { return };
                let k = KeyEvent::new(c, m);
                if pane == "Editor" {
                    // In normal mode Ctrl+D and others scroll, so vim steps aside.
                    let vim = self.q().is_some_and(|q| q.ed.vim.on);
                    let plain = label != ".";
                    if let Some(q) = self.q().filter(|_| plain) {
                        q.ed.plain_selection();
                        q.ed.vim.on = false;
                    }
                    self.editor_key(k);
                    if let Some(q) = self.q() {
                        q.ed.vim.on = vim;
                        if vim && label == "Ctrl+A" {
                            q.ed.vim.mode = vim::Mode::VisualLine;
                        }
                    }
                    return;
                }
                if self.focus != Focus::Explorer {
                    self.focus = Focus::Results;
                }
                self.pane_key(k);
            }
            PickKind::Projects => self.set_project(&i.label),
            PickKind::Tabs => self.switch(i.id),
            PickKind::Compare => self.compare_with(i.id as u64),
            PickKind::Versus => self.versus_with(i.id),
            PickKind::Themes => {
                self.theme = theme::Theme::named(&i.label);
                self.change("theme", &i.label, &format!("Theme {}", i.label));
            }
            PickKind::Columns => {
                if let Some(g) = self.grid() {
                    g.top().goto_src(i.id);
                    self.focus = Focus::Results;
                }
            }
            PickKind::Datasets => {
                if let Some((p, d)) = i.detail.rsplit_once('.') {
                    self.reveal(p, d);
                }
            }
            PickKind::Fields => {
                let Some(r) = crate::sql::scope::parse_path(&i.detail, &self.project) else { return };
                if self.scope_tables().iter().any(|t| *t == r || self.cat.concrete(t) == r) {
                    self.insert_column(&r, &i.label);
                } else {
                    self.open_table(r, TablePage::Schema);
                }
            }
            PickKind::Tables => {
                let Some(r) = crate::sql::scope::parse_path(&i.detail, &self.project) else { return };
                if alt { self.insert_name(&r) } else { self.open_table(r, TablePage::Schema) }
            }
            PickKind::History => {
                self.open_history(i.id, alt);
            }
        }
    }

    /// Reopens a past query ready to edit: long one-liners are laid out, and
    /// the cursor waits on the first literal, the part that usually changes.
    pub(super) fn open_history(&mut self, i: usize, new_tab: bool) {
        let Some(h) = self.history.get(i).cloned() else { return };
        let long = h.sql.lines().any(|l| util::width(l) > 90) && h.sql.len() < 20_000;
        let sql = if long { crate::sql::format::format(h.sql.trim()).trim_end().to_string() } else { h.sql.trim_end().to_string() };
        // An empty tab is reused; anything else is left untouched.
        let empty = self.q().is_some_and(|q| q.ed.text().trim().is_empty());
        if empty && !new_tab {
            self.q().unwrap().ed.set(&sql);
        } else {
            self.new_query(&sql, None);
        }
        let on = self.cfg.vim;
        if let Some(q) = self.q() {
            q.project = h.project.clone();
            q.named = h.name.is_some();
            let lit = q.ed.toks().iter().find(|t| matches!(t.kind, crate::sql::Kind::Str | crate::sql::Kind::Number)).map_or(0, |t| t.start);
            q.ed.go(lit, false);
            if on {
                q.ed.vim.mode = vim::Mode::Normal;
            }
        }
        if let Some(n) = h.name {
            self.tab().title = n;
        }
        self.sync_project();
        self.focus = Focus::Editor;
    }

    fn submit(&mut self, kind: PromptKind, text: &str, back: bool) {
        match kind {
            PromptKind::Filter => {
                if let Some(g) = self.grid()
                    && let Some(c) = g.top().src()
                    && let Some(f) = Filter::parse(c, text)
                {
                    self.slice(Slice::Filter(vec![f]));
                }
            }
            PromptKind::SearchGrid => {}
            PromptKind::Find => {
                if let Some(q) = self.q() {
                    q.ed.search = text.into();
                    q.ed.find(back, false);
                }
                self.act(Action::Find);
                if let Some(Overlay::Prompt { input, .. }) = &mut self.overlay {
                    *input = Input::new(text);
                }
            }
            PromptKind::Replace => match text.split_once("=>") {
                Some((a, b)) if !a.trim().is_empty() => {
                    let n = self.q().map_or(0, |q| q.ed.replace_all(a.trim(), b.trim()));
                    self.toast(if n > 0 { Tone::Good } else { Tone::Info }, format!("Replaced {n}"));
                }
                _ => self.toast(Tone::Info, "Write it as: old => new"),
            },
            PromptKind::Rename if !text.trim().is_empty() => {
                self.tab().title = text.trim().into();
                if let Some(q) = self.q() {
                    q.named = true;
                }
                self.queue_save();
            }
            PromptKind::SaveAs if !text.trim().is_empty() => {
                let Some(q) = self.q() else { return };
                q.named = true;
                let (p, s) = (q.project.clone(), q.ed.text().to_string());
                let r = self.store.save_named(&p, &s, text.trim());
                self.tab().title = text.trim().into();
                self.reload_history();
                self.queue_save();
                match r {
                    Ok(()) => self.toast(Tone::Good, "Saved. Find it with Ctrl+R"),
                    Err(e) => self.toast(Tone::Bad, e.to_string()),
                }
            }
            PromptKind::Ask if !text.trim().is_empty() => self.ask(text),
            _ => {}
        }
    }

    fn insert_name(&mut self, r: &TableRef) {
        let name = r.sql(&self.project);
        if let Some(q) = self.q() {
            q.ed.insert(&name);
            self.focus = Focus::Editor;
        } else {
            util::copy(&name);
            self.toast(Tone::Good, "Table name copied");
        }
    }

    // ---- editor --------------------------------------------------------

    fn accept_popup(&mut self) {
        let Some(q) = self.q() else { return };
        let Some(p) = q.popup.take() else { return };
        let i = &p.c.items[p.sel];
        let (text, at) = match i.insert.split_once("$0") {
            Some((a, b)) => (format!("{a}{b}"), Some(a.len())),
            None => (i.insert.clone(), None),
        };
        let again = text.ends_with('.') || i.insert.contains(".$0`");
        // Skip a `(` that is already there.
        let has_paren = text.ends_with("()") && q.ed.text()[p.c.range.1..].starts_with('(');
        let text = if has_paren { text[..text.len() - 2].to_string() } else { text };
        q.ed.replace(p.c.range.0..p.c.range.1, &text);
        if let Some(a) = at.filter(|_| !has_paren) {
            q.ed.cur = p.c.range.0 + a;
        }
        if again {
            self.suggest(true);
        }
        self.predict();
    }

    fn accept_ghost(&mut self, word: bool) {
        let Some(q) = self.q() else { return };
        let Some((g, hist)) = q.ghost.take() else { return };
        let n = if word {
            let lead = g.len() - g.trim_start().len();
            lead + g[lead..].find(char::is_whitespace).unwrap_or(g.len() - lead)
        } else {
            g.len()
        };
        q.ed.insert(&g[..n]);
        q.popup = None;
        if n < g.len() {
            q.ghost = Some((g[n..].to_string(), hist));
        }
    }

    /// `q`: stops recording a macro, or starts one under a letter.
    fn record(&mut self, c: char) {
        match self.recording.take() {
            Some((name, mut keys)) => {
                // The closing `q` itself was recorded too.
                keys.pop();
                self.macros.insert(name, keys);
            }
            None => self.recording = Some((c, vec![])),
        }
        let on = self.recording.is_some();
        for t in &mut self.tabs {
            if let TabKind::Query(q) = &mut t.kind {
                q.ed.vim.recording = on;
            }
        }
    }

    fn play(&mut self, c: char) {
        let c = if c == '@' { self.last_macro } else { c };
        let Some(keys) = self.macros.get(&c).cloned() else { return self.toast(Tone::Info, format!("Nothing recorded under {c}")) };
        self.last_macro = c;
        // A macro that plays itself would never end.
        if self.playing {
            return;
        }
        self.playing = true;
        keys.into_iter().for_each(|k| self.key(k));
        self.playing = false;
    }

    /// Moves to the next or previous literal, the values people change.
    fn next_value(&mut self, back: bool) {
        let Some(q) = self.q() else { return };
        let (a, z) = q.ed.statement();
        let cur = q.ed.cur;
        // Positions such as `group by 1, 2` are not values.
        let mut by = false;
        let mut at = vec![];
        for t in q.ed.toks().iter().filter(|t| t.start >= a && t.end <= z) {
            use crate::sql::Kind::{Number, Str};
            let w = t.text(q.ed.text());
            if t.kind == Str || (t.kind == Number && !by) {
                at.push(t.start);
            }
            by = w.eq_ignore_ascii_case("by") || (by && (t.kind == Number || ["," , "asc", "desc"].iter().any(|k| w.eq_ignore_ascii_case(k))));
        }
        let to = if back { at.iter().rev().find(|p| **p < cur).or(at.last()) } else { at.iter().find(|p| **p > cur).or(at.first()) };
        if let Some(&p) = to {
            q.ed.go(p, false);
        }
    }

    fn editor_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        let alt = k.modifiers.contains(M::ALT);
        let shift = k.modifiers.contains(M::SHIFT);
        let Some(q) = self.q() else {
            self.focus = Focus::Results;
            return;
        };
        let page = q.ed.page as isize;
        if k.code == K::Esc && q.popup.is_none() {
            let (version, insert) = (q.ed.version, q.ed.vim.on && q.ed.vim.typing());
            let tab = self.tab().id;
            if self.ai_work.as_ref().is_some_and(|w| w.tab == tab && w.sql && (w.version == version || !insert)) {
                return self.act(Action::Cancel);
            }
        }
        let Some(q) = self.q() else { return };
        if let Some(p) = &mut q.popup {
            let n = p.c.items.len();
            match k.code {
                K::Tab => return self.accept_popup(),
                K::Enter if p.touched && !ctrl => return self.accept_popup(),
                K::Down | K::Up if !shift && !alt => {
                    p.sel = if k.code == K::Down { (p.sel + 1) % n } else { (p.sel + n - 1) % n };
                    p.touched = true;
                    return;
                }
                K::Esc => {
                    q.popup = None;
                    if !q.ed.vim.on {
                        return;
                    }
                }
                _ => {}
            }
        }
        if q.ed.vim.on {
            let out = q.ed.vim_key(k);
            let (flash, version) = (q.ed.vim.flash(), q.ed.version);
            if matches!(out, vim::Out::Handled | vim::Out::Yank(_)) {
                q.popup = None;
                q.ghost = None;
                if !flash.is_empty() {
                    self.show(What::Text(flash, version));
                }
                if let vim::Out::Yank(s) = out {
                    util::copy(&s);
                }
                return;
            }
            match out {
                vim::Out::Pass | vim::Out::Handled | vim::Out::Yank(_) => {}
                vim::Out::Search => return self.act(Action::Find),
                vim::Out::Go(':') => return self.omni("", true),
                vim::Out::Go('K') => return self.act(Action::Peek),
                vim::Out::Go(c) => return self.go_to(c),
                vim::Out::Record(c) => return self.record(c),
                vim::Out::Play(c) => return self.play(c),
            }
        }
        let typing = q.ed.vim.typing();
        let v0 = q.ed.version;
        let mut retrigger = false;
        match k.code {
            K::Esc => {
                // With vim keys Esc is a reflex, so it never leaves the editor.
                if q.ghost.take().is_none() && q.ed.anchor.take().is_none() && !q.ed.vim.on {
                    self.focus = Focus::Results;
                }
                return;
            }
            K::Char(' ') if ctrl => return self.suggest(true),
            K::Char(c @ ('c' | 'x')) if ctrl && q.ed.block().is_some() => {
                q.ed.vim_key(KeyEvent::from(K::Char(if c == 'c' { 'y' } else { 'd' })));
                let s = q.ed.vim.taken().to_string();
                util::copy(&s);
                let (flash, version) = (q.ed.vim.flash(), q.ed.version);
                if !flash.is_empty() {
                    self.show(What::Text(flash, version));
                    return;
                }
            }
            K::Char('c') if ctrl => {
                let s = q.ed.selected().map_or_else(|| q.ed.text()[q.ed.line(q.ed.line_of(q.ed.cur))].to_string() + "\n", Into::into);
                util::copy(&s);
                let r = q.ed.selection().unwrap_or_else(|| q.ed.line(q.ed.line_of(q.ed.cur)));
                let version = q.ed.version;
                self.show(What::Text(vec![r], version));
                return self.toast(Tone::Info, "Copied");
            }
            K::Char('x') if ctrl => {
                let s = match q.ed.selection() {
                    Some(r) => {
                        let s = q.ed.text()[r.clone()].to_string();
                        q.ed.replace(r, "");
                        s
                    }
                    None => q.ed.cut_lines(),
                };
                util::copy(&s);
            }
            K::Char('v') if ctrl => {
                if let Ok(s) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                    q.ed.insert(&s);
                }
            }
            K::Char('a') if ctrl => q.ed.select_all(),
            K::Char('z') if ctrl && shift => q.ed.redo(),
            K::Char('z') if ctrl => q.ed.undo(),
            K::Char('y') if ctrl => q.ed.redo(),
            K::Char('d') if ctrl => q.ed.duplicate(),
            K::Char('u') if ctrl => q.ed.delete_to_start(),
            K::Char('f') if ctrl => return self.act(Action::Find),
            K::Char('h') if ctrl => return self.act(Action::Replace),
            // Ctrl+/ arrives as Ctrl+7 or Ctrl+_ in many terminals.
            K::Char('/' | '7' | '_') if ctrl => q.ed.toggle_comment(),
            K::Up if alt => q.ed.move_lines(false),
            K::Down if alt => q.ed.move_lines(true),
            K::Right if alt && q.ghost.is_some() => return self.accept_ghost(true),
            K::Right if !shift && !ctrl && !alt && q.ghost.is_some() && q.at_line_end() => return self.accept_ghost(false),
            K::Left if ctrl || alt => q.ed.go(q.ed.word_left(q.ed.cur), shift),
            K::Right if ctrl || alt => q.ed.go(q.ed.word_right(q.ed.cur), shift),
            K::Char('b') if alt => q.ed.go(q.ed.word_left(q.ed.cur), shift),
            K::Left => q.ed.left(shift),
            K::Right => q.ed.right(shift),
            K::Up => q.ed.vertical_row(-1, shift),
            K::Down => q.ed.vertical_row(1, shift),
            K::PageUp => q.ed.vertical(-page, shift),
            K::PageDown => q.ed.vertical(page, shift),
            K::Home if ctrl => q.ed.go(0, shift),
            K::End if ctrl => q.ed.go(usize::MAX, shift),
            K::Home => q.ed.home(shift),
            K::End => q.ed.end(shift),
            K::Tab if q.ghost.is_some() && typing => return self.accept_ghost(false),
            K::Tab | K::BackTab if !typing && q.ed.selection().is_none() => return self.next_value(k.code == K::BackTab),
            K::Tab if q.ed.selection().is_some() => q.ed.indent(),
            K::Tab if typing => q.ed.insert("  "),
            K::BackTab => q.ed.outdent(),
            K::Enter if typing => q.ed.newline(),
            K::Backspace if ctrl || alt => q.ed.delete_word_back(),
            K::Backspace if typing => {
                q.ed.backspace();
                retrigger = q.popup.is_some();
            }
            K::Backspace => q.ed.left(false),
            K::Delete => q.ed.delete(),
            K::Char(c) if typing && !ctrl && !alt => {
                q.ed.type_char(c);
                retrigger = c.is_alphanumeric() || matches!(c, '_' | '.' | '`' | '-') || c == ' ';
            }
            // Option+key on macOS types characters such as `#` on UK layouts.
            K::Char(c) if typing && alt && !c.is_ascii_alphanumeric() => q.ed.type_char(c),
            _ => return,
        }
        let q = self.q().expect("still a query tab");
        q.popup = None;
        if q.ed.version == v0 {
            q.ghost = None;
            return;
        }
        if retrigger {
            self.suggest(false);
        }
        self.predict();
    }

    // ---- explorer ------------------------------------------------------

    fn explorer_key(&mut self, k: KeyEvent) {
        let e = &mut self.explorer;
        let n = e.nodes.len();
        if e.filtering {
            match k.code {
                K::Esc => {
                    e.filter.clear();
                    e.filtering = false;
                    let home = e.home.take();
                    self.rebuild_nodes();
                    let e = &mut self.explorer;
                    e.sel = home.and_then(|h| e.nodes.iter().position(|n| n.same(&h))).unwrap_or(0);
                    return;
                }
                K::Enter => {
                    e.filtering = false;
                    return self.explorer_open();
                }
                K::Tab => {
                    e.filtering = false;
                    return;
                }
                K::Down | K::Up => {}
                K::Backspace => {
                    e.filter.pop();
                    e.sel = 0;
                    return self.rebuild_nodes();
                }
                K::Char(c) if !k.modifiers.contains(M::CONTROL) => {
                    e.filter.push(c);
                    e.sel = 0;
                    e.nodes.clear();
                    return self.rebuild_nodes();
                }
                _ => return,
            }
        }
        let step = |e: &mut Explorer, d: isize| e.sel = e.sel.saturating_add_signed(d).min(n.saturating_sub(1));
        let table = match e.nodes.get(e.sel) {
            Some(Node::Table(r, ..)) => Some(r.clone()),
            _ => None,
        };
        match k.code {
            K::Down | K::Char('j') => step(e, 1),
            K::Up | K::Char('k') => step(e, -1),
            K::Char('d') if k.modifiers.contains(M::CONTROL) => step(e, e.page as isize / 2),
            K::Char('u') if k.modifiers.contains(M::CONTROL) => step(e, -(e.page as isize) / 2),
            K::PageDown => step(e, e.page as isize),
            K::PageUp => step(e, -(e.page as isize)),
            K::Home | K::Char('g') => e.sel = 0,
            K::End | K::Char('G') => e.sel = n.saturating_sub(1),
            K::Char('/') => {
                e.filtering = true;
                e.home = e.nodes.get(e.sel).cloned();
                e.sel = 0;
            }
            K::Esc => {
                if e.filter.is_empty() {
                    self.focus_main();
                } else {
                    // Back to the whole tree, still on what was found.
                    match e.nodes.get(e.sel).cloned() {
                        Some(Node::Table(r, ..)) => {
                            self.reveal(&r.project, &r.dataset);
                            let e = &mut self.explorer;
                            e.sel = e.nodes.iter().rposition(|n| matches!(n, Node::Table(t, ..) if *t == r)).unwrap_or(e.sel);
                        }
                        Some(Node::Dataset(p, d)) => self.reveal(&p, &d),
                        _ => {
                            e.filter.clear();
                            self.rebuild_nodes();
                        }
                    }
                }
                return;
            }
            K::Char('q') => return self.focus_main(),
            K::Enter | K::Right | K::Char('l') => return self.explorer_open(),
            K::Left | K::Char('h') => {
                // From a child, jump to its parent; on a parent, collapse it.
                let open = match &e.nodes.get(e.sel) {
                    Some(Node::Project(p)) => e.open.contains(p),
                    Some(Node::Dataset(p, d)) => e.open.contains(&format!("{p}.{d}")),
                    _ => false,
                };
                if open {
                    return self.toggle_node(Some(false));
                }
                let depth = |n: &Node| match n {
                    Node::Group(..) => 0,
                    Node::Project(_) => 0,
                    Node::Dataset(..) => 1,
                    Node::Table(_, _, true) => 1,
                    _ => 2,
                };
                let d = e.nodes.get(e.sel).map_or(0, depth);
                if let Some(i) = (0..e.sel).rev().find(|&i| depth(&e.nodes[i]) < d) {
                    e.sel = i;
                }
            }
            K::Char('p') => {
                if let Some(r) = table {
                    return self.open_table(r, TablePage::Preview);
                }
            }
            K::Char('u') => {
                let p = match e.nodes.get(e.sel) {
                    Some(Node::Project(p) | Node::Dataset(p, _)) => p.clone(),
                    Some(Node::Table(r, ..)) => r.project.clone(),
                    _ => return,
                };
                return self.set_project(&p);
            }
            K::Char('s') => {
                if let Some(r) = table {
                    return self.select_from(&r);
                }
            }
            K::Char('t') => {
                if let Some(r) = table {
                    return self.insert_name(&r);
                }
            }
            K::Char('y') => {
                let s = match e.nodes.get(e.sel) {
                    Some(Node::Project(p)) => p.clone(),
                    Some(Node::Dataset(p, d)) => format!("{p}.{d}"),
                    Some(Node::Table(r, ..)) => r.full(),
                    _ => return,
                };
                util::copy(&s);
                return self.toast(Tone::Good, format!("Copied {s}"));
            }
            K::Char('r') => return self.act(Action::Refresh),
            _ => {}
        }
        // Peek at whatever the cursor rests on.
        self.peek_at = Some(Instant::now() + Duration::from_millis(90));
    }

    pub(super) fn explorer_open(&mut self) {
        match self.explorer.nodes.get(self.explorer.sel).cloned() {
            Some(Node::Table(r, ..)) => self.open_table(r, TablePage::Schema),
            // Its datasets have no place in a list of matches.
            Some(Node::Project(p)) if !self.explorer.filter.is_empty() => {
                self.explorer.filter.clear();
                self.explorer.open.insert(p.clone());
                self.open_project(&p, false);
                self.rebuild_nodes();
                let e = &mut self.explorer;
                e.sel = e.nodes.iter().position(|n| matches!(n, Node::Project(x) if *x == p)).unwrap_or(0);
                e.top = e.sel;
            }
            Some(_) => self.toggle_node(None),
            None => {}
        }
    }

    /// A starter query that is cheap by default: it filters on the newest
    /// partitions whenever the table is partitioned.
    pub fn select_from(&mut self, r: &TableRef) {
        let mut sql = format!("SELECT\n  *\nFROM {}", r.sql(&self.project));
        let last = self.cat.concrete(r);
        if last != *r {
            // Sharded tables: start with the newest day only.
            sql += &format!("\nWHERE _TABLE_SUFFIX = '{}'", &last.table[r.table.len() - 1..]);
        } else if let Some((c, _)) = self.cat.infos.get(r).and_then(|i| super::next::recent(i)) {
            sql += &format!("\nWHERE {c}");
        }
        sql += "\nLIMIT 1000";
        if self.history.first().is_some_and(|h| crate::sql::writes_lower(&h.sql)) {
            sql = crate::sql::lower_keywords(&sql);
        }
        self.new_query(&sql, Some(r.table.clone()));
    }

    // ---- table tab -----------------------------------------------------

    fn table_key(&mut self, k: KeyEvent) {
        let info = match &self.tabs[self.active].kind {
            TabKind::Table(t) => self.cat.infos.get(&t.r).cloned(),
            _ => None,
        };
        let TabKind::Table(t) = &mut self.tab().kind else { return };
        if t.filtering {
            match k.code {
                K::Esc => {
                    t.filter.clear();
                    t.filtering = false;
                }
                K::Enter => t.filtering = false,
                K::Backspace => _ = t.filter.pop(),
                K::Char(c) => t.filter.push(c),
                _ => {}
            }
            t.sel = 0;
            return;
        }
        let r = t.r.clone();
        let next = |d: usize| [TablePage::Schema, TablePage::Preview, TablePage::Details][(t.page as usize + d) % 3];
        match k.code {
            K::Tab | K::Right | K::Char('l') => {
                let p = next(1);
                self.set_page(p);
            }
            K::BackTab | K::Left | K::Char('h') => {
                let p = next(2);
                self.set_page(p);
            }
            K::Char('1') => self.set_page(TablePage::Schema),
            K::Char('2') => self.set_page(TablePage::Preview),
            K::Char('3') => self.set_page(TablePage::Details),
            K::Down | K::Char('j') => t.sel += 1,
            K::Up | K::Char('k') => t.sel = t.sel.saturating_sub(1),
            K::Char('d') if k.modifiers.contains(M::CONTROL) => t.sel += 10,
            K::Char('u') if k.modifiers.contains(M::CONTROL) => t.sel = t.sel.saturating_sub(10),
            K::PageDown => t.sel += 20,
            K::PageUp => t.sel = t.sel.saturating_sub(20),
            K::Home | K::Char('g') => t.sel = 0,
            K::End | K::Char('G') => t.sel = usize::MAX / 2,
            K::Char('/') => t.filtering = true,
            K::Char('s') => self.select_from(&r),
            K::Char('t') => {
                self.new_query("", None);
                self.insert_name(&r);
            }
            K::Char('y') => {
                util::copy(&r.full());
                self.toast(Tone::Good, format!("Copied {}", r.full()));
            }
            K::Char('v') => {
                if let Some(s) = info.and_then(|i| i.view_sql.clone()) {
                    self.new_query(&s, Some(format!("{} view", r.table)));
                }
            }
            K::Char('r') => self.act(Action::Refresh),
            K::Char('q') => self.close_tab(),
            K::Esc if !t.filter.is_empty() => t.filter.clear(),
            K::Esc => self.act(Action::FocusExplorer),
            _ => {}
        }
    }

    // ---- jobs tab ------------------------------------------------------

    fn jobs_key(&mut self, k: KeyEvent) {
        let TabKind::Jobs(j) = &mut self.tab().kind else { return };
        if j.filtering {
            match k.code {
                K::Esc => {
                    j.filter.clear();
                    j.filtering = false;
                }
                K::Enter => j.filtering = false,
                K::Backspace => _ = j.filter.pop(),
                K::Char(c) => j.filter.push(c),
                _ => return,
            }
            j.sel = 0;
            j.refilter();
            self.detail_at = Some(Instant::now() + Duration::from_millis(150));
            return;
        }
        let n = j.view.len();
        let job = j.current().cloned();
        let step = |j: &mut JobsTab, d: isize| {
            j.sel = j.sel.saturating_add_signed(d).min(n.saturating_sub(1));
            j.scroll = 0;
        };
        match k.code {
            K::Down | K::Char('j') => step(j, 1),
            K::Up | K::Char('k') => step(j, -1),
            K::Char('d') if k.modifiers.contains(M::CONTROL) => step(j, j.page as isize / 2),
            K::Char('u') if k.modifiers.contains(M::CONTROL) => step(j, -(j.page as isize) / 2),
            K::PageDown => step(j, j.page as isize),
            K::PageUp => step(j, -(j.page as isize)),
            K::Home | K::Char('g') => step(j, isize::MIN / 2),
            K::End | K::Char('G') => step(j, isize::MAX / 2),
            K::Char('J') => j.scroll += 3,
            K::Char('K') => j.scroll = j.scroll.saturating_sub(3),
            K::Char('/') => j.filtering = true,
            K::Char('m') => {
                j.everyone = !j.everyone;
                j.sel = 0;
                return self.reload_jobs();
            }
            K::Char('f') => {
                j.only = match j.only {
                    JobFilter::All => JobFilter::Failed,
                    JobFilter::Failed => JobFilter::Running,
                    JobFilter::Running => JobFilter::All,
                };
                j.refilter();
            }
            K::Char('b') => {
                j.internal = !j.internal;
                j.refilter();
            }
            K::Char('r') => return self.reload_jobs(),
            K::Char('q') => return self.close_tab(),
            K::Esc if !j.filter.is_empty() => {
                j.filter.clear();
                j.refilter();
            }
            K::Esc => return self.act(Action::FocusExplorer),
            K::Enter => {
                if let Some(j) = job.filter(|j| !j.sql.is_empty()) {
                    self.new_query(&j.sql, None);
                }
                return;
            }
            K::Char('y') => {
                if let Some(j) = job {
                    util::copy(&j.sql);
                    self.toast(Tone::Good, "Query copied");
                }
                return;
            }
            K::Char('i') => {
                if let Some(j) = job {
                    util::copy(&j.id.id);
                    self.toast(Tone::Good, "Job ID copied");
                }
                return;
            }
            K::Char('x') => {
                match job {
                    Some(j) if j.running() => self.send_cancel(j.id),
                    _ => self.toast(Tone::Info, "This job is not running"),
                }
                return;
            }
            _ => {}
        }
        if let TabKind::Jobs(j) = &self.tab().kind
            && j.sel + 20 >= j.view.len()
            && j.next.is_some()
        {
            self.jobs_page(true);
        }
        self.detail_at = Some(Instant::now() + Duration::from_millis(150));
    }

    fn plan_key(&mut self, k: KeyEvent) {
        let Some(q) = self.q() else { return };
        match k.code {
            K::Down | K::Char('j') => q.plan_top += 1,
            K::Up | K::Char('k') => q.plan_top = q.plan_top.saturating_sub(1),
            K::Char('p' | 'q') | K::Esc => q.show_plan = false,
            _ => {}
        }
    }

    // ---- grid ----------------------------------------------------------

    pub(super) fn grid_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        let alt = k.modifiers.contains(M::ALT);
        if ctrl && matches!(k.code, K::Char('x' | 'c')) {
            return self.act(Action::Cancel);
        }
        if k.code == K::Char('p') && self.q().is_some() {
            return self.act(Action::Plan);
        }
        if self.grid().is_none() {
            match k.code {
                K::Down | K::Char('j') => self.start_sel.1 += 1,
                K::Up | K::Char('k') => self.start_sel.1 = self.start_sel.1.saturating_sub(1),
                // The next draw clamps the row, and the column when one is empty.
                K::Right | K::Char('l') => self.start_sel.0 = true,
                K::Left | K::Char('h') => self.start_sel.0 = false,
                K::Enter if self.q().is_some_and(|q| matches!(q.state, RunState::Idle)) => {
                    let (tables, i) = self.start_sel;
                    if tables {
                        if let Some((r, _)) = self.favourites().into_iter().nth(i) {
                            self.open_table(r, TablePage::Schema);
                        }
                    } else if let Some(&i) = self.recent().get(i) {
                        self.open_history(i, false);
                    }
                }
                K::Esc | K::Char('i') | K::Enter => self.focus_main(),
                K::Char('s') => {
                    if let TabKind::Table(t) = &self.tab().kind {
                        let r = t.r.clone();
                        self.select_from(&r);
                    }
                }
                _ => {}
            }
            return;
        }
        // Going back cancels; anything else is meant for the rows to come.
        let back = matches!(k.code, K::Esc | K::Backspace | K::Char('q' | 'u')) && k.modifiers.is_empty();
        if !back && self.hold(k) {
            return;
        }
        let Some(g) = self.grid() else { return };
        let s = g.top();
        if s.chart.is_some() {
            return self.chart_key(k);
        }
        let page = s.page as isize;
        match k.code {
            K::Down | K::Char('j') => s.move_row(1),
            K::Up | K::Char('k') => s.move_row(-1),
            K::Left | K::Char('h') => s.move_col(-1),
            K::Right | K::Char('l') => s.move_col(1),
            K::Char('d') if ctrl => s.move_row(page / 2),
            K::Char('u') if ctrl => s.move_row(-page / 2),
            K::PageDown => s.move_row(page),
            K::PageUp => s.move_row(-page),
            K::Char('g') => s.move_row(isize::MIN / 2),
            K::Char('G') => s.move_row(isize::MAX / 2),
            K::Home | K::Char('0') => s.col = 0,
            K::End | K::Char('$') => s.move_col(isize::MAX / 2),
            K::Char('s') => self.slice(Slice::Sort(false, alt)),
            K::Char('S') => self.slice(Slice::Sort(true, alt)),
            K::Char(c @ ('=' | '-')) => {
                if let Some(f) = s.cell_filter(c == '=') {
                    self.slice(Slice::Filter(vec![f]));
                }
            }
            K::Char('u') => {
                self.grid_back();
            }
            K::Char('R') => self.slice(Slice::Again),
            K::Char('x') => s.hide(),
            K::Char('X') => s.unhide(),
            K::Char('P') => s.pin(),
            K::Char('_') => s.toggle_width(),
            K::Char('<') => s.resize(-3),
            K::Char('>') => s.resize(3),
            K::Char('{') => s.shift_col(-1),
            K::Char('}') => s.shift_col(1),
            K::Char('m') => s.toggle_select(),
            K::Char('V') => s.toggle_visual(),
            K::Char('w') => s.move_col(1),
            K::Char('b') => s.move_col(-1),
            K::Char('^') => s.col = 0,
            K::Char('H') => s.row = s.top,
            K::Char('M') => s.row = (s.top + s.page / 2).min(s.rows.len().saturating_sub(1)),
            K::Char('*') => {
                s.search = s.cell().unwrap_or_default();
                s.find(false, false);
            }
            K::Char('f') if ctrl => s.move_row(page),
            K::Char('a') => s.select_all(),
            K::Char(c @ ('n' | 'N')) if s.search.is_empty() && s.diff.is_some() => _ = s.next_change(c == 'N', false),
            K::Char('n') => _ = s.find(false, false),
            K::Char('N') => _ = s.find(true, false),
            K::Char('C') => self.compare(),
            K::Char('d') if s.diff.as_ref().is_some_and(|d| d.sql) => {
                self.toast(Tone::Info, "Equal rows stay in BigQuery. Remove the line \"where change != 'same'\" from the query to see them");
            }
            K::Char('d') if s.diff.is_some() => {
                let sorted = !s.sorts.is_empty();
                self.arrange(sorted, crate::grid::sheet::Sheet::toggle_same);
            }
            K::Char('(') => {
                if s.diff.is_some() {
                    self.toast(Tone::Info, "Not in a comparison. Enter shows both values");
                } else if !s.expand_struct() {
                    self.toast(Tone::Info, "Only STRUCT columns expand. Enter shows arrays and JSON");
                }
            }
            K::Char('y') => {
                if let Some(c) = s.cell() {
                    util::copy(&c);
                    self.show(What::Cell);
                    self.toast(Tone::Good, format!("Copied {}", util::one_line(&c, 40)));
                }
            }
            K::Char('o') => {
                if s.selected.is_empty() {
                    return self.toast(Tone::Info, "Select rows with V or m first");
                }
                self.derive(ops::only_selected);
            }
            K::Char('f') => {
                let name = s.src().map(|c| s.frame.fields[c].name.clone()).unwrap_or_default();
                self.prompt(PromptKind::Filter, &format!("Filter {name}"), "text   =exact   !not   >10   <=5   null   !null", "");
            }
            K::Char('/') => {
                let t = s.search.clone();
                self.prompt(PromptKind::SearchGrid, "Search rows", "Enter, then n / N for next and previous", t);
            }
            K::Char('v') => self.derive(ops::record),
            K::Char('t') => self.chart(),
            K::Char('F') => self.act(Action::Freq),
            K::Char('A') => self.act(Action::Group),
            K::Char('D') => self.act(Action::Describe),
            K::Char('i') => self.act(Action::Profile),
            K::Char('c') => self.act(Action::GotoColumn),
            K::Char('e') => self.act(Action::Export),
            K::Char('L') => self.act(Action::LoadAll),
            K::Char('Y') => self.act(Action::CopyTsv),
            K::Enter => self.grid_enter(),
            K::Char('q') | K::Backspace => _ = self.grid_back(),
            K::Esc => {
                if !s.selected.is_empty() || s.visual.is_some() {
                    s.selected.clear();
                    s.visual = None;
                } else if !self.grid_back() {
                    self.focus_main();
                }
            }
            _ => {}
        }
        if let Some(g) = self.grid() {
            g.top().extend_visual();
        }
        self.maybe_more();
    }

    /// Past queries listed on the start screen: starred first, then newest.
    pub fn recent(&self) -> Vec<usize> {
        let mine = |s: bool| self.history.iter().enumerate().filter(move |(_, h)| h.starred == s && h.error.is_none() && h.project == self.project).map(|x| x.0);
        // One line per query; Ctrl+R has the variants.
        let mut seen = std::collections::HashSet::new();
        let mut fresh = |i: &usize| seen.insert(crate::sql::shape(&self.history[*i].sql));
        mine(true).take(5).chain(mine(false).take(60)).filter(|i| fresh(i)).take(12).collect()
    }

    /// Click on a filter chip.
    pub(super) fn drop_filter(&mut self, i: usize) {
        if let Some(g) = self.grid() {
            let s = g.top();
            if i < s.filters.len() {
                let sorted = !s.sorts.is_empty();
                self.arrange(sorted, move |s| {
                    s.mark(false);
                    s.filters.remove(i);
                    s.rebuild();
                });
            }
        }
    }

    /// Drills into whatever the cursor is on.
    pub(super) fn grid_enter(&mut self) {
        if let Some(r) = self.browsed() {
            return self.open_table(r, TablePage::Schema);
        }
        let Some(g) = self.grid() else { return };
        let s = g.top();
        let Some(r) = s.cur() else { return };
        if s.chart.is_some() {
            return self.chart_enter();
        }
        let by = match &s.kind {
            Kind::Freq(c) => vec![*c],
            Kind::Group(c) => c.clone(),
            Kind::Describe => {
                let name = s.frame.text(0, r);
                self.grid_back();
                let Some(g) = self.grid() else { return };
                let s = g.top();
                if let Some(c) = s.frame.fields.iter().position(|f| f.name == name) {
                    s.goto_src(c);
                }
                return;
            }
            Kind::Data | Kind::Record => vec![],
        };
        if !by.is_empty() {
            let f = s.frame.clone();
            let picked = by.into_iter().enumerate().map(|(i, col)| {
                let null = f.cols[i].is_null(r);
                Filter { col, op: if null { Op::Null } else { Op::Eq }, val: f.text(i, r) }
            });
            let picked = picked.collect();
            return self.drill(picked);
        }
        // Both sides of a cell in a comparison.
        if let Some((a, b, by)) = s.change_here() {
            let [old, new] = s.diff.as_ref().map(|d| d.names.clone()).unwrap_or_default();
            let title = s.src().map(|c| s.name(c).to_string()).unwrap_or_default();
            let by = if by.is_empty() { by } else { format!("  ({by})") };
            let text = format!("{old}\n{}\n\n{new}{by}\n{}", pretty(a), pretty(b));
            self.overlay = Some(Overlay::Cell { title, text, sql: false, top: 0 });
            return;
        }
        // A row of a comparison has the old value first, then the new one.
        let both = s.kind == Kind::Record && s.frame.cols.len() == 4 && s.src() == Some(1);
        let c = if both { Some(1) } else if s.kind == Kind::Record { Some(2) } else { s.src() };
        let Some(c) = c else { return };
        let title = if s.kind == Kind::Record { s.frame.text(0, r) } else { s.frame.fields[c].name.clone() };
        let text = pretty(if s.frame.cols[c].is_null(r) { "NULL".to_string() } else { s.frame.text(c, r) });
        self.overlay = Some(Overlay::Cell { title, text, sql: false, top: 0 });
    }
}

/// JSON over several lines; anything else as it is.
fn pretty(text: String) -> String {
    if text.starts_with(['{', '['])
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
    {
        return serde_json::to_string_pretty(&v).unwrap_or(text);
    }
    text
}

/// Lets the terminal thread hand events over without knowing about `Msg`.
pub fn wrap(e: Event) -> Msg {
    Msg::Input(e)
}
