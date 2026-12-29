//! Editor, explorer, table-view, jobs-list and query-plan key handling.
use super::super::App;
use super::super::action::Action;
use super::super::state::*;
use crate::bq::types::*;
use crate::editor::vim;
use crate::ui::fx::What;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::time::{Duration, Instant};

impl App {
    pub(super) fn insert_name(&mut self, r: &TableRef) {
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
        match self.macros.recording.take() {
            Some((name, mut keys)) => {
                // The closing `q` itself was recorded too.
                keys.pop();
                self.macros.regs.insert(name, keys);
            }
            None => self.macros.recording = Some((c, vec![])),
        }
        let on = self.macros.recording.is_some();
        for t in &mut self.tabs {
            if let TabKind::Query(q) = &mut t.kind {
                q.ed.vim.recording = on;
            }
        }
    }

    fn play(&mut self, c: char) {
        let c = if c == '@' { self.macros.last } else { c };
        let Some(keys) = self.macros.regs.get(&c).cloned() else { return self.toast(Tone::Info, format!("Nothing recorded under {c}")) };
        self.macros.last = c;
        // A macro that plays itself would never end.
        if self.macros.playing {
            return;
        }
        self.macros.playing = true;
        keys.into_iter().for_each(|k| self.key(k));
        self.macros.playing = false;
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
            by = w.eq_ignore_ascii_case("by") || (by && (t.kind == Number || [",", "asc", "desc"].iter().any(|k| w.eq_ignore_ascii_case(k))));
        }
        let to = if back { at.iter().rev().find(|p| **p < cur).or(at.last()) } else { at.iter().find(|p| **p > cur).or(at.first()) };
        if let Some(&p) = to {
            q.ed.go(p, false);
        }
    }

    pub(super) fn editor_key(&mut self, k: KeyEvent) {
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
            if self.ai.work.as_ref().is_some_and(|w| w.tab == tab && w.sql && (w.version == version || !insert)) {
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
                // In fullscreen, Esc always returns to split screen first.
                // With vim keys Esc is a reflex, so when already split it stays in the editor.
                let vim_on = q.ed.vim.on;
                if q.ghost.take().is_none() && q.ed.anchor.take().is_none() {
                    if self.layout.zoom {
                        self.layout.zoom = false;
                    } else if !vim_on {
                        self.focus = Focus::Results;
                    }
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

    pub(super) fn explorer_key(&mut self, k: KeyEvent) {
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
        self.timers.peek_at = Some(Instant::now() + Duration::from_millis(90));
    }

    pub(crate) fn explorer_open(&mut self) {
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
        } else if let Some((c, _)) = self.cat.infos.get(r).and_then(|i| super::super::next::recent(i)) {
            sql += &format!("\nWHERE {c}");
        }
        sql += "\nLIMIT 1000";
        if self.history.first().is_some_and(|h| crate::sql::writes_lower(&h.sql)) {
            sql = crate::sql::lower_keywords(&sql);
        }
        self.new_query(&sql, Some(r.table.clone()));
    }

    // ---- table tab -----------------------------------------------------

    pub(super) fn table_key(&mut self, k: KeyEvent) {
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
        let next = |d: usize| [TablePage::Schema, TablePage::Preview, TablePage::Details, TablePage::Lineage][(t.page as usize + d) % 4];
        match k.code {
            K::Tab | K::Right | K::Char('l') => {
                let p = next(1);
                self.set_page(p);
            }
            K::BackTab | K::Left | K::Char('h') => {
                let p = next(3);
                self.set_page(p);
            }
            K::Char('1') => self.set_page(TablePage::Schema),
            K::Char('2') => self.set_page(TablePage::Preview),
            K::Char('3') => self.set_page(TablePage::Details),
            K::Char('4') => self.set_page(TablePage::Lineage),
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

    pub(super) fn jobs_key(&mut self, k: KeyEvent) {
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
            self.timers.detail_at = Some(Instant::now() + Duration::from_millis(150));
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
            K::Char('s') => return self.act(Action::ScriptJobs),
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
            K::Char('o') => {
                j.bqx_only = !j.bqx_only;
                let on = j.bqx_only;
                j.refilter();
                self.store.set("jobs_bqx_only", if on { "1" } else { "0" });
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
        self.timers.detail_at = Some(Instant::now() + Duration::from_millis(150));
    }

    pub(super) fn plan_key(&mut self, k: KeyEvent) {
        let Some(q) = self.q() else { return };
        match k.code {
            K::Down | K::Char('j') => q.plan_top += 1,
            K::Up | K::Char('k') => q.plan_top = q.plan_top.saturating_sub(1),
            K::Char('O') => self.act(Action::OptimizePlan),
            K::Char('p' | 'q') | K::Esc => q.bottom = BottomView::Results,
            _ => {}
        }
    }
}
