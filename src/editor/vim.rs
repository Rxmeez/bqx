//! Optional modal editing. Covers the motions, operators and text objects used
//! daily; anything unrecognised is ignored rather than guessed at.
use super::Editor;
use crate::sql::is_ident;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
    Visual,
    VisualLine,
}

#[derive(Default)]
pub struct Vim {
    pub on: bool,
    pub mode: Mode,
    count: Option<usize>,
    op: Option<char>,
    /// First key of a two-key command: `g`, `f`, `t`, `r`, `i`, `a`, `z`.
    pend: Option<char>,
    reg: String,
    linewise: bool,
    /// Named registers, and the one chosen with `"` for the next command.
    regs: std::collections::HashMap<char, (String, bool)>,
    named: Option<char>,
    last_find: Option<(char, char)>,
    /// Keys of the command being typed, and the last one that changed text.
    rec: String,
    last: Option<(String, Option<String>)>,
    /// Where the current insertion started, when a command began it.
    ins_at: Option<usize>,
    /// Undo steps before the command that began the current insertion.
    ins_undo: Option<usize>,
    replaying: bool,
    /// Set by the application while it records a macro.
    pub recording: bool,
    marks: std::collections::HashMap<char, usize>,
}

pub enum Out {
    Handled,
    /// Not a vim command: let the normal editor bindings have it.
    Pass,
    Yank(String),
    Search,
    /// A command for the application: `gt`, `gT`, `gd`, `gx`, `K` or `:`.
    Go(char),
    /// `qa` starts or `q` ends a macro; `@a` plays one.
    Record(char),
    Play(char),
}

impl Vim {
    pub fn visual(&self) -> bool {
        self.on && matches!(self.mode, Mode::Visual | Mode::VisualLine)
    }
    pub fn typing(&self) -> bool {
        !self.on || self.mode == Mode::Insert
    }
    pub fn label(&self) -> &'static str {
        match self.mode {
            Mode::Insert => "INSERT",
            Mode::Normal => "NORMAL",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
        }
    }
    /// In the middle of a command such as `d` or `3f`.
    pub fn busy(&self) -> bool {
        self.op.is_some() || self.pend.is_some() || self.named.is_some()
    }
    fn reset(&mut self) {
        self.count = None;
        self.op = None;
        self.pend = None;
    }
}

impl Editor {
    pub fn vim_key(&mut self, k: KeyEvent) -> Out {
        if k.code == KeyCode::Esc {
            if self.vim.mode == Mode::Normal && self.vim.op.is_none() && self.vim.count.is_none() {
                return Out::Pass;
            }
            let was_insert = self.vim.mode == Mode::Insert;
            if let (true, Some(a)) = (was_insert, self.vim.ins_at.take())
                && let Some(s) = self.text.get(a..self.cur)
            {
                self.vim.last = Some((std::mem::take(&mut self.vim.rec), Some(s.to_string())));
            }
            if let Some(n) = self.vim.ins_undo.take() {
                self.join_undo(n);
            }
            self.vim.mode = Mode::Normal;
            self.vim.reset();
            self.vim.named = None;
            self.anchor = None;
            if was_insert && self.cur > self.line(self.line_of(self.cur)).start {
                self.cur = self.prev(self.cur);
            }
            return Out::Handled;
        }
        if self.vim.mode == Mode::Insert {
            return Out::Pass;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            match k.code {
                KeyCode::Char('d') => self.vertical(self.page as isize / 2, false),
                KeyCode::Char('u') => self.vertical(-(self.page as isize) / 2, false),
                KeyCode::Char(c @ ('a' | 'x')) if self.vim.mode == Mode::Normal => {
                    let n = self.vim.count.take().unwrap_or(1) as i64;
                    self.bump(if c == 'a' { n } else { -n });
                }
                _ => return Out::Pass,
            }
            return Out::Handled;
        }
        let KeyCode::Char(c) = k.code else { return Out::Pass };
        if k.modifiers.contains(KeyModifiers::ALT) {
            return Out::Pass;
        }
        let fresh = !self.vim.busy() && self.vim.count.is_none();
        if c == '.' && fresh && self.vim.mode == Mode::Normal {
            self.repeat();
            return Out::Handled;
        }
        if fresh {
            self.vim.rec.clear();
        }
        let (visual, v0) = (self.vim.visual(), self.version);
        self.vim.rec.push(c);
        let (steps, named) = (self.undo_mark(), self.vim.named);
        let out = self.command(c);
        if named.is_some() && self.vim.op.is_none() && self.vim.pend.is_none() && self.vim.count.is_none() {
            self.vim.named = None;
        }
        self.clamp();
        if self.vim.mode == Mode::Insert {
            self.vim.ins_undo = Some(steps);
        }
        if !visual && !self.vim.replaying && !self.vim.busy() && self.vim.count.is_none() {
            if self.vim.mode == Mode::Insert {
                self.vim.ins_at = Some(self.cur);
            } else if self.version != v0 && !matches!(self.vim.rec.trim_start_matches(|c: char| c.is_ascii_digit()), "u" | "U") {
                self.vim.last = Some((self.vim.rec.clone(), None));
            }
        }
        out
    }

