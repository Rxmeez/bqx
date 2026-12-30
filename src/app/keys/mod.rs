//! Input handling: overlays first, then global keys, then the focused pane.
mod editor;
mod global;
mod grid;
mod overlay;

use super::overlay::Overlay;
use super::state::*;
use super::{App, Msg};
use ratatui::crossterm::event::{Event, KeyCode as K, KeyEvent, KeyEventKind, MouseEventKind};
use std::time::Instant;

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
                p.refresh(&self.history);
            }
            Some(Overlay::Prompt { kind: super::overlay::PromptKind::Ask, input, .. }) => input.paste_multiline(s),
            Some(Overlay::Prompt { input, .. } | Overlay::Export { path: input, .. }) => input.paste(s),
            Some(Overlay::Help { filter, top }) => {
                filter.paste(s);
                *top = 0;
            }
            Some(Overlay::SaveTable(st)) => st.dest.paste(s),
            Some(Overlay::Params { items, sel }) => items[*sel].1.paste(s),
            Some(Overlay::Settings(d)) => {
                if let Some(i) = &mut d.edit {
                    i.paste(s);
                }
            }
            Some(Overlay::WidgetStudio(st)) => {
                if st.focus == super::dashboard::StudioFocus::Sql {
                    st.ed.insert(s);
                } else if st.editing_text {
                    let rows = st.control_rows();
                    if rows.get(st.ctrl_sel) == Some(&"dashboard") {
                        st.new_dash_name.paste(s);
                    } else {
                        st.title.paste(s);
                    }
                }
            }
            Some(Overlay::AiDash(st)) => match st.phase {
                super::ai_dash::AiDashPhase::Prompt => {
                    st.error = None;
                    st.prompt.paste_multiline(s);
                }
                super::ai_dash::AiDashPhase::Revising => st.revise.paste_multiline(s),
                super::ai_dash::AiDashPhase::EditingWidget => {
                    if st.edit_field == 0 {
                        st.edit_title.paste(s);
                    } else {
                        st.edit_goal.paste(s);
                    }
                }
                _ => {}
            },
            Some(Overlay::AiSetup(st)) => {
                if st.editing_model {
                    st.custom_model.paste(s);
                }
            }
            Some(Overlay::DashFilter(df)) => {
                if df.editing {
                    df.custom_input.paste(s);
                } else if df.mode == super::dashboard::FilterMode::AddNew {
                    match df.new_field {
                        0 => df.new_name.paste(s),
                        2 => df.new_sql.paste(s),
                        _ => {}
                    }
                }
            }
            Some(_) => {}
            None => {
                if self.is_filtering() {
                    let clean = s.replace(['\n', '\r'], " ");
                    match (self.focus, &mut self.tabs[self.active].kind) {
                        (Focus::Explorer, _) => {
                            self.explorer.filter.push_str(&clean);
                            self.rebuild_nodes();
                        }
                        (_, TabKind::Table(t)) => t.filter.push_str(&clean),
                        (_, TabKind::Jobs(j)) => {
                            j.filter.push_str(&clean);
                            j.refilter();
                        }
                        _ => {}
                    }
                } else if let (Focus::Editor, Some(q)) = (self.focus, self.q()) {
                    q.ed.insert(s);
                    q.popup = None;
                    q.ghost = None;
                } else if let (Focus::Results, Some(q)) = (self.focus, self.q())
                    && q.bottom == BottomView::Ai
                {
                    q.ai_thread.input.paste_multiline(s);
                    q.ai_thread.typing = true;
                }
            }
        }
    }

    /// Whether plain characters are text right now rather than commands.
    pub(super) fn typing(&mut self) -> bool {
        match self.focus {
            Focus::Editor => self.q().is_some_and(|q| q.ed.vim.typing()),
            Focus::Results => {
                self.is_filtering() || self.q().is_some_and(|q| q.bottom == BottomView::Ai && q.ai_thread.typing)
            }
            _ => self.is_filtering(),
        }
    }

    /// Sends a key to the focused pane.
    pub(super) fn pane_key(&mut self, k: KeyEvent) {
        match self.focus {
            Focus::Explorer => self.explorer_key(k),
            Focus::Editor => self.editor_key(k),
            Focus::Results => match &self.tab().kind {
                TabKind::Jobs(_) => self.jobs_key(k),
                TabKind::Table(t) => {
                    if t.page == TablePage::Preview && !matches!(k.code, K::Tab | K::BackTab | K::Char('1'..='4')) {
                        self.grid_key(k)
                    } else {
                        self.table_key(k)
                    }
                }
                TabKind::Query(q) if q.bottom == BottomView::Ai => self.ai_chat_key(k),
                TabKind::Query(q) if q.bottom == BottomView::Plan => self.plan_key(k),
                TabKind::Dashboard(_) => self.dashboard_key(k),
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

    /// Past queries listed on the start screen: starred first, then newest.
    pub fn recent(&self) -> Vec<usize> {
        let mine = |s: bool| self.history.iter().enumerate().filter(move |(_, h)| h.starred == s && h.error.is_none() && h.project == self.project).map(|x| x.0);
        // One line per query; Ctrl+R has the variants.
        let mut seen = std::collections::HashSet::new();
        let mut shapes = self.shapes.borrow_mut();
        let mut fresh = |i: &usize| {
            let h = &self.history[*i];
            seen.insert(*shapes.entry(h.id).or_insert_with(|| crate::sql::shape(&h.sql)))
        };
        mine(true).take(5).chain(mine(false).take(60)).filter(|i| fresh(i)).take(12).collect()
    }
}

/// Lets the terminal thread hand events over without knowing about `Msg`.
pub fn wrap(e: Event) -> Msg {
    Msg::Input(e)
}
