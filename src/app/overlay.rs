//! Modal surfaces: pickers, prompts and dialogs.
use super::action::Action;
use crate::bq::types::{Param, TableRef, Ty};
use crate::catalog::Names;
use crate::export::Format;
use crate::store::HistoryItem;
use crate::util::Fuzzy;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A collapsed large paste (e.g. `[[ query1 ]]` or `[[ paste1 ]]`) attached to an `Input`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteAttachment {
    pub token: String,
    pub content: String,
    pub is_sql: bool,
    pub lines: usize,
}

/// Text field (single-line by default, with word-wrapped multi-line, text
/// selection, clipboard shortcuts, and collapsed paste-attachment support).
#[derive(Clone, Debug, Default)]
pub struct Input {
    pub text: String,
    pub cur: usize,
    /// Selection anchor byte offset (`Some(pos)` when a range between `pos` and `cur` is selected).
    pub anchor: Option<usize>,
    pub pastes: Vec<PasteAttachment>,
}

/// Strips leading `-- ...` line comments and `/* ... */` block comments so SQL
/// detection works even when a pasted query begins with comments.
fn strip_leading_sql_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            match rest.find('\n') {
                Some(nl) => s = &rest[nl + 1..],
                None => return "",
            }
        } else if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => s = &rest[end + 2..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

/// Heuristic: true when pasted text looks like a real SQL query or statement
/// (avoiding false positives on plain English sentences like "create a chart…").
pub fn looks_like_sql(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let body = strip_leading_sql_comments(trimmed);
    if body.is_empty() {
        return false;
    }
    let toks: Vec<crate::sql::Token> = crate::sql::lex(body)
        .into_iter()
        .filter(|t| t.kind != crate::sql::Kind::Comment)
        .collect();
    if toks.len() < 3 {
        return false;
    }
    let word = |i: usize| toks.get(i).map(|t| t.text(body)).unwrap_or("");
    let is = |i: usize, kw: &str| word(i).eq_ignore_ascii_case(kw);
    let has_kw = |kw: &str| {
        toks.iter().any(|t| {
            matches!(t.kind, crate::sql::Kind::Keyword | crate::sql::Kind::Ident | crate::sql::Kind::Function)
                && t.text(body).eq_ignore_ascii_case(kw)
        })
    };
    let has_punct = |p: &str| {
        toks.iter().any(|t| matches!(t.kind, crate::sql::Kind::Punct | crate::sql::Kind::Op) && t.text(body) == p)
    };

    let first = (0..toks.len()).find(|&i| !is(i, "(")).unwrap_or(0);
    if is(first, "select") {
        return has_kw("from")
            || has_kw("as")
            || has_kw("where")
            || has_kw("unnest")
            || has_punct("*")
            || has_punct(",")
            || has_punct(".")
            || has_punct("(")
            || has_punct(";");
    }
    if is(first, "with") {
        // CTE syntax: `WITH name AS (`
        return toks
            .windows(2)
            .any(|w| w[0].text(body).eq_ignore_ascii_case("as") && w[1].text(body) == "(");
    }
    if is(first, "create") {
        return ["or", "temp", "temporary", "table", "view", "materialized", "function", "procedure", "model", "schema", "dataset", "external", "snapshot"]
            .iter()
            .any(|kw| is(first + 1, kw));
    }
    if is(first, "insert") {
        return is(first + 1, "into") || is(first + 1, "overwrite") || has_kw("values") || has_kw("select");
    }
    if is(first, "update") {
        return has_kw("set");
    }
    if is(first, "delete") || is(first, "truncate") {
        return has_kw("from") || has_kw("table");
    }
    if is(first, "merge") {
        return has_kw("into") && has_kw("using");
    }
    if is(first, "alter") || is(first, "drop") {
        return ["table", "view", "materialized", "schema", "dataset", "model", "function", "procedure", "external", "column"]
            .iter()
            .any(|kw| is(first + 1, kw));
    }
    if is(first, "export") {
        return is(first + 1, "data");
    }
    if is(first, "declare") || is(first, "begin") || is(first, "call") {
        return has_punct(";") || has_punct("(") || body.contains('\n');
    }
    if is(first, "from") && body.contains("|>") {
        return true;
    }
    if has_kw("select") && has_kw("from") {
        return true;
    }
    // Multi-line SQL fragment (e.g. copied FROM/JOIN/WHERE/GROUP BY block).
    body.contains('\n')
        && (is(first, "from") || has_kw("from"))
        && (has_kw("where") || has_kw("join") || has_kw("group"))
}

impl Input {
    pub fn new(s: impl Into<String>) -> Self {
        let text = s.into();
        Self { cur: text.len(), text, anchor: None, pastes: vec![] }
    }

    /// Selected byte range `start..end` when a non-empty selection is active.
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        let a = self.anchor?.min(self.text.len());
        let b = self.cur.min(self.text.len());
        (a != b).then(|| a.min(b)..a.max(b))
    }

    /// Returns the selected substring, expanding any complete `[[ queryN ]]` /
    /// `[[ pasteN ]]` tokens inside it so copying a chip copies its real content.
    pub fn selected_text(&self) -> Option<String> {
        let r = self.selection()?;
        let mut out = self.text[r].to_string();
        for p in &self.pastes {
            if out.contains(&p.token) {
                let repl = if p.is_sql { crate::sql::format::format(&p.content) } else { p.content.clone() };
                out = out.replace(&p.token, &repl);
            }
        }
        Some(out)
    }

    pub fn select_all(&mut self) {
        if !self.text.is_empty() {
            self.anchor = Some(0);
            self.cur = self.text.len();
        }
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    /// Deletes the active selection (if any) and leaves `cur` at its start.
    pub fn delete_selection(&mut self) -> bool {
        let Some(r) = self.selection() else { return false };
        self.text.drain(r.clone());
        self.cur = r.start;
        self.anchor = None;
        true
    }

    /// Moves the caret to `pos`, extending or clearing the selection.
    pub fn go(&mut self, pos: usize, select: bool) {
        let pos = pos.min(self.text.len());
        let pos = self.text.floor_char_boundary(pos);
        if select {
            self.anchor.get_or_insert(self.cur);
        } else {
            self.anchor = None;
        }
        self.cur = pos;
        if self.anchor == Some(self.cur) {
            self.anchor = None;
        }
    }

    /// Byte range of the word or `[[ queryN ]]` pill at `pos` (for double-click selection).
    pub fn word_at(&self, pos: usize) -> std::ops::Range<usize> {
        if self.text.is_empty() {
            return 0..0;
        }
        let pos = self.text.floor_char_boundary(pos.min(self.text.len()));
        // If clicking inside a collapsed paste pill, select the entire pill token.
        for p in &self.pastes {
            let mut search = 0;
            while let Some(rel) = self.text[search..].find(&p.token) {
                let a = search + rel;
                let b = a + p.token.len();
                if pos >= a && pos <= b {
                    return a..b;
                }
                search = b;
            }
        }
        let probe = if pos == self.text.len() {
            self.text[..pos].char_indices().next_back().map_or(0, |x| x.0)
        } else {
            pos
        };
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let ch = self.text[probe..].chars().next().unwrap_or(' ');
        let cls = if is_word(ch) { 0u8 } else if ch.is_whitespace() { 1 } else { 2 };
        let same = |c: char| {
            let k = if is_word(c) { 0u8 } else if c.is_whitespace() { 1 } else { 2 };
            k == cls
        };
        let start = self.text[..probe]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| same(c))
            .last()
            .map_or(probe, |x| x.0);
        let end = self.text[probe..]
            .char_indices()
            .take_while(|&(_, c)| same(c))
            .last()
            .map_or(probe, |(i, c)| probe + i + c.len_utf8());
        start..end
    }

    /// Returns whether the text changed. Unknown keys are ignored.
    /// Single-line mode: `Ctrl+V` pastes as single line.
    pub fn key(&mut self, k: KeyEvent) -> bool {
        self.key_inner(k, false)
    }

    /// Returns whether the text changed. Multi-line mode: `Ctrl+V` uses
    /// `paste_multiline` so SQL pastes collapse into `[[ query1 ]]` chips.
    pub fn key_multiline(&mut self, k: KeyEvent) -> bool {
        self.key_inner(k, true)
    }

    fn key_inner(&mut self, k: KeyEvent, multiline: bool) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let cmd = ctrl || k.modifiers.contains(KeyModifiers::SUPER);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let word = ctrl || alt || k.modifiers.contains(KeyModifiers::SUPER);
        let prev = |s: &str, c: usize| s[..c].char_indices().next_back().map_or(0, |x| x.0);
        let next = |s: &str, c: usize| c + s[c..].chars().next().map_or(0, char::len_utf8);
        let word_start = |s: &str, c: usize| {
            let t = s[..c].trim_end();
            t.rfind(|c: char| !c.is_alphanumeric() && c != '_')
                .map_or(0, |i| i + t[i..].chars().next().unwrap().len_utf8())
                .min(t.len().saturating_sub(1))
        };
        let word_end = |s: &str, c: usize| {
            let rest = &s[c..];
            let mut off = 0usize;
            for ch in rest.chars() {
                if !ch.is_alphanumeric() && ch != '_' {
                    off += ch.len_utf8();
                } else {
                    break;
                }
            }
            for ch in rest[off..].chars() {
                if ch.is_alphanumeric() || ch == '_' {
                    off += ch.len_utf8();
                } else {
                    break;
                }
            }
            c + off
        };
        match k.code {
            KeyCode::Char('a') if cmd => {
                self.select_all();
                return false;
            }
            KeyCode::Char('c') if cmd => {
                if let Some(sel) = self.selected_text() {
                    crate::util::copy(&sel);
                }
                return false;
            }
            KeyCode::Char('x') if cmd => {
                if let Some(sel) = self.selected_text() {
                    crate::util::copy(&sel);
                    self.delete_selection();
                    return true;
                }
                return false;
            }
            KeyCode::Char('v') if cmd => {
                if let Some(clip) = crate::util::paste() {
                    if multiline {
                        self.paste_multiline(&clip);
                    } else {
                        self.paste(&clip);
                    }
                    return true;
                }
                return false;
            }
            KeyCode::Char('u') if ctrl => {
                if !self.delete_selection() {
                    self.text.drain(..self.cur);
                    self.cur = 0;
                }
            }
            KeyCode::Char('w') if ctrl => {
                if !self.delete_selection() {
                    let a = word_start(&self.text, self.cur);
                    self.text.drain(a..self.cur);
                    self.cur = a;
                }
            }
            KeyCode::Char('e') if ctrl => {
                self.go(self.text.len(), shift);
                return false;
            }
            KeyCode::Char(c) if !word => {
                self.delete_selection();
                self.text.insert(self.cur, c);
                self.cur += c.len_utf8();
            }
            KeyCode::Backspace => {
                if self.delete_selection() {
                    return true;
                }
                if self.cur == 0 {
                    return false;
                }
                // Atomically remove a collapsed `[[ query1 ]]` / `[[ paste1 ]]` pill on Backspace.
                if let Some(tok_len) = self
                    .pastes
                    .iter()
                    .find(|p| self.text[..self.cur].ends_with(&p.token))
                    .map(|p| p.token.len())
                {
                    let a = self.cur - tok_len;
                    self.text.drain(a..self.cur);
                    self.cur = a;
                } else {
                    let a = if word { word_start(&self.text, self.cur) } else { prev(&self.text, self.cur) };
                    self.text.drain(a..self.cur);
                    self.cur = a;
                }
            }
            KeyCode::Delete => {
                if self.delete_selection() {
                    return true;
                }
                if self.cur >= self.text.len() {
                    return false;
                }
                if let Some(tok_len) = self
                    .pastes
                    .iter()
                    .find(|p| self.text[self.cur..].starts_with(&p.token))
                    .map(|p| p.token.len())
                {
                    self.text.drain(self.cur..self.cur + tok_len);
                } else {
                    self.text.remove(self.cur);
                }
            }
            KeyCode::Left => {
                if !shift && let Some(r) = self.selection() {
                    self.go(r.start, false);
                } else {
                    let target = if word { word_start(&self.text, self.cur) } else { prev(&self.text, self.cur) };
                    self.go(target, shift);
                }
                return false;
            }
            KeyCode::Right => {
                if !shift && let Some(r) = self.selection() {
                    self.go(r.end, false);
                } else {
                    let target = if word { word_end(&self.text, self.cur) } else { next(&self.text, self.cur) };
                    self.go(target, shift);
                }
                return false;
            }
            KeyCode::Home => {
                self.go(0, shift);
                return false;
            }
            KeyCode::End => {
                self.go(self.text.len(), shift);
                return false;
            }
            _ => return false,
        }
        true
    }

    pub fn paste(&mut self, s: &str) {
        self.delete_selection();
        let s = s.replace(['\n', '\r'], " ");
        self.text.insert_str(self.cur, &s);
        self.cur += s.len();
    }

    pub fn paste_multiline(&mut self, s: &str) {
        self.delete_selection();
        let clean = s.replace("\r\n", "\n").replace('\r', "\n");
        let trimmed = clean.trim();
        let line_count = clean.lines().count().max(1);
        let char_count = clean.chars().count();
        let is_sql = looks_like_sql(trimmed);
        let should_collapse = (is_sql && (line_count >= 2 || char_count >= 40))
            || line_count >= 6
            || char_count >= 360;
        if should_collapse && !trimmed.is_empty() {
            let prefix = if is_sql { "query" } else { "paste" };
            let n = self.pastes.iter().filter(|p| p.is_sql == is_sql).count() + 1;
            let token = format!("[[ {prefix}{n} ]]");
            self.pastes.push(PasteAttachment {
                token: token.clone(),
                content: trimmed.to_string(),
                is_sql,
                lines: trimmed.lines().count().max(1),
            });
            // Add clean surrounding spacing if adjacent to non-whitespace text.
            let need_lead = self.cur > 0 && !self.text[..self.cur].ends_with(char::is_whitespace);
            let need_trail = self.cur < self.text.len() && !self.text[self.cur..].starts_with(char::is_whitespace);
            let mut ins = String::with_capacity(token.len() + 2);
            if need_lead {
                ins.push(' ');
            }
            ins.push_str(&token);
            if need_trail {
                ins.push(' ');
            }
            self.text.insert_str(self.cur, &ins);
            self.cur += ins.len();
            return;
        }
        self.text.insert_str(self.cur, &clean);
        self.cur += clean.len();
    }

    /// Expands any collapsed `[[ queryN ]]` / `[[ pasteN ]]` tokens back to their
    /// full pasted contents for sending to the AI provider.
    pub fn expanded(&self) -> String {
        if self.pastes.is_empty() {
            return self.text.clone();
        }
        let mut out = self.text.clone();
        let only_pill = self.pastes.len() == 1 && self.text.trim() == self.pastes[0].token;
        for p in &self.pastes {
            if !out.contains(&p.token) {
                continue;
            }
            let repl = if p.is_sql && !only_pill {
                format!("\n```sql\n{}\n```\n", p.content)
            } else {
                p.content.clone()
            };
            out = out.replace(&p.token, &repl);
        }
        out
    }

    pub fn has_active_pastes(&self) -> bool {
        self.pastes.iter().any(|p| self.text.contains(&p.token))
    }

    pub fn insert_newline(&mut self) {
        self.delete_selection();
        self.text.insert(self.cur, '\n');
        self.cur += 1;
    }

    /// Word-wraps `self.text` into display lines of at most `max_w` terminal columns,
    /// keeping collapsed `[[ queryN ]]` / `[[ pasteN ]]` tokens intact on a single line.
    /// Returns `(lines_as_byte_ranges, (caret_row, caret_col_cells))`.
    pub fn wrap_lines(&self, max_w: usize) -> (Vec<(usize, usize)>, (usize, usize)) {
        use unicode_width::UnicodeWidthChar;
        let max_w = max_w.max(4);
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut line_start = 0usize;
        let mut col = 0usize;
        let mut last_space: Option<(usize, usize)> = None;
        let bytes = self.text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            // Keep collapsed paste pills (`[[ query1 ]]`) indivisible across line wraps.
            if let Some(pill) = self.pastes.iter().find(|p| self.text[i..].starts_with(&p.token)) {
                let pw = crate::util::width(&pill.token);
                if col + pw > max_w && col > 0 {
                    lines.push((line_start, i));
                    line_start = i;
                    col = 0;
                    last_space = None;
                }
                col += pw;
                i += pill.token.len();
                continue;
            }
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
    pub fn move_vert(&mut self, delta: isize, max_w: usize, select: bool) {
        use unicode_width::UnicodeWidthChar;
        let (lines, (row, want_col)) = self.wrap_lines(max_w);
        if lines.is_empty() {
            return;
        }
        let target = row.saturating_add_signed(delta).min(lines.len() - 1);
        if target == row {
            if !select {
                self.clear_selection();
            }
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
        self.go(pos, select);
    }

    /// Maps a cell `(row_in_view, col_in_view)` inside a wrapped multiline box
    /// (with wrap width `max_w` and top scroll offset `skip_rows`) to a byte offset.
    pub fn byte_at_cell(&self, max_w: usize, skip_rows: usize, row_in_view: usize, col_in_view: usize) -> usize {
        use unicode_width::UnicodeWidthChar;
        if self.text.is_empty() {
            return 0;
        }
        let (lines, _) = self.wrap_lines(max_w);
        let idx = (skip_rows + row_in_view).min(lines.len().saturating_sub(1));
        let (a, b) = lines[idx];
        let mut col = 0usize;
        for (off, ch) in self.text[a..b].char_indices() {
            let cw = ch.width().unwrap_or(0);
            if col >= col_in_view {
                return a + off;
            }
            col += cw;
        }
        b
    }

    /// Maps a column inside a horizontally scrolled single-line field (scrolled
    /// left by `skip_cols` terminal cells) to a byte offset.
    pub fn byte_at_single_cell(&self, skip_cols: usize, col_in_view: usize) -> usize {
        use unicode_width::UnicodeWidthChar;
        let want = skip_cols + col_in_view;
        let mut col = 0usize;
        for (off, ch) in self.text.char_indices() {
            let cw = ch.width().unwrap_or(0);
            if col >= want {
                return off;
            }
            col += cw;
        }
        self.text.len()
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
    /// Notes about tables and terms, from `App::knowledge`.
    Notes,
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

/// A line of a picker. There may be 200,000 tables and 100,000 past queries, of
/// which thirty are drawn: only those become an item (`App::pick_item`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// By position in `Picker::items`.
    Item(usize),
    /// By position in `Picker::tables`.
    Table(usize),
    /// By position in `App::history`.
    Past(usize),
}

/// Everything a picker can offer.
#[derive(Default)]
pub struct Offer {
    pub items: Vec<PickItem>,
    pub tables: std::sync::Arc<Names>,
    /// How many of the items are listed above the tables.
    pub above: usize,
    /// Positions in `App::history`, listed last.
    pub past: Vec<usize>,
}

pub struct Picker {
    pub kind: PickKind,
    pub input: Input,
    pub offer: Offer,
    pub view: Vec<Row>,
    pub sel: usize,
    pub top: usize,
    pub page: usize,
    /// Opened with `:`, so ex commands such as `42` or `wq` work.
    pub ex: bool,
    fuzzy: Fuzzy,
}

/// The part of a past query that is shown and compared.
pub fn past_text(h: &HistoryItem) -> &str {
    let s = crate::sql::skip_comments(&h.sql);
    &s[..s.floor_char_boundary(4000)]
}

pub fn past_label(h: &HistoryItem) -> String {
    let sql = crate::util::one_line(past_text(h), 4000);
    h.name.as_ref().map_or_else(|| sql.clone(), |n| format!("{n} · {sql}"))
}

impl Picker {
    pub fn new(kind: PickKind, offer: Offer, query: Input, history: &[HistoryItem]) -> Self {
        let mut p = Self { kind, input: query, offer, view: vec![], sel: 0, top: 0, page: 10, ex: false, fuzzy: Fuzzy::default() };
        p.refresh(history);
        p
    }

    /// How many lines there are without a search.
    pub fn total(&self) -> usize {
        self.offer.items.len() + self.offer.tables.len() + self.offer.past.len()
    }

    pub fn refresh(&mut self, history: &[HistoryItem]) {
        let text = self.input.text.trim();
        let Offer { items, tables, above, past } = &self.offer;
        // Queries are long enough for scattered letters to match nearly all of
        // them, so whole words win, newest first. Fuzzy only rescues typos.
        let hits = |text: &str| -> Vec<Row> {
            let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
            let hit = |h: &HistoryItem| {
                let sql = crate::sql::skip_comments(&h.sql);
                words.iter().all(|w| crate::util::contains_ci(sql, w) || h.name.as_ref().is_some_and(|n| crate::util::contains_ci(n, w)))
            };
            past.iter().filter(|&&i| hit(&history[i])).map(|&i| Row::Past(i)).collect()
        };
        let label = |r: Row| match r {
            Row::Item(i) => items[i].label.as_str(),
            Row::Table(i) => tables.label(i),
            Row::Past(i) => past_text(&history[i]),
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
            let wanted = |i: &usize| only.is_none_or(|k| items[*i].kind == k || (k == PickKind::Tables && items[*i].kind == PickKind::Datasets) || (k == PickKind::Commands && items[*i].kind == PickKind::Keys));
            let mut pool: Vec<Row> = (0..*above).filter(wanted).map(Row::Item).collect();
            if only.is_none_or(|k| k == PickKind::Tables) {
                pool.extend((0..tables.len()).map(Row::Table));
            }
            pool.extend((*above..items.len()).filter(wanted).map(Row::Item));
            self.view = self.fuzzy.rank(rest, pool.len(), |i| label(pool[i])).into_iter().map(|n| pool[n]).collect();
            if rest.len() > 2 {
                // Commands by another name, as in "download" for export.
                let words: Vec<String> = rest.to_lowercase().split_whitespace().map(Into::into).collect();
                let known = |i: &PickItem| !i.also.is_empty() && words.iter().all(|w| i.also.split(' ').any(|a| a.starts_with(w.as_str())) || crate::util::contains_ci(&i.label, w));
                let meant = |r: &Row| matches!(r, Row::Item(i) if known(&items[*i]));
                let more: Vec<Row> = pool.iter().copied().filter(meant).collect();
                self.view.retain(|r| !meant(r));
                self.view.splice(0..0, more);
            }
            if only.is_none_or(|k| k == PickKind::History) && (only.is_some() || rest.len() > 1) {
                self.view.extend(hits(rest));
            }
        } else {
            self.view = hits(text);
            if self.view.is_empty() {
                let pool: Vec<Row> = (0..items.len()).map(Row::Item).chain((0..tables.len()).map(Row::Table)).chain(past.iter().map(|&i| Row::Past(i))).collect();
                self.view = self.fuzzy.rank(text, pool.len(), |i| label(pool[i])).into_iter().map(|n| pool[n]).collect();
            }
        }
        self.gather(history);
        self.sel = 0;
        self.top = 0;
    }

    /// Moves variants of one query next to its newest version. Only the top
    /// of the list, which is all anyone reads.
    fn gather(&mut self, history: &[HistoryItem]) {
        let from = self.view.iter().position(|r| matches!(r, Row::Past(_))).unwrap_or(self.view.len());
        let to = self.view.len().min(from + 300);
        let mut first: std::collections::HashMap<u64, usize> = Default::default();
        let mut keyed: Vec<(usize, Row)> = self.view[from..to]
            .iter()
            .enumerate()
            .map(|(n, &r)| {
                let Row::Past(i) = r else { return (n, r) };
                let h = &history[i];
                // A name makes it a query of its own.
                let shape = if h.name.is_some() { crate::sql::shape(&past_label(h)) } else { crate::sql::shape(past_text(h)) };
                (*first.entry(shape).or_insert(n), r)
            })
            .collect();
        keyed.sort_by_key(|k| k.0);
        self.view.splice(from..to, keyed.into_iter().map(|k| k.1));
    }

    /// Takes the selected line off the list.
    pub fn drop_current(&mut self) {
        match self.view.remove(self.sel) {
            Row::Item(i) => {
                self.offer.items.remove(i);
                self.view.iter_mut().for_each(|r| if let Row::Item(x) = r { *x -= usize::from(*x > i) });
            }
            Row::Past(i) => {
                self.offer.past.retain(|&x| x != i);
                let later = |x: &mut usize| *x -= usize::from(*x > i);
                self.offer.past.iter_mut().for_each(later);
                self.view.iter_mut().for_each(|r| if let Row::Past(x) = r { later(x) });
            }
            Row::Table(_) => {}
        }
        self.sel = self.sel.min(self.view.len().saturating_sub(1));
    }

    pub fn current(&self) -> Option<Row> {
        self.view.get(self.sel).copied()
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
    /// The text of a note, about what `App::writing` says.
    Note,
}

pub enum Overlay {
    Picker(Box<Picker>),
    Prompt { kind: PromptKind, title: String, hint: &'static str, input: Input },
    Params { items: Vec<(Param, Input)>, sel: usize },
    Export { format: usize, all: bool, can_all: bool, path: Input, view_rows: usize, total: u64 },
    Confirm { title: String, body: Vec<String>, yes: Action },
    /// Explicit approval modal for non-SELECT queries (DELETE, TRUNCATE, ALTER,
    /// INSERT, UPDATE, MERGE, DROP, CREATE, scripts, etc.), displaying the FULL
    /// syntax-highlighted SQL before execution.
    ApproveWrite { ops: Vec<String>, sql: String, cost_note: Option<String>, scroll: usize, yes: Action },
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
    /// 3-step First-Time Setup Wizard (BigQuery & guardrails, AI provider, theme & keys).
    Setup(Box<super::setup::SetupState>),
    /// BigQuery Savings Vault & 12-week query activity heatmap (`Space u $`).
    Vault(Box<crate::store::VaultStats>),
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

    /// Returns the currently active `Input` inside this overlay, if any.
    pub fn active_input_mut(&mut self) -> Option<&mut Input> {
        match self {
            Overlay::Picker(p) => Some(&mut p.input),
            Overlay::Prompt { input, .. } => Some(input),
            Overlay::Params { items, sel } => items.get_mut(*sel).map(|x| &mut x.1),
            Overlay::Export { path, .. } => Some(path),
            Overlay::Cell(cv) if cv.searching => Some(&mut cv.filter),
            Overlay::Facet(st) => Some(&mut st.filter),
            Overlay::Help { filter, .. } => Some(filter),
            Overlay::Settings(d) => d.edit.as_mut().or_else(|| d.filtering.then_some(&mut d.filter)),
            Overlay::SaveTable(s) => Some(&mut s.dest),
            Overlay::WidgetStudio(st) if st.editing_text => {
                let rows = st.control_rows();
                if rows.get(st.ctrl_sel) == Some(&"dashboard") {
                    Some(&mut st.new_dash_name)
                } else {
                    Some(&mut st.title)
                }
            }
            Overlay::DashFilter(df) => {
                if df.editing {
                    Some(&mut df.custom_input)
                } else if df.mode == super::dashboard::FilterMode::AddNew {
                    match df.new_field {
                        0 => Some(&mut df.new_name),
                        2 => Some(&mut df.new_sql),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            Overlay::AiDash(st) => match st.phase {
                super::ai_dash::AiDashPhase::Prompt => Some(&mut st.prompt),
                super::ai_dash::AiDashPhase::Revising => Some(&mut st.revise),
                super::ai_dash::AiDashPhase::EditingWidget => {
                    if st.edit_field == 0 {
                        Some(&mut st.edit_title)
                    } else {
                        Some(&mut st.edit_goal)
                    }
                }
                _ => None,
            },
            Overlay::AiSetup(st) if st.editing_model => Some(&mut st.custom_model),
            Overlay::Setup(st) => {
                if st.editing_project {
                    Some(&mut st.project)
                } else if st.ai.editing_model {
                    Some(&mut st.ai.custom_model)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}