    /// `.`: runs the last change again, including what was typed after it.
    fn repeat(&mut self) {
        let Some((keys, typed)) = self.vim.last.clone() else { return };
        self.vim.replaying = true;
        let steps = self.undo_mark();
        for c in keys.chars() {
            self.command(c);
        }
        if let Some(s) = typed {
            if self.vim.mode == Mode::Insert {
                self.insert(&s);
                self.cur = self.prev(self.cur);
            }
            self.vim.mode = Mode::Normal;
        }
        self.join_undo(steps);
        self.vim.reset();
        self.clamp();
        self.vim.replaying = false;
    }

    /// Normal mode never rests past the last character of a line.
    fn clamp(&mut self) {
        let l = self.line(self.line_of(self.cur));
        if self.vim.mode == Mode::Normal && self.cur >= l.end && l.end > l.start {
            self.cur = self.prev(l.end);
        }
    }

    fn command(&mut self, c: char) -> Out {
        if let Some(p) = self.vim.pend.take() {
            return self.second(p, c);
        }
        if c.is_ascii_digit() && (c != '0' || self.vim.count.is_some()) {
            self.vim.count = Some((self.vim.count.unwrap_or(0) * 10 + c as usize - 48).min(9999));
            return Out::Handled;
        }
        if c == 'q' && self.vim.recording {
            return Out::Record('q');
        }
        let n = self.vim.count.unwrap_or(1);
        let cur = self.cur;
        if matches!(c, 'm' | 'q' | '@' | '\'' | '`' | '"') && self.vim.op.is_none() {
            self.vim.pend = Some(c);
            return Out::Handled;
        }
        if matches!(c, 'g' | 'f' | 't' | 'F' | 'T') || (matches!(c, 'i' | 'a') && (self.vim.op.is_some() || self.vim.visual())) || (c == 'r' && self.vim.op.is_none()) {
            self.vim.pend = Some(c);
            return Out::Handled;
        }
        if let Some((r, line)) = self.motion(c, n) {
            return self.apply(r, line);
        }
        if let Some(op) = self.vim.op {
            if op == c {
                let l = self.line_of(cur);
                let e = (l + n - 1).min(self.line_count() - 1);
                return self.operate(op, self.line(l).start..self.line(e).end, true);
            }
            self.vim.reset();
            return Out::Handled;
        }
        if matches!(c, 'd' | 'c' | 'y' | '>' | '<') || (self.vim.visual() && matches!(c, 'x' | 's' | 'u' | 'U' | '~')) {
            if let Some(r) = self.selection().filter(|_| self.vim.visual()) {
                let line = self.vim.mode == Mode::VisualLine;
                let op = match c {
                    'x' => 'd',
                    's' => 'c',
                    c => c,
                };
                return self.operate(op, r, line);
            }
            self.vim.op = Some(c);
            return Out::Handled;
        }
        let l = self.line(self.line_of(cur));
        self.vim.count = None;
        match c {
            'i' => self.vim.mode = Mode::Insert,
            'a' => {
                self.cur = self.next(cur).min(l.end);
                self.vim.mode = Mode::Insert;
            }
            'I' => {
                self.cur = l.start;
                self.home(false);
                self.vim.mode = Mode::Insert;
            }
            'A' => {
                self.cur = l.end;
                self.vim.mode = Mode::Insert;
            }
            'o' => {
                self.cur = l.end;
                self.newline();
                self.vim.mode = Mode::Insert;
            }
            'O' => {
                let ind: String = self.text[l.clone()].chars().take_while(|c| *c == ' ').collect();
                self.replace(l.start..l.start, &format!("{ind}\n"));
                self.cur = l.start + ind.len();
                self.vim.mode = Mode::Insert;
            }
            'v' | 'V' => {
                let m = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                if self.vim.mode == m {
                    self.vim.mode = Mode::Normal;
                    self.anchor = None;
                } else {
                    self.vim.mode = m;
                    self.anchor = self.anchor.or(Some(cur));
                }
            }
            'x' => {
                let mut e = cur;
                (0..n).for_each(|_| e = self.next(e).min(l.end));
                return self.operate('d', cur..e, false);
            }
            'X' => return self.operate('d', self.prev(cur).max(l.start)..cur, false),
            's' => return self.operate('c', cur..self.next(cur).min(l.end), false),
            'S' => return self.operate('c', l, true),
            'D' => return self.operate('d', cur..l.end, false),
            'C' => return self.operate('c', cur..l.end, false),
            'Y' => return self.operate('y', l, true),
            'p' | 'P' => {
                let (s, linewise) = match self.vim.named.take() {
                    Some('+' | '*') => crate::util::paste().map(|s| (s, false)),
                    Some(c) => self.vim.regs.get(&c.to_ascii_lowercase()).cloned(),
                    None => None,
                }
                .unwrap_or_else(|| (self.vim.reg.clone(), self.vim.linewise));
                let s = s.repeat(n);
                if linewise {
                    let body = s.trim_end_matches('\n').to_string();
                    if c == 'p' {
                        self.replace(l.end..l.end, &format!("\n{body}"));
                        self.cur = l.end + 1;
                    } else {
                        self.replace(l.start..l.start, &format!("{body}\n"));
                        self.cur = l.start;
                    }
                } else if !s.is_empty() {
                    let at = if c == 'p' { self.next(cur).min(l.end) } else { cur };
                    self.replace(at..at, &s);
                    self.cur = self.prev(self.cur);
                }
            }
            'u' => (0..n).for_each(|_| self.undo()),
            'U' => (0..n).for_each(|_| self.redo()),
            'K' | ':' => return Out::Go(c),
            'J' => {
                if l.end < self.text.len() {
                    let nx = self.line(self.line_of(cur) + 1);
                    let lead = self.text[nx.clone()].len() - self.text[nx.clone()].trim_start().len();
                    self.replace(l.end..nx.start + lead, " ");
                    self.cur = l.end;
                }
            }
            '~' => {
                let e = self.next(cur).min(l.end);
                let s: String = self.text[cur..e].chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect();
                self.replace(cur..e, &s);
            }
            'n' => _ = self.find(false, false),
            'N' => _ = self.find(true, false),
            '*' => {
                self.search = self.text[self.word_at(cur)].to_string();
                self.find(false, false);
            }
            '/' => return Out::Search,
            _ => {}
        }
        Out::Handled
    }

