//! Modal overlay key handling: pickers, prompts, parameter/export/versus/scope dialogs.
use super::super::App;
use super::super::action::{Action, PANE_KEYS, SPECS};
use super::super::overlay::*;
use super::super::slice::Slice;
use super::super::state::*;
use crate::bq::types::*;
use crate::editor::vim;
use crate::export::Format;
use crate::grid::join::Role;
use crate::grid::sheet::Filter;
use crate::ui::theme;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};

impl App {
    pub(crate) fn overlay_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        if k.code == K::Char('q') && ctrl {
            self.quit = true;
            return;
        }
        if ctrl && matches!(k.code, K::Char('s' | 'd')) && matches!(&self.overlay, Some(Overlay::Picker(p)) if p.kind == PickKind::History) {
            self.whole_history();
        }
        let Some(mut o) = self.overlay.take() else { return };
        if let Overlay::Settings(d) = &mut o
            && k.code == K::Esc
        {
            if d.edit.take().is_some() {
                d.error = None;
                return self.overlay = Some(o);
            }
            if d.filtering {
                d.filtering = false;
                if !d.filter.text.is_empty() {
                    d.filter.text.clear();
                    d.filter.cur = 0;
                    d.top = 0;
                }
                return self.overlay = Some(o);
            }
            if !d.filter.text.is_empty() {
                d.filter.text.clear();
                d.filter.cur = 0;
                d.top = 0;
                return self.overlay = Some(o);
            }
        }
        if let Overlay::WidgetStudio(st) = &mut o
            && k.code == K::Esc
            && (st.editing_text || st.focus == super::super::dashboard::StudioFocus::Sql)
        {
            st.editing_text = false;
            st.focus = super::super::dashboard::StudioFocus::Controls;
            return self.overlay = Some(o);
        }
        if let Overlay::DashFilter(df) = &mut o
            && k.code == K::Esc
            && df.editing
        {
            df.editing = false;
            return self.overlay = Some(o);
        }
        if k.code == K::Char('c') && ctrl
            && let Some(sel) = o.active_input_mut().and_then(|inp| inp.selected_text())
        {
            util::copy(&sel);
            self.toast(Tone::Info, "Copied selection");
            self.overlay = Some(o);
            return;
        }
        if matches!(&o, Overlay::AiDash(_)) {
            if k.code == K::Char('c') && ctrl {
                return;
            }
            self.overlay = Some(o);
            return self.ai_dash_key(k);
        }
        if matches!(&o, Overlay::AiSetup(_)) {
            if k.code == K::Char('c') && ctrl {
                return;
            }
            self.overlay = Some(o);
            return self.ai_setup_key(k);
        }
        if let Overlay::Setup(st) = o {
            if k.code == K::Char('c') && ctrl {
                self.skip_setup(*st, false);
                return;
            }
            return self.setup_key(k, st);
        }
        if let Overlay::Help { filter, top } = &mut o
            && k.code == K::Esc
            && !filter.text.is_empty()
        {
            *filter = Input::default();
            *top = 0;
            return self.overlay = Some(o);
        }
        if let Overlay::Cell(cv) = &mut o
            && k.code == K::Esc
            && (cv.searching || !cv.filter.text.is_empty())
        {
            cv.searching = false;
            if !cv.filter.text.is_empty() {
                cv.filter = Input::default();
                cv.refilter();
            }
            return self.overlay = Some(o);
        }
        if let Overlay::Facet(st) = &mut o
            && k.code == K::Esc
            && !st.filter.text.is_empty()
        {
            st.filter = Input::default();
            st.refilter();
            return self.overlay = Some(o);
        }
        if k.code == K::Char('c') && ctrl
            && let Some(sel) = o.active_input_mut().and_then(|inp| inp.selected_text())
        {
            util::copy(&sel);
            self.toast(Tone::Info, "Copied selection");
            self.overlay = Some(o);
            return;
        }
        if k.code == K::Esc || (k.code == K::Char('c') && ctrl) {
            if let Overlay::Picker(p) = &o
                && p.kind == PickKind::Themes
            {
                self.theme = theme::Theme::named(&self.cfg.theme);
            }
            if matches!(&o, Overlay::Cell(cv) if cv.title == "Explain") {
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
                        let typed = p.input.text.clone();
                        let hit = p.current().map(|r| self.pick_item(p, r));
                        let kind = if p.kind == PickKind::Anything { hit.as_ref().map_or(p.kind, |i| i.kind) } else { p.kind };
                        let to = match &hit {
                            Some(i) if kind == PickKind::Workspaces => self.workspace_names.get(i.id).cloned(),
                            None if kind == PickKind::Workspaces => Some(super::super::workspace::clean_workspace_name(&typed)),
                            _ => None,
                        };
                        if to.is_some_and(|name| !self.may_enter(&name)) {
                            self.overlay = Some(o);
                            return;
                        }
                        if let Some(i) = hit {
                            self.picked(kind, i, alt);
                        } else if p.kind == PickKind::Workspaces && !typed.trim().is_empty() {
                            self.create_workspace(&typed);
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
                    K::Char('b') if ctrl && p.kind == PickKind::History => {
                        self.hist_bqx_only = !self.hist_bqx_only;
                        self.store.set("hist_bqx_only", if self.hist_bqx_only { "1" } else { "0" });
                        let q = p.input.text.clone();
                        return self.history_picker(&q);
                    }
                    K::Char('s') if ctrl && p.kind == PickKind::History => {
                        if let Some(Row::Past(i)) = p.current() {
                            let h = &mut self.history[i];
                            h.starred = !h.starred;
                            let _ = self.store.star(h.id, h.starred);
                        }
                    }
                    K::Char('d') if ctrl && p.kind == PickKind::Dashboards => {
                        if let Some(id) = p.current().map(|r| self.pick_item(p, r).id).filter(|&id| id != usize::MAX)
                            && let Some(d) = self.dashboards.get(id).cloned()
                        {
                            if !self.sure(&format!("delete {}", d.path.display()), format!("Ctrl+D again deletes the dashboard \"{}\" and its file", d.def.name)) {
                                self.overlay = Some(o);
                                return;
                            }
                            if let Err(e) = std::fs::remove_file(&d.path) {
                                self.toast(Tone::Bad, format!("Could not delete {}: {e}", d.path.display()));
                                self.overlay = Some(o);
                                return;
                            }
                            if let Some(ti) = self.tabs.iter().position(|t| matches!(&t.kind, TabKind::Dashboard(x) if x.path == d.path)) {
                                self.switch(ti);
                                self.close_tab();
                            }
                            p.drop_current();
                            self.toast(Tone::Info, format!("Deleted dashboard \"{}\"", d.def.name));
                        }
                    }
                    K::Char('d') if ctrl && p.kind == PickKind::Workspaces => {
                        if let Some(id) = p.current().map(|r| self.pick_item(p, r).id).filter(|&id| id != usize::MAX)
                            && let Some(name) = self.workspace_names.get(id).cloned()
                        {
                            if self.held_elsewhere(&name) || !self.sure(&format!("workspace {name}"), format!("Ctrl+D again deletes the workspace \"{name}\" with its tabs")) {
                                self.overlay = Some(o);
                                return;
                            }
                            self.delete_workspace(&name);
                            self.open_workspaces();
                            return;
                        }
                    }
                    K::Char('r') if ctrl && p.kind == PickKind::Workspaces => {
                        if let Some(id) = p.current().map(|r| self.pick_item(p, r).id).filter(|&id| id != usize::MAX)
                            && let Some(name) = self.workspace_names.get(id).cloned()
                        {
                            self.prompt_rename_workspace(name);
                            return;
                        }
                    }
                    K::Char('d') if ctrl && p.kind == PickKind::History => {
                        if let Some(Row::Past(i)) = p.current() {
                            p.drop_current();
                            let _ = self.store.delete(self.history.remove(i).id);
                            // Forgotten means that it is not predicted either.
                            self.learn_history();
                        }
                    }
                    K::Char('y') if ctrl => {
                        if let Some(i) = p.current().map(|r| self.pick_item(p, r)) {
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
                            p.refresh(&self.history);
                        }
                    }
                }
                if p.kind == PickKind::Themes
                    && let Some(i) = p.current().map(|r| self.pick_item(p, r))
                {
                    self.theme = theme::Theme::named(&i.label);
                }
            }
            Overlay::Prompt { kind, input, .. } => {
                let shift = k.modifiers.contains(M::SHIFT);
                if *kind == PromptKind::Ask {
                    let newline = (k.code == K::Enter && (shift || k.modifiers.contains(M::ALT)))
                        || (ctrl && k.code == K::Char('j'));
                    if newline {
                        input.insert_newline();
                        return self.overlay = Some(o);
                    }
                    if k.code == K::Up {
                        input.move_vert(-1, 78, shift);
                        return self.overlay = Some(o);
                    }
                    if k.code == K::Down {
                        input.move_vert(1, 78, shift);
                        return self.overlay = Some(o);
                    }
                }
                if k.code == K::Enter {
                    let text = if *kind == PromptKind::Ask { input.expanded() } else { input.text.clone() };
                    let kind = *kind;
                    return self.submit(kind, &text, shift);
                }
                let changed = if *kind == PromptKind::Ask { input.key_multiline(k) } else { input.key(k) };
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
                    if !p.is_file() || self.sure(&format!("export {}", p.display()), format!("{} exists already. Enter again replaces it", p.display())) {
                        self.export(f, all, p);
                        return;
                    }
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
            Overlay::ApproveWrite { sql, scroll, yes, .. } => {
                let max_line = sql.lines().count().saturating_sub(1);
                match k.code {
                    K::Enter => {
                        let a = *yes;
                        return self.act(a);
                    }
                    K::Char('n' | 'q') => return,
                    K::Char('y') => {
                        crate::util::copy(sql);
                        self.toast(Tone::Good, "Copied full query");
                    }
                    K::Down | K::Char('j') => *scroll = scroll.saturating_add(1).min(max_line),
                    K::Up | K::Char('k') => *scroll = scroll.saturating_sub(1),
                    K::PageDown => *scroll = scroll.saturating_add(10).min(max_line),
                    K::PageUp => *scroll = scroll.saturating_sub(10),
                    K::Home | K::Char('g') => *scroll = 0,
                    K::End | K::Char('G') => *scroll = max_line,
                    _ => {}
                }
            }
            Overlay::Settings(d) if d.edit.is_none() && !d.filtering && k.code == K::Char('q') => return,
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
            Overlay::Cell(cv) => {
                if cv.searching {
                    match k.code {
                        K::Enter => cv.searching = false,
                        K::Down => cv.step(1),
                        K::Up => cv.step(-1),
                        _ => {
                            if cv.filter.key(k) {
                                cv.refilter();
                            }
                        }
                    }
                } else {
                    match k.code {
                        K::Down | K::Char('j') => cv.step(1),
                        K::Up | K::Char('k') => cv.step(-1),
                        K::PageDown | K::Char(' ') => cv.step(15),
                        K::PageUp => cv.step(-15),
                        K::Char('g') | K::Home => {
                            cv.sel = 0;
                            cv.top = 0;
                        }
                        K::Char('G') | K::End => {
                            if cv.has_tree() {
                                cv.sel = cv.view.len().saturating_sub(1);
                            }
                        }
                        K::Char('/') if cv.has_tree() => cv.searching = true,
                        K::Char('c') if cv.has_tree() => {
                            if let Some(e) = cv.selected() {
                                let expr = e.sql_expr.clone();
                                util::copy(&expr);
                                self.toast(Tone::Good, format!("Copied SQL: {}", util::one_line(&expr, 54)));
                            }
                        }
                        K::Char('v') if cv.has_tree() => {
                            if let Some(e) = cv.selected() {
                                let val = e.raw_value.clone();
                                util::copy(&val);
                                self.toast(Tone::Good, format!("Copied value: {}", util::one_line(&val, 48)));
                            }
                        }
                        K::Char('y') => {
                            util::copy(&cv.text);
                            self.toast(Tone::Good, "Copied");
                        }
                        K::Char('q') => return,
                        K::Enter if !cv.has_tree() => return,
                        K::Enter if cv.has_tree() => {
                            if let Some(e) = cv.selected() {
                                let expr = e.sql_expr.clone();
                                util::copy(&expr);
                                self.toast(Tone::Good, format!("Copied SQL: {}", util::one_line(&expr, 54)));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Overlay::CopyAs { sel } => {
                let fmts = super::super::facet::COPY_AS_FORMATS;
                let pick = match k.code {
                    K::Down | K::Char('j') | K::Tab => {
                        *sel = (*sel + 1) % fmts.len();
                        None
                    }
                    K::Up | K::Char('k') | K::BackTab => {
                        *sel = (*sel + fmts.len() - 1) % fmts.len();
                        None
                    }
                    K::Enter => Some(fmts[*sel].0),
                    K::Char(c) if ('1'..='6').contains(&c) => Some(fmts[(c as u8 - b'1') as usize].0),
                    K::Char(c) => fmts.iter().find(|f| f.1 == c.to_ascii_lowercase()).map(|f| f.0),
                    _ => None,
                };
                if let Some(style) = pick {
                    self.copy_rows(style);
                    return;
                }
            }
            Overlay::Facet(st) => {
                let n = st.view.len();
                match k.code {
                    K::Down => {
                        if n > 0 {
                            st.sel = (st.sel + 1).min(n - 1);
                        }
                    }
                    K::Up => st.sel = st.sel.saturating_sub(1),
                    K::Char('j') if ctrl => {
                        if n > 0 {
                            st.sel = (st.sel + 1).min(n - 1);
                        }
                    }
                    K::Char('k') if ctrl => st.sel = st.sel.saturating_sub(1),
                    K::PageDown => {
                        if n > 0 {
                            st.sel = (st.sel + 12).min(n - 1);
                        }
                    }
                    K::PageUp => st.sel = st.sel.saturating_sub(12),
                    K::Char(' ') => {
                        let i = st.sel;
                        st.toggle(i);
                    }
                    K::Char('a') if ctrl => st.select_visible(true),
                    K::Char('n') if ctrl => st.select_visible(false),
                    K::Enter => {
                        let filter = st.build_filter();
                        match filter {
                            Some(f) => {
                                self.slice(super::super::slice::Slice::Filter(vec![f]));
                                return;
                            }
                            None => {
                                self.toast(Tone::Info, "Check at least one value with Space (or click)");
                            }
                        }
                    }
                    _ => {
                        if st.filter.key(k) {
                            st.refilter();
                        }
                    }
                }
            }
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
                    K::Up | K::Down | K::Left | K::Right | K::Char('j' | 'k' | 'h' | 'l') => {
                        self.overlay = Some(o);
                    }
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
            Overlay::Help { top, filter } => match k.code {
                K::Down => *top += 1,
                K::Up => *top = top.saturating_sub(1),
                K::PageDown => *top += 15,
                K::PageUp => *top = top.saturating_sub(15),
                K::F(1) => return,
                K::Enter if filter.text.is_empty() => return,
                K::Enter => {}
                K::Char('?') if filter.text.is_empty() => return,
                K::Char('q') if filter.text.is_empty() => return,
                K::Char('j') if ctrl => *top += 1,
                K::Char('k') if ctrl => *top = top.saturating_sub(1),
                _ => {
                    if filter.key(k) {
                        *top = 0;
                    }
                }
            },
            Overlay::SaveTable(_) => {
                self.overlay = Some(o);
                return self.save_table_key(k);
            }
            Overlay::ScriptJobs(_) => {
                self.overlay = Some(o);
                return self.script_jobs_key(k);
            }
            Overlay::WidgetStudio(_) => {
                self.overlay = Some(o);
                return self.studio_key(k);
            }
            Overlay::DashFilter(_) => {
                self.overlay = Some(o);
                return self.dash_filter_key(k);
            }
            Overlay::AiDash(_) => {
                self.overlay = Some(o);
                return self.ai_dash_key(k);
            }
            Overlay::AiSetup(_) => {
                self.overlay = Some(o);
                return self.ai_setup_key(k);
            }
            Overlay::Setup(_) => {}
            Overlay::Vault(v) => match k.code {
                K::Esc | K::Enter | K::Char('q') => return,
                K::Char('y') => {
                    let usd = crate::util::cost(v.saved_bytes, self.cfg.usd_per_tib);
                    let pct = if v.total_runs == 0 { 100.0 } else { v.ok_runs as f64 / v.total_runs as f64 * 100.0 };
                    let md = format!(
                        "## bqx Savings Vault\n- **Saved**: {} ({}) across {} optimization{}\n- **Writes guarded**: {}\n- **Queries run**: {} ({pct:.0}% success · {} streak)\n- **Total scanned**: {}\n",
                        crate::util::bytes(v.saved_bytes),
                        crate::util::usd(usd),
                        v.saved_events,
                        if v.saved_events == 1 { "" } else { "s" },
                        v.blocked_writes,
                        crate::util::count(v.total_runs),
                        v.zero_error_streak,
                        crate::util::bytes(v.scanned_bytes),
                    );
                    crate::util::copy(&md);
                    self.toast(Tone::Good, "Copied Savings Vault summary as Markdown");
                }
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
                if let Some(q) = self.q().filter(|_| pane == "AI chat") {
                    q.ai_thread.typing = false;
                }
                self.pane_key(k);
            }
            PickKind::Projects => self.set_project(&i.label),
            PickKind::Tabs => self.switch(i.id),
            PickKind::Compare => self.compare_with(i.id as u64),
            PickKind::Versus => self.versus_with(i.id),
            PickKind::VerifyRefactor => self.verify_refactor_with(i.id),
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
            PickKind::Files => {
                if let Some(f) = self.saved_files.get(i.id).cloned() {
                    match std::fs::read_to_string(&f.path) {
                        Ok(sql) => {
                            let title = f.rel.trim_end_matches(".sql").to_string();
                            let empty = self.q().is_some_and(|q| q.ed.text().trim().is_empty());
                            if empty && !alt {
                                if let Some(q) = self.q() {
                                    q.ed.set(&sql);
                                    q.link(f.path.clone(), sql.clone());
                                }
                                self.tab().title = title;
                            } else {
                                self.new_query(&sql, Some(title));
                                if let Some(q) = self.q() {
                                    q.link(f.path.clone(), sql.clone());
                                }
                            }
                            self.focus = Focus::Editor;
                        }
                        Err(e) => self.toast(Tone::Bad, format!("Cannot read {}: {e}", f.rel)),
                    }
                }
            }
            PickKind::Notes => self.picked_note(i.id),
            PickKind::Dashboards => {
                if i.id == usize::MAX - 1 {
                    self.open_ai_dashboard(false);
                } else if i.id == usize::MAX {
                    self.prompt(PromptKind::NewDashboard, "New mini-dashboard", "Stored as a TOML file in dashboards_dir", "");
                } else if let Some(d) = self.dashboards.get(i.id).cloned() {
                    self.open_dashboard_path(d.path);
                }
            }
            PickKind::Workspaces => {
                if i.id == usize::MAX {
                    self.new_workspace_prompt("");
                } else if let Some(name) = self.workspace_names.get(i.id).cloned() {
                    self.switch_workspace(&name);
                }
            }
            PickKind::History => {
                self.open_history(i.id, alt);
            }
        }
    }

    /// Reopens a past query ready to edit: long one-liners are laid out, and
    /// the cursor waits on the first literal, the part that usually changes.
    pub(crate) fn open_history(&mut self, i: usize, new_tab: bool) {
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

    pub(super) fn submit(&mut self, kind: PromptKind, text: &str, back: bool) {
        match kind {
            PromptKind::Filter => {
                if let Some(g) = self.grid()
                    && let Some(c) = g.top().src()
                    && let Some(f) = Filter::parse(c, text)
                {
                    if matches!(f.op, crate::grid::sheet::Op::Regex | crate::grid::sheet::Op::NotRegex)
                        && let Err(e) = crate::grid::expr::MiniRegex::compile(&f.val)
                    {
                        self.toast(Tone::Bad, format!("Invalid regex: {e}"));
                        return;
                    }
                    self.slice(Slice::Filter(vec![f]));
                }
            }
            PromptKind::ComputeCol => {
                if let Some(g) = self.grid() {
                    match g.top().add_computed_column(text) {
                        Ok(name) => self.toast(Tone::Good, format!("Added computed column '{name}'")),
                        Err(e) => self.toast(Tone::Bad, e.to_string()),
                    }
                }
            }
            PromptKind::Note => self.written(text),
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
                let r = self.save_named(&p, &s, text.trim());
                self.tab().title = text.trim().into();
                self.queue_save();
                match r {
                    Ok(()) => self.toast(Tone::Good, "Saved. Find it with Ctrl+R"),
                    Err(e) => self.toast(Tone::Bad, e.to_string()),
                }
            }
            PromptKind::SaveFile if !text.trim().is_empty() => {
                let Some(q) = self.q() else { return };
                let sql = q.ed.text().to_string();
                let dir = util::expand_home(&self.cfg.queries_dir);
                // Every session starts with a "query 1", so names meet again.
                if let Ok(path) = crate::queries::place(&dir, text.trim())
                    && path.is_file()
                    && self.q().is_none_or(|q| q.file_path.as_ref() != Some(&path))
                    && !self.sure(&format!("replace {}", path.display()), format!("{} exists already. Enter again replaces it", text.trim()))
                {
                    return self.prompt(PromptKind::SaveFile, "Save SQL file", "Relative path inside queries_dir (subfolders allowed)", text.trim().to_string());
                }
                match crate::queries::save(&dir, text.trim(), &sql) {
                    Ok(path) => {
                        let rel = path.strip_prefix(&dir).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                        let title = rel.trim_end_matches(".sql").to_string();
                        if let Some(q) = self.q() {
                            q.link(path, sql);
                        }
                        self.tab().title = title;
                        self.queue_save();
                        self.toast(Tone::Good, format!("Saved {rel} in queries_dir"));
                    }
                    Err(e) => self.toast(Tone::Bad, e.to_string()),
                }
            }
            PromptKind::NewDashboard if !text.trim().is_empty() => self.create_dashboard(text),
            PromptKind::NewWorkspace if !text.trim().is_empty() => {
                if !self.may_enter(&super::super::workspace::clean_workspace_name(text)) {
                    return self.new_workspace_prompt(text);
                }
                self.create_workspace(text);
            }
            PromptKind::RenameWorkspace if !text.trim().is_empty() => {
                if let Some(old) = self.workspace_renaming.take() {
                    self.rename_workspace(&old, text);
                }
            }
            PromptKind::SchemaDiff if !text.trim().is_empty() => {
                let parts: Vec<&str> = text.split_whitespace().filter(|s| *s != "vs" && *s != "->").collect();
                if parts.len() < 2 {
                    self.toast(Tone::Info, "Enter two table names separated by a space: tableA tableB");
                    return;
                }
                let proj = self.project.clone();
                let (Ok(ta), Ok(tb)) = (
                    crate::cli::parse_table_ref(parts[0], Some(&proj)),
                    crate::cli::parse_table_ref(parts[1], Some(&proj)),
                ) else {
                    self.toast(Tone::Bad, "Could not parse table references. Use project.dataset.table");
                    return;
                };
                let bq = self.bq.clone();
                self.toast(Tone::Info, format!("Comparing schemas of {} and {}…", ta.table, tb.table));
                self.spawn(|tx| async move {
                    let res = async {
                        let (ia, ib) = tokio::try_join!(bq.table(&ta), bq.table(&tb))?;
                        anyhow::Ok(crate::bq::schema_diff::diff_tables(&ia, &ib))
                    }
                    .await;
                    _ = tx.send(super::super::Msg::SchemaDiffDone(res));
                });
            }
            PromptKind::Ask if !text.trim().is_empty() => self.ask(text),
            _ => {}
        }
    }
}
