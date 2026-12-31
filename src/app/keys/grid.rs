//! Results grid and start-screen key handling.
use super::super::App;
use super::super::action::Action;
use super::super::overlay::*;
use super::super::slice::Slice;
use super::super::state::*;
use crate::grid::ops;
use crate::grid::sheet::{Filter, Kind, Op, Sort};
use crate::ui::fx::What;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};

impl App {
    pub(crate) fn grid_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(M::CONTROL);
        let alt = k.modifiers.contains(M::ALT);
        if ctrl && matches!(k.code, K::Char('x' | 'c')) {
            return self.act(Action::Cancel);
        }
        if k.code == K::Char('p') && self.q().is_some() {
            return self.act(Action::Plan);
        }
        if k.code == K::Char('J') && self.q().is_some() {
            return self.act(Action::ScriptJobs);
        }
        if self.grid().is_none() {
            match k.code {
                K::Char('y') => {
                    if let Some(err) = self.q().and_then(|q| match &q.state {
                        RunState::Failed(m) => Some(m.clone()),
                        _ => None,
                    }) {
                        util::copy(&err);
                        self.toast(Tone::Good, "Copied error message");
                    }
                }
                K::Char('F') => {
                    if self.q().is_some_and(|q| matches!(q.state, RunState::Failed(_))) {
                        self.act(Action::Fix);
                    }
                }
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
                K::Esc if self.layout.zoom => self.layout.zoom = false,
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
            // Terminals with the kitty protocol send Alt+Shift+S as `s` with Shift.
            K::Char(c @ ('s' | 'S')) if alt => self.slice(Slice::Sort(Sort::Toggle(c == 'S' || k.modifiers.contains(M::SHIFT)))),
            // What Option+s and Option+Shift+s type on a Mac, unless Option is set to act as Alt.
            K::Char(c @ ('ß' | 'Í')) => self.slice(Slice::Sort(Sort::Toggle(c == 'Í'))),
            K::Char(c @ ('s' | 'S')) => self.slice(Slice::Sort(Sort::Only(c == 'S'))),
            K::Char(c @ ('=' | '-')) => {
                if let Some(f) = s.cell_filter(c == '=') {
                    self.slice(Slice::Filter(vec![f]));
                }
            }
            K::Char('u') => self.grid_undo(),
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
            K::Char('H') => self.act(Action::ToggleHeatmap),
            K::Char('Q') => self.act(Action::RecipeSql),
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
                self.prompt(PromptKind::Filter, &format!("Filter {name}"), "text  =exact  !not  ~regex  !~regex  >10  null  !null", "");
            }
            K::Char('+') => {
                self.prompt(PromptKind::ComputeCol, "Add computed column", "margin = rev - cost   share = pct(orders)   len(city)", "");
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
            K::Char('W') => self.act(Action::SaveTable),
            K::Char('L') => self.act(Action::LoadAll),
            K::Char('Y') => self.act(Action::CopyAs),
            K::Char('I') => self.act(Action::FacetFilter),
            K::Enter => self.grid_enter(),
            K::Char('q') | K::Backspace => {
                if !self.grid_back() && self.grid().is_some_and(|g| g.can_undo()) {
                    self.toast(Tone::Info, "This is the first view. u takes back the last filter or sort");
                }
            }
            K::Esc => {
                if !s.selected.is_empty() || s.visual.is_some() {
                    s.selected.clear();
                    s.visual = None;
                } else if self.layout.zoom {
                    self.layout.zoom = false;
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

    /// Click on a filter chip.
    pub(crate) fn drop_filter(&mut self, i: usize) {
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
    pub(crate) fn grid_enter(&mut self) {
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
            self.overlay = Some(Overlay::Cell(Box::new(super::super::cell_view::CellView::plain(title, text, false))));
            return;
        }
        // A row of a comparison has the old value first, then the new one.
        let both = s.kind == Kind::Record && s.frame.cols.len() == 4 && s.src() == Some(1);
        let c = if both { Some(1) } else if s.kind == Kind::Record { Some(2) } else { s.src() };
        let Some(c) = c else { return };
        let title = if s.kind == Kind::Record { s.frame.text(0, r) } else { s.frame.fields[c].name.clone() };
        let is_record = s.kind != Kind::Record && s.frame.fields.get(c).is_some_and(|f| f.ty == crate::bq::types::Ty::Record);
        let raw = if s.frame.cols[c].is_null(r) { "NULL".to_string() } else { s.frame.text(c, r) };
        self.overlay = Some(Overlay::Cell(Box::new(super::super::cell_view::CellView::for_cell(title, raw, is_record))));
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