    fn second(&mut self, p: char, c: char) -> Out {
        let n = self.vim.count.unwrap_or(1);
        let cur = self.cur;
        match (p, c) {
            ('g', 'g') => {
                let l = self.vim.count.map_or(0, |n| (n - 1).min(self.line_count() - 1));
                let p = self.line(l).start;
                return self.apply(p.min(cur)..p.max(cur), true);
            }
            ('m', _) => _ = self.vim.marks.insert(c, cur),
            ('"', _) => {
                self.vim.named = Some(c);
                return Out::Handled;
            }
            // `gU`, `gu` and `g~` are operators.
            ('g', 'U' | 'u' | '~') => {
                if let Some(r) = self.selection().filter(|_| self.vim.visual()) {
                    return self.operate(c, r, false);
                }
                if self.vim.op == Some(c) {
                    return self.operate(c, self.line(self.line_of(cur)), true);
                }
                self.vim.op = Some(c);
                return Out::Handled;
            }
            ('\'' | '`', _) => {
                if let Some(&m) = self.vim.marks.get(&c) {
                    // Edits above a mark shift it, so stay on a character.
                    let m = (0..=m.min(self.text.len())).rev().find(|&i| self.text.is_char_boundary(i)).unwrap_or(0);
                    self.go(if p == '`' { m } else { self.line(self.line_of(m)).start }, self.vim.visual());
                }
            }
            ('q', _) => {
                self.vim.reset();
                return Out::Record(c);
            }
            ('@', _) => {
                self.vim.reset();
                return Out::Play(c);
            }
            ('g', 'j' | 'k') => self.vertical_row(if c == 'j' { 1 } else { -1 }, self.vim.visual()),
            ('g', 'c') => {
                self.toggle_comment();
                self.vim.reset();
                self.vim.mode = Mode::Normal;
                self.anchor = None;
            }
            ('g', 't' | 'T' | 'd' | 'x') => {
                self.vim.reset();
                return Out::Go(c);
            }
            ('f' | 't' | 'F' | 'T', _) => {
                self.vim.last_find = Some((p, c));
                if let Some(r) = self.find_char(p, c, n) {
                    return self.apply(r, false);
                }
                self.vim.reset();
            }
            ('r', _) => {
                let l = self.line(self.line_of(cur));
                if cur < l.end {
                    let e = self.next(cur);
                    self.replace(cur..e, &c.to_string());
                    self.cur = cur;
                }
                self.vim.reset();
            }
            ('i' | 'a', _) => {
                if let Some(r) = self.object(p == 'a', c) {
                    if self.vim.visual() {
                        self.anchor = Some(r.start);
                        self.cur = self.prev(r.end).max(r.start);
                    } else if let Some(op) = self.vim.op {
                        return self.operate(op, r, c == 'p');
                    }
                }
                self.vim.reset();
            }
            _ => self.vim.reset(),
        }
        Out::Handled
    }

