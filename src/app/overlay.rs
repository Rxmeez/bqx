//! Modal surfaces: pickers, prompts and dialogs.
use super::action::Action;
use crate::bq::types::{Param, TableRef, Ty};
use crate::export::Format;
use crate::util::Fuzzy;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Single-line text field.
#[derive(Clone, Default)]
pub struct Input {
    pub text: String,
    pub cur: usize,
}

impl Input {
    pub fn new(s: impl Into<String>) -> Self {
        let text = s.into();
        Self { cur: text.len(), text }
    }

    /// Returns whether the text changed. Unknown keys are ignored.
    pub fn key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let word = ctrl || k.modifiers.contains(KeyModifiers::ALT);
        let prev = |s: &str, c: usize| s[..c].char_indices().next_back().map_or(0, |x| x.0);
        let word_start = |s: &str, c: usize| {
            let t = s[..c].trim_end();
            t.rfind(|c: char| !c.is_alphanumeric() && c != '_').map_or(0, |i| i + t[i..].chars().next().unwrap().len_utf8()).min(t.len().saturating_sub(1))
        };
        match k.code {
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.cur);
                self.cur = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let a = word_start(&self.text, self.cur);
                self.text.drain(a..self.cur);
                self.cur = a;
            }
            KeyCode::Char('a') if ctrl => return self.jump(0),
            KeyCode::Char('e') if ctrl => return self.jump(self.text.len()),
            KeyCode::Char(c) if !word => {
                self.text.insert(self.cur, c);
                self.cur += c.len_utf8();
            }
            KeyCode::Backspace if self.cur > 0 => {
                let a = if word { word_start(&self.text, self.cur) } else { prev(&self.text, self.cur) };
                self.text.drain(a..self.cur);
                self.cur = a;
            }
            KeyCode::Delete if self.cur < self.text.len() => _ = self.text.remove(self.cur),
            KeyCode::Left => return self.jump(prev(&self.text, self.cur)),
            KeyCode::Right => return self.jump(self.cur + self.text[self.cur..].chars().next().map_or(0, char::len_utf8)),
            KeyCode::Home => return self.jump(0),
            KeyCode::End => return self.jump(self.text.len()),
            _ => return false,
        }
        true
    }

    fn jump(&mut self, p: usize) -> bool {
        self.cur = p;
        false
    }

    pub fn paste(&mut self, s: &str) {
        let s = s.replace(['\n', '\r'], " ");
        self.text.insert_str(self.cur, &s);
        self.cur += s.len();
    }

    pub fn paste_multiline(&mut self, s: &str) {
        let clean = s.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cur, &clean);
        self.cur += clean.len();
    }

    pub fn insert_newline(&mut self) {
        self.text.insert(self.cur, '\n');
        self.cur += 1;
    }

    /// Word-wraps `self.text` into display lines of at most `max_w` terminal columns,
    /// returning `(lines_as_byte_ranges, (caret_row, caret_col_cells))`.
    pub fn wrap_lines(&self, max_w: usize) -> (Vec<(usize, usize)>, (usize, usize)) {
        use unicode_width::UnicodeWidthChar;
        let max_w = max_w.max(4);
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut line_start = 0usize;
        let mut col = 0usize;
        let mut last_space: Option<(usize, usize)> = None; // (space_byte_idx, byte_after_space)
        let bytes = self.text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let ch = self.text[i..].chars().next().unwrap();
            let clen = ch.len_utf8();
            if ch == '\n' {
                lines.push((line_start, i));
                i += clen;
                line_start = i;
                col = 0;
                last_space = None;
                continue;
            }
            let cw = ch.width().unwrap_or(0);
            if col + cw > max_w && col > 0 {
                if let Some((sp_at, after_sp)) = last_space
                    && sp_at > line_start
                {
                    lines.push((line_start, sp_at));
                    line_start = after_sp;
                    // Recompute col from line_start..i
                    col = crate::util::width(&self.text[line_start..i]);
                    last_space = None;
                    if col + cw > max_w && col > 0 {
                        lines.push((line_start, i));
                        line_start = i;
                        col = 0;
                    }
                } else {
                    lines.push((line_start, i));
                    line_start = i;
                    col = 0;
                    last_space = None;
                }
            }
            if ch.is_whitespace() {
                last_space = Some((i, i + clen));
            }
            col += cw;
            i += clen;
        }
        lines.push((line_start, bytes.len()));

        // Locate caret (row, col) among wrapped lines.
        let mut caret = (lines.len().saturating_sub(1), 0usize);
        for (ri, &(a, b)) in lines.iter().enumerate() {
            let is_last = ri + 1 == lines.len();
            let next_start = lines.get(ri + 1).map_or(usize::MAX, |x| x.0);
            if self.cur >= a && (self.cur <= b || (!is_last && self.cur < next_start)) {
                let end = self.cur.min(b);
                caret = (ri, crate::util::width(&self.text[a..end]));
                break;
            }
        }
        (lines, caret)
    }

    /// Moves the cursor vertically by `delta` visual lines for a given wrap width.
    pub fn move_vert(&mut self, delta: isize, max_w: usize) {
        use unicode_width::UnicodeWidthChar;
        let (lines, (row, want_col)) = self.wrap_lines(max_w);
        if lines.is_empty() {
            return;
        }
        let target = row.saturating_add_signed(delta).min(lines.len() - 1);
        if target == row {
            return;
        }
        let (a, b) = lines[target];
        let mut col = 0usize;
        let mut pos = a;
        for (off, ch) in self.text[a..b].char_indices() {
            let cw = ch.width().unwrap_or(0);
            if col + cw > want_col {
                break;
            }
            col += cw;
            pos = a + off + ch.len_utf8();
        }
        self.cur = pos;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PickKind {
    /// Everything at once; each item carries its own kind.
    Anything,
    Next,
    #[default]
    Commands,
    /// A key of the pane in use, from `PANE_KEYS`.
    Keys,
    Projects,
    Tables,
    History,
    Tabs,
    /// A result to compare with, by the id of its run or tab.
    Compare,
    /// A query to compare with in BigQuery, by position in `App::versus_with`.
    Versus,
    /// A query to run alongside the current one for VerifyRefactor (cost + time + row diff).
    VerifyRefactor,
    Columns,
    Datasets,
    /// Columns of any table with a known schema.
    Fields,
    /// Saved `.sql` files from `queries_dir`.
    Files,
    /// Saved disposable mini-dashboards from `dashboards_dir`.
    Dashboards,
    Workspaces,
    Themes,
}

#[derive(Clone, Default)]
pub struct PickItem {
    /// Text that is searched and shown.
    pub label: String,
    /// Other words people search it by.
    pub also: &'static str,
    pub detail: String,
    pub right: String,
    pub icon: &'static str,
    /// Meaning depends on the picker: an index or database id.
    pub id: usize,
    pub kind: PickKind,
}

pub struct Picker {
    pub kind: PickKind,
    pub input: Input,
    pub items: Vec<PickItem>,
    pub view: Vec<usize>,
    pub sel: usize,
    pub top: usize,
    pub page: usize,
    /// Opened with `:`, so ex commands such as `42` or `wq` work.
    pub ex: bool,
    fuzzy: Fuzzy,
}

impl Picker {
    pub fn new(kind: PickKind, items: Vec<PickItem>) -> Self {
        let mut p = Self { kind, input: Input::default(), items, view: vec![], sel: 0, top: 0, page: 10, ex: false, fuzzy: Fuzzy::default() };
        p.refresh();
        p
    }
    pub fn refresh(&mut self) {
        let text = self.input.text.trim();
        // Queries are long enough for scattered letters to match nearly all of
        // them, so whole words win, newest first. Fuzzy only rescues typos.
        let hits = |items: &[PickItem], text: &str| -> Vec<usize> {
            let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
            let hit = |i: &PickItem| words.iter().all(|w| crate::util::contains_ci(&i.label, w));
            (0..items.len()).filter(|&i| items[i].kind == PickKind::History && hit(&items[i])).collect()
        };
        if self.kind == PickKind::Anything {
            let (only, rest) = match text.chars().next() {
                Some('>') => (Some(PickKind::Commands), text[1..].trim()),
                Some('@') => (Some(PickKind::Tables), text[1..].trim()),
                Some('.') => (Some(PickKind::Fields), text[1..].trim()),
                Some('#') => (Some(PickKind::History), text[1..].trim()),
                Some('/') => (Some(PickKind::Files), text[1..].trim()),
                _ => (None, text),
            };
            let pool: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].kind != PickKind::History && only.is_none_or(|k| self.items[i].kind == k || (k == PickKind::Tables && self.items[i].kind == PickKind::Datasets) || (k == PickKind::Commands && self.items[i].kind == PickKind::Keys))).collect();
            self.view = self.fuzzy.rank(rest, pool.iter().map(|&i| self.items[i].label.as_str())).into_iter().map(|n| pool[n]).collect();
            if rest.len() > 2 {
                // Commands by another name, as in "download" for export.
                let words: Vec<String> = rest.to_lowercase().split_whitespace().map(Into::into).collect();
                let known = |i: &PickItem| !i.also.is_empty() && words.iter().all(|w| i.also.split(' ').any(|a| a.starts_with(w.as_str())) || crate::util::contains_ci(&i.label, w));
                let more: Vec<usize> = pool.iter().copied().filter(|&i| known(&self.items[i])).collect();
                self.view.retain(|i| !more.contains(i));
                self.view.splice(0..0, more);
            }
            if only.is_none_or(|k| k == PickKind::History) && (only.is_some() || rest.len() > 1) {
                self.view.extend(hits(&self.items, rest));
            }
        } else {
            self.view = if self.kind == PickKind::History { hits(&self.items, text) } else { vec![] };
            if self.view.is_empty() {
                self.view = self.fuzzy.rank(text, self.items.iter().map(|i| i.label.as_str()));
            }
        }
        self.gather();
        self.sel = 0;
        self.top = 0;
    }

    /// Moves variants of one query next to its newest version. Only the top
    /// of the list, which is all anyone reads.
    fn gather(&mut self) {
        let from = self.view.iter().position(|&i| self.items[i].kind == PickKind::History).unwrap_or(self.view.len());
        let to = self.view.len().min(from + 300);
        let mut first: std::collections::HashMap<u64, usize> = Default::default();
        let mut keyed: Vec<(usize, usize)> = self.view[from..to]
            .iter()
            .enumerate()
            .map(|(n, &i)| (*first.entry(crate::sql::shape(&self.items[i].label)).or_insert(n), i))
            .collect();
        keyed.sort_by_key(|k| k.0);
        self.view.splice(from..to, keyed.into_iter().map(|k| k.1));
    }
    pub fn current(&self) -> Option<&PickItem> {
        self.view.get(self.sel).map(|&i| &self.items[i])
    }
    pub fn step(&mut self, d: isize) {
        let n = self.view.len();
        if n == 0 {
            return;
        }
        self.sel = match d {
            1 if self.sel + 1 == n => 0,
            -1 if self.sel == 0 => n - 1,
            _ => self.sel.saturating_add_signed(d).min(n - 1),
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Filter,
    ComputeCol,
    SearchGrid,
    Find,
    Replace,
    Rename,
    SaveAs,
    SaveFile,
    NewDashboard,
    NewWorkspace,
    RenameWorkspace,
    SchemaDiff,
    Ask,
}

pub enum Overlay {
    Picker(Box<Picker>),
    Prompt { kind: PromptKind, title: String, hint: &'static str, input: Input },
    Params { items: Vec<(Param, Input)>, sel: usize },
    Export { format: usize, all: bool, can_all: bool, path: Input, view_rows: usize, total: u64 },
    Confirm { title: String, body: Vec<String>, yes: Action },
    Cell(Box<super::cell_view::CellView>),
    /// Copy results grid as Markdown, SQL IN, UNNEST CTE, CSV, JSON, or TSV.
    CopyAs { sel: usize },
    /// Checkbox facet filter on the active column.
    Facet(Box<super::facet::FacetState>),
    Help { top: usize, filter: Input },
    /// A table's columns, shown over the query.
    Peek(TableRef),
    /// Work on every row in BigQuery, or on the loaded ones.
    Scope(Box<super::slice::Scope>),
    /// Every setting, with the one being changed.
    Settings(super::settings::Dialog),
    /// Proven ways to make the query cheaper.
    Cheaper { sel: usize },
    /// What to match and what to compare in two queries.
    Versus(Box<super::versus::Versus>),
    /// Actions for the thing under the cursor.
    Menu { x: u16, y: u16, items: Vec<MenuItem>, sel: usize },
    /// Save results or slice to a BigQuery destination table.
    SaveTable(Box<super::materialize::SaveTable>),
    /// Browse child jobs of a multi-statement BigQuery script.
    ScriptJobs(Box<super::script::ScriptJobs>),
    /// Interactive preview studio for creating/editing a dashboard widget.
    WidgetStudio(Box<super::dashboard::WidgetStudio>),
    /// Shared filter editor (date range and `@param` dropdowns) for a dashboard.
    DashFilter(Box<super::dashboard::DashFilterOverlay>),
    /// AI Mini-Dashboard Builder with editable Blueprint Preview.
    AiDash(Box<super::ai_dash::AiDashState>),
    /// Two-pane AI Connection Studio (No AI, providers with logos, model & effort).
    AiSetup(Box<super::ai_dash::AiSetupState>),
}

pub struct MenuItem {
    pub label: String,
    pub key: char,
    pub what: MenuDo,
}

#[derive(Clone, Debug)]
pub enum MenuDo {
    Act(Action),
    /// Pressed in the focused pane.
    Key(char),
    /// Removes a filter of the grid.
    Drop(usize),
    /// Tab context menu actions.
    DuplicateTab(usize),
    CloseTab(usize),
    CloseOtherTabs(usize),
    /// Copies arbitrary text to the clipboard.
    CopyStr(String),
}

pub const PARAM_TYPES: &[Ty] = &[Ty::String, Ty::Int, Ty::Float, Ty::Bool, Ty::Date, Ty::Datetime, Ty::Timestamp, Ty::Time, Ty::Numeric, Ty::Bytes];

impl Overlay {
    pub fn formats() -> [Format; 3] {
        Format::ALL
    }
}
