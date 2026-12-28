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
                p.refresh();
            }
            Some(Overlay::Prompt { input, .. } | Overlay::Export { path: input, .. }) => input.paste(s),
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
                    st.title.paste(s);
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

    /// Sends a key to the focused pane.
    pub(super) fn pane_key(&mut self, k: KeyEvent) {
        match self.focus {
            Focus::Explorer => self.explorer_key(k),
            Focus::Editor => self.editor_key(k),
            Focus::Results => match &self.tab().kind {
                TabKind::Jobs(_) => self.jobs_key(k),
                TabKind::Table(t) => {
                    if t.page == TablePage::Preview && !matches!(k.code, K::Tab | K::BackTab | K::Char('1'..='3')) {
                        self.grid_key(k)
                    } else {
                        self.table_key(k)
                    }
                }
                TabKind::Query(q) if q.show_plan => self.plan_key(k),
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
        let mut fresh = |i: &usize| seen.insert(crate::sql::shape(&self.history[*i].sql));
        mine(true).take(5).chain(mine(false).take(60)).filter(|i| fresh(i)).take(12).collect()
    }
}

/// Lets the terminal thread hand events over without knowing about `Msg`.
pub fn wrap(e: Event) -> Msg {
    Msg::Input(e)
}