    fn find_char(&self, kind: char, c: char, n: usize) -> Option<Range<usize>> {
        let l = self.line(self.line_of(self.cur));
        let cur = self.cur;
        if matches!(kind, 'f' | 't') {
            let from = self.next(cur);
            let (i, _) = self.text.get(from..l.end)?.match_indices(c).nth(n - 1)?;
            Some(cur..if kind == 'f' { from + i + c.len_utf8() } else { from + i })
        } else {
            let (i, _) = self.text[l.start..cur].rmatch_indices(c).nth(n - 1)?;
            Some(l.start + i + if kind == 'T' { c.len_utf8() } else { 0 }..cur)
        }
    }

    /// The range a motion covers, and whether it is linewise.
    fn motion(&mut self, c: char, n: usize) -> Option<(Range<usize>, bool)> {
        let cur = self.cur;
        let line = self.line_of(cur);
        let l = self.line(line);
        let last = self.line_count() - 1;
        let rep = |f: &dyn Fn(usize) -> usize| (0..n).fold(cur, |p, _| f(p));
        let ranged = |p: usize| (cur.min(p)..cur.max(p), false);
        Some(match c {
            'h' => ranged(rep(&|p| self.prev(p)).max(l.start)),
            'l' | ' ' => ranged(rep(&|p| self.next(p)).min(l.end)),
            'j' | 'k' => {
                let t = if c == 'j' { (line + n).min(last) } else { line.saturating_sub(n) };
                if self.vim.op.is_none() {
                    self.vertical(t as isize - line as isize, self.vim.visual());
                    self.vim.count = None;
                    return Some((self.cur..self.cur, false));
                }
                (self.line(line.min(t)).start..self.line(line.max(t)).end, true)
            }
            // `cw` stops at the end of the word instead of eating the space.
            'w' if self.vim.op == Some('c') => ranged(self.word_end(cur, n).max(self.next(cur).min(l.end))),
            'w' => ranged(rep(&|p| self.word_right(p))),
            'b' => ranged(rep(&|p| self.word_left(p))),
            // Capital motions move by blank-separated words: `a.b.c` is one.
            'W' => {
                let end = |p: usize| self.text[p..].find(char::is_whitespace).map_or(self.text.len(), |i| p + i);
                let skip = |p: usize| self.text[p..].find(|c: char| !c.is_whitespace()).map_or(self.text.len(), |i| p + i);
                let to = rep(&|p| skip(end(p)));
                ranged(if self.vim.op == Some('c') { end(cur) } else { to })
            }
            'B' => ranged(rep(&|p| {
                let t = self.text[..p].trim_end();
                t.rfind(char::is_whitespace).map_or(0, |i| i + t[i..].chars().next().map_or(1, char::len_utf8))
            })),
            'E' => {
                let far = |p: usize| {
                    let s = self.next(p);
                    let a = self.text[s..].find(|c: char| !c.is_whitespace()).map_or(self.text.len(), |i| s + i);
                    self.text[a..].find(char::is_whitespace).map_or(self.text.len(), |i| a + i)
                };
                let e = (1..n).fold(far(cur), |p, _| far(p));
                if self.vim.op.is_some() { ranged(e) } else { ranged(self.prev(e)) }
            }
            'e' => {
                let e = self.word_end(self.next(cur), n);
                if self.vim.op.is_some() { ranged(e) } else { ranged(self.prev(e)) }
            }
            '0' => ranged(l.start),
            '^' => ranged(l.start + self.text[l.clone()].len() - self.text[l.clone()].trim_start().len()),
            '$' => ranged(l.end),
            'G' => {
                let t = self.vim.count.map_or(last, |n| (n - 1).min(last));
                let p = self.line(t).start;
                if self.vim.op.is_some() { (self.line(line.min(t)).start..self.line(line.max(t)).end, true) } else { ranged(p) }
            }
            '{' | '}' => {
                let blank = |i: usize| self.text[self.line(i)].trim().is_empty();
                let t = if c == '}' { (line + 1..=last).find(|&i| blank(i)).unwrap_or(last) } else { (0..line).rev().find(|&i| blank(i)).unwrap_or(0) };
                ranged(if t == last && c == '}' { self.text.len() } else { self.line(t).start })
            }
            '%' => {
                let p = self.matching(cur)?.1;
                if self.vim.op.is_some() { (cur.min(p)..cur.max(p) + 1, false) } else { ranged(p) }
            }
            ';' => {
                let (k, ch) = self.vim.last_find?;
                (self.find_char(k, ch, n)?, false)
            }
            _ => return None,
        })
    }

    fn word_end(&self, mut p: usize, n: usize) -> usize {
        let b = self.text.as_bytes();
        for _ in 0..n {
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            let w = p < b.len() && is_ident(b[p]);
            while p < b.len() && !b[p].is_ascii_whitespace() && is_ident(b[p]) == w {
                p += 1;
            }
        }
        p
    }

    fn object(&self, around: bool, c: char) -> Option<Range<usize>> {
        let b = self.text.as_bytes();
        let cur = self.cur;
        match c {
            'w' => {
                let r = self.word_at(cur);
                let mut e = r.end;
                while around && e < b.len() && b[e] == b' ' {
                    e += 1;
                }
                (!r.is_empty()).then_some(r.start..e)
            }
            '(' | ')' | 'b' | '[' | ']' => {
                let (o, cl) = if matches!(c, '[' | ']') { (b'[', b']') } else { (b'(', b')') };
                let mut d = 0;
                let s = (0..=cur.min(b.len().checked_sub(1)?)).rev().find(|&i| {
                    if b[i] == cl && i != cur {
                        d += 1;
                    } else if b[i] == o {
                        d -= 1;
                    }
                    d < 0
                })?;
                let e = self.matching(s)?.1;
                Some(if around { s..e + 1 } else { s + 1..e })
            }
            '\'' | '"' | '`' => {
                let l = self.line(self.line_of(cur));
                let q: Vec<usize> = (l.start..l.end).filter(|&i| b[i] == c as u8).collect();
                let p = q.as_chunks::<2>().0.iter().find(|p| p[1] >= cur)?;
                Some(if around { p[0]..p[1] + 1 } else { p[0] + 1..p[1] })
            }
            'p' => {
                let blank = |i: usize| self.text[self.line(i)].trim().is_empty();
                let l = self.line_of(cur);
                let a = (0..l).rev().find(|&i| blank(i)).map_or(0, |i| i + 1);
                let z = (l..self.line_count()).find(|&i| blank(i)).map_or(self.line_count() - 1, |i| i.saturating_sub(1).max(a));
                Some(self.line(a).start..self.line(z).end)
            }
            _ => None,
        }
    }

    /// Moves, extends the selection, or runs the pending operator.
    fn apply(&mut self, r: Range<usize>, line: bool) -> Out {
        if let Some(op) = self.vim.op {
            let r = if line { self.line(self.line_of(r.start)).start..self.line(self.line_of(r.end)).end } else { r };
            return self.operate(op, r, line);
        }
        let to = if r.start == self.cur { r.end } else { r.start };
        // `f` ranges include the target character; the cursor sits on it.
        let to = if to > self.cur && matches!(self.vim.last_find, Some(('f', c)) if self.text[..to].ends_with(c)) && r.start == self.cur && self.vim.pend.is_none() && self.found(to) {
            self.prev(to)
        } else {
            to
        };
        if to != self.cur {
            self.go(to, self.vim.visual());
        }
        self.vim.count = None;
        Out::Handled
    }

    fn found(&self, to: usize) -> bool {
        self.vim.last_find.is_some_and(|(k, c)| self.find_char(k, c, self.vim.count.unwrap_or(1)).is_some_and(|r| r.end == to))
    }

    fn operate(&mut self, op: char, r: Range<usize>, line: bool) -> Out {
        self.vim.reset();
        let was_visual = self.vim.visual();
        self.vim.mode = Mode::Normal;
        self.anchor = None;
        if matches!(op, '>' | '<') {
            let n = self.line_of(r.start);
            self.anchor = Some(r.start);
            self.cur = r.end;
            if op == '>' { self.indent() } else { self.outdent() }
            self.anchor = None;
            self.cur = self.line(n).start;
            return Out::Handled;
        }
        if matches!(op, 'U' | 'u' | '~') {
            let s = &self.text[r.clone()];
            let s: String = match op {
                'U' => s.to_uppercase(),
                'u' => s.to_lowercase(),
                _ => s.chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect(),
            };
            let at = if line && !was_visual { self.cur } else { r.start };
            self.replace(r, &s);
            self.cur = at;
            return Out::Handled;
        }
        let named = self.vim.named.take();
        let mut taken = self.text[r.clone()].to_string();
        if line {
            taken.push('\n');
        }
        match named {
            Some('_') => {}
            Some(c) if c.is_alphanumeric() => {
                let e = self.vim.regs.entry(c.to_ascii_lowercase()).or_default();
                // A capital letter adds to the register.
                if c.is_uppercase() { e.0.push_str(&taken) } else { e.0 = taken }
                e.1 = line;
            }
            _ => (self.vim.reg, self.vim.linewise) = (taken, line),
        }
        match op {
            'y' => {
                if was_visual || !line {
                    self.cur = r.start;
                }
            }
            'd' if line => {
                let n = self.line_of(r.start);
                let r = if r.end < self.text.len() { r.start..r.end + 1 } else { r.start.saturating_sub(1)..r.end };
                self.replace(r, "");
                self.cur = self.line(n.min(self.line_count() - 1)).start;
            }
            'd' => self.replace(r, ""),
            'c' => {
                let ind = if line { self.text[r.clone()].len() - self.text[r.clone()].trim_start().len() } else { 0 };
                self.replace(r.start + ind..r.end, "");
                self.vim.mode = Mode::Insert;
            }
            _ => {}
        }
        // Only the unnamed register is shared with the system.
        if named.is_some_and(|c| !matches!(c, '+' | '*')) { Out::Handled } else { Out::Yank(self.vim.reg.clone()) }
    }

    /// Ctrl+A and Ctrl+X: adds to the number at or after the cursor.
    fn bump(&mut self, by: i64) {
        let l = self.line(self.line_of(self.cur));
        let b = self.text.as_bytes();
        let Some(mut a) = (self.cur..l.end).find(|&i| b[i].is_ascii_digit()) else { return };
        while a > l.start && b[a - 1].is_ascii_digit() {
            a -= 1;
        }
        let z = (a..l.end).find(|&i| !b[i].is_ascii_digit()).unwrap_or(l.end);
        // A minus after a value subtracts; it is not a sign.
        let signed = a > l.start && b[a - 1] == b'-' && !self.text[l.start..a - 1].trim_end().ends_with(|c: char| c.is_alphanumeric() || matches!(c, ')' | '_' | '`' | '\'' | '-'));
        let a = a - usize::from(signed);
        let Ok(n) = self.text[a..z].parse::<i64>() else { return };
        let zeros = if signed || !self.text[a..z].starts_with('0') { 0 } else { z - a };
        let s = format!("{:0zeros$}", n.saturating_add(by));
        self.replace(a..z, &s);
        self.cur = a + s.len() - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: &str, keys: &str) -> String {
        let p = start.find('|').unwrap();
        let mut e = Editor::new(&start.replace('|', ""));
        e.cur = p;
        e.vim.on = true;
        e.vim.mode = Mode::Normal;
        for c in keys.chars() {
            let k = if c == '\u{1b}' { KeyEvent::from(KeyCode::Esc) } else { KeyEvent::from(KeyCode::Char(c)) };
            if let Out::Pass = e.vim_key(k)
                && let KeyCode::Char(c) = k.code
            {
                e.type_char(c);
            }
        }
        let mut s = e.text().to_string();
        s.insert(e.cur, '|');
        s
    }

    #[test]
    fn motions() {
        assert_eq!(run("|select a from t", "w"), "select |a from t");
        assert_eq!(run("|select a from t", "3w"), "select a from |t");
        assert_eq!(run("|select a", "e"), "selec|t a");
        assert_eq!(run("select |a", "$"), "select |a");
        assert_eq!(run("|a.b, c", "W"), "a.b, |c");
        assert_eq!(run("x a.b|, c", "B"), "x |a.b, c");
        assert_eq!(run("|a.b, c", "E"), "a.b|, c");
        assert_eq!(run("|a.b, c", "cWz\u{1b}"), "|z c");
        assert_eq!(run("a\nb|c", "magg`ax"), "a\n|b");
        assert_eq!(run("|a, b, c", "f,"), "a|, b, c");
        assert_eq!(run("|a, b, c", "f,;"), "a, b|, c");
        assert_eq!(run("a\nb\n|c", "gg"), "|a\nb\nc");
        assert_eq!(run("|a\nb\nc", "G"), "a\nb\n|c");
        assert_eq!(run("f|(a(b))", "%"), "f(a(b)|)");
    }

    #[test]
    fn operators() {
        assert_eq!(run("|select a from t", "dw"), "|a from t");
        assert_eq!(run("select |abc from t", "cwx\u{1b}"), "select |x from t");
        assert_eq!(run("a\n|b\nc", "dd"), "a\n|c");
        assert_eq!(run("a\n|b\nc", "ddp"), "a\nc\n|b");
        assert_eq!(run("a\n|b\nc", "yyP"), "a\n|b\nb\nc");
        assert_eq!(run("f(a, |b) x", "di("), "f(|) x");
        assert_eq!(run("x = 'a|bc'", "ci'z\u{1b}"), "x = '|z'");
        assert_eq!(run("|a b c", "D"), "|");
        assert_eq!(run("|abc", "ddu"), "|abc");
        assert_eq!(run("a\nb|\nc", "dgg"), "|c");
        assert_eq!(run("|a b", "dtb"), "|b");
    }

    #[test]
    fn visual_and_insert() {
        assert_eq!(run("|abc def", "ved"), "| def");
        assert_eq!(run("|a\nb\nc", "Vjd"), "|c");
        assert_eq!(run("|a", "oxy\u{1b}"), "a\nx|y");
        assert_eq!(run("|a", "gc"), "-- |a");
    }

    #[test]
    fn an_insertion_is_one_undo_step() {
        assert_eq!(run("select |alpha, b", "ciwgamma ray\u{1b}u"), "select |alpha, b");
        assert_eq!(run("|a b", "i z z\u{1b}u"), "|a b");
        assert_eq!(run("|a b", "ox y z\u{1b}u"), "a |b");
        assert_eq!(run("|a b c", "cwx y\u{1b}w.u"), "x y |b c");
        // Separate changes stay separate.
        assert_eq!(run("|a b c", "xxu"), "| b c");
        assert_eq!(run("|a b", "ix\u{1b}iy\u{1b}u"), "|xa b");
        assert_eq!(run("|a b", "cwq r\u{1b}uU"), "q r| b");
    }

    #[test]
    fn case_operators_registers_and_numbers() {
        assert_eq!(run("se|lect a", "gUiw"), "|SELECT a");
        assert_eq!(run("AB| Cd", "guu"), "ab| cd");
        assert_eq!(run("|ab cd", "gUwwviwU"), "AB |CD");
        assert_eq!(run("|ab cd", "gUiww."), "AB |CD");
        assert_eq!(run("|a b c", "\"ayiwwyiw\"aP"), "a |ab c");
        assert_eq!(run("|a b c", "yiww\"_diwP"), "a |a c");
        assert_eq!(run("|ab", "\"ajx"), "|b");
        let bump = |s: &str, by| {
            let mut e = Editor::new(s);
            e.cur = 0;
            e.bump(by);
            e.text().to_string()
        };
        assert_eq!(bump("limit 99", 1), "limit 100");
        assert_eq!(bump("x = -1", 3), "x = 2");
        assert_eq!(bump("a-1", 1), "a-2");
        assert_eq!(bump("d 007", 1), "d 008");
        assert_eq!(bump("none", 1), "none");
    }

    #[test]
    fn survives_random_keys() {
        let keys: Vec<char> = "hjklwbeWBEmq@0$gGdcyvVpPxXDCoOiaIAu%{}fFtT;rJ~n*()'[]<>3\u{1b}\u{1b}".chars().collect();
        let mut seed = 7u64;
        let mut s = String::new();
        for _ in 0..40_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s.push(keys[(seed >> 33) as usize % keys.len()]);
        }
        for chunk in s.as_bytes().chunks(400) {
            run("sel|ect 'é', f(a, [1])\n\nfrom t -- ü\n", std::str::from_utf8(chunk).unwrap());
        }
    }
}
