//! Optional modal editing. Covers the motions, operators and text objects used
//! daily; anything unrecognised is ignored rather than guessed at.
use super::Editor;
use crate::sql::is_ident;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::ops::{Range, RangeInclusive};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
    Visual,
    VisualLine,
    VisualBlock,
}

#[derive(Default)]
pub struct Vim {
    pub on: bool,
    pub mode: Mode,
    flash: Vec<Range<usize>>,
    count: Option<usize>,
    op: Option<char>,
    /// First key of a two-key command: `g`, `f`, `t`, `r`, `i`, `a`, `z`.
    pend: Option<char>,
    reg: String,
    linewise: bool,
    /// Named registers, and the one chosen with `"` for the next command.
    regs: std::collections::HashMap<char, (String, bool)>,
    named: Option<char>,
    /// `3i` types the insertion three times.
    ins_count: usize,
    /// The last selection, for `gv`.
    seen: Option<Seen>,
    /// `$` in block mode: the block reaches the end of every line.
    to_end: bool,
    /// Edges of a block that is being repeated: its lines may be shorter.
    edges: Option<(usize, usize)>,
    /// Lines that repeat an insertion made in block mode, and its column;
    /// without one it goes to the end of each line.
    block_ins: Option<(Vec<usize>, Option<usize>, bool)>,
    /// First corner of that block, where the cursor ends up; after `c` it
    /// stays where the typing ended.
    corner: Option<usize>,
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
    /// The text a yank just took, for showing it once.
    pub fn flash(&mut self) -> Vec<Range<usize>> {
        std::mem::take(&mut self.flash)
    }
    /// What was yanked or deleted last.
    pub fn taken(&self) -> &str {
        self.reg.trim_start_matches(BLOCK)
    }
    pub fn visual(&self) -> bool {
        self.on && matches!(self.mode, Mode::Visual | Mode::VisualLine | Mode::VisualBlock)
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
            Mode::VisualBlock => "V-BLOCK",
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

/// A selection as lines and columns, which outlive edits: anchor, cursor, mode
/// and whether a block reached the line ends.
type Seen = ((usize, usize), (usize, usize), Mode, bool);

/// Marks text in a register as a block: its lines go below each other.
const BLOCK: char = '\u{16}';

impl Editor {
    pub fn vim_key(&mut self, k: KeyEvent) -> Out {
        if k.code == KeyCode::Esc {
            if self.vim.mode == Mode::Normal && self.vim.op.is_none() && self.vim.count.is_none() {
                return Out::Pass;
            }
            let was_insert = self.vim.mode == Mode::Insert;
            self.keep_selection();
            if let (true, Some(a)) = (was_insert, self.vim.ins_at.take())
                && let Some(s) = self.text.get(a..self.cur)
            {
                let s = s.to_string();
                self.spread(&s);
                self.vim.last = Some((std::mem::take(&mut self.vim.rec), Some(s)));
            }
            self.vim.block_ins = None;
            if let (true, Some((_, Some(s)))) = (was_insert && self.vim.ins_count > 1, self.vim.last.clone()) {
                let again = if self.vim.last.as_ref().is_some_and(|l| l.0.ends_with(['o', 'O'])) { format!("\n{s}") } else { s };
                self.insert(&again.repeat(self.vim.ins_count - 1));
            }
            self.vim.ins_count = 0;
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
                KeyCode::Char('v') => {
                    self.vim.to_end = self.goal == Some(usize::MAX);
                    if self.vim.mode == Mode::VisualBlock {
                        self.vim.mode = Mode::Normal;
                        self.anchor = None;
                    } else {
                        self.vim.mode = Mode::VisualBlock;
                        self.anchor = self.anchor.or(Some(self.cur));
                    }
                }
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
        // `r` repeats on an area, as every change to a block does.
        let area = self.area(c, self.vim.pend);
        self.vim.rec.push(c);
        let shape = self.selection().filter(|_| visual).map(|r| self.shape(r));
        self.keep_selection();
        let (steps, named) = (self.undo_mark(), self.vim.named);
        let times = self.vim.count.filter(|_| self.vim.op.is_none() && self.vim.pend.is_none() && matches!(c, 'i' | 'a' | 'I' | 'A' | 'o' | 'O'));
        let out = self.command(c);
        if named.is_some() && self.vim.op.is_none() && self.vim.pend.is_none() && self.vim.count.is_none() {
            self.vim.named = None;
        }
        self.clamp();
        if self.vim.mode == Mode::Insert {
            self.vim.ins_undo = Some(steps);
            self.vim.ins_count = times.unwrap_or(1);
        }
        // A change to a selection repeats on as much text from the cursor.
        if let Some(shape) = shape.flatten().filter(|_| !self.vim.replaying && !self.vim.visual()) {
            let op = match c {
                'x' => 'd',
                's' => 'c',
                c => c,
            };
            let keys = match (op, shape) {
                ('d' | 'c' | '>' | '<', (n, true)) => format!("{n}{op}{op}"),
                ('u' | 'U' | '~', (n, true)) => format!("{n}g{op}{op}"),
                ('d' | 'c', (n, false)) => format!("{op}{n}l"),
                ('u' | 'U' | '~', (n, false)) => format!("g{op}{n}l"),
                _ => String::new(),
            };
            if !keys.is_empty() && self.vim.mode == Mode::Insert {
                self.vim.ins_at = Some(self.cur);
                self.vim.rec = keys;
            } else if !keys.is_empty() {
                self.vim.last = Some((keys, None));
            }
        }
        if let Some(keys) = area.filter(|_| !self.vim.replaying && !self.vim.visual()) {
            if self.vim.mode == Mode::Insert {
                self.vim.ins_at = Some(self.cur);
                self.vim.rec = keys;
            } else if self.version != v0 {
                self.vim.last = Some((keys, None));
            }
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

    /// How to repeat a change to the selected area: its lines, its width (0
    /// reaches the line ends) and the command.
    fn area(&self, c: char, pend: Option<char>) -> Option<String> {
        let (a, line, end) = (self.anchor?, self.vim.mode == Mode::VisualLine, self.vim.to_end);
        let block = self.in_block();
        let op = match (pend, c) {
            (Some('r'), c) => format!("r{c}"),
            (None | Some('g'), 'D' | 'C') if block => c.to_lowercase().to_string(),
            (None | Some('g'), 'd' | 'x' | 'X' | 'c' | 's' | 'u' | 'U' | '~' | 'I' | 'A' | '>' | '<') if block => c.to_string(),
            _ => return None,
        };
        if !self.vim.visual() {
            return None;
        }
        let (l, m) = (self.line_of(a), self.line_of(self.cur));
        let (x, y) = (self.col_of(a), self.right_col(a).max(self.right_col(self.cur)));
        let width = if line || end || matches!(c, 'D' | 'C') && pend.is_none() { 0 } else { y - x.min(self.col_of(self.cur)) };
        Some(format!("{BLOCK}{} {width} {op}", l.abs_diff(m) + 1))
    }

    /// Selects an area from the cursor and runs its command.
    fn on_area(&mut self, keys: &str) {
        let mut it = keys.trim_start_matches(BLOCK).splitn(3, ' ');
        let mut n = || it.next().and_then(|x| x.parse::<usize>().ok()).unwrap_or(1);
        let (rows, width) = (n(), n());
        let (line, col) = (self.line_of(self.cur), self.col_of(self.cur));
        self.anchor = Some(self.cur);
        self.vim.mode = Mode::VisualBlock;
        self.vim.to_end = width == 0;
        let last = (line + rows - 1).min(self.line_count() - 1);
        self.vim.edges = Some((col, col + width.max(1)));
        self.cur = self.at_col(last, col);
        for c in it.next().unwrap_or("").chars() {
            self.command(c);
        }
        self.vim.edges = None;
    }

    /// Puts what was typed on the first line of a block on the others too.
    fn spread(&mut self, s: &str) {
        let Some((lines, col, pad)) = self.vim.block_ins.take() else { return };
        let end = self.cur;
        if !s.contains('\n') && !s.is_empty() {
            let edits: Vec<_> = lines.iter().filter_map(|&n| self.put_at(n, col, s, pad)).collect();
            self.replace_many(&edits);
        }
        self.cur = self.vim.corner.map_or(end, |p| self.next(p.min(self.text.len())));
    }

    /// Column after the character at `p`.
    fn right_col(&self, p: usize) -> usize {
        let n = self.next(p);
        if n > self.line(self.line_of(p)).end { self.col_of(p) + 1 } else { self.col_of(n).max(self.col_of(p) + 1) }
    }

    /// `.`: runs the last change again, including what was typed after it.
    fn repeat(&mut self) {
        let Some((keys, typed)) = self.vim.last.clone() else { return };
        self.vim.replaying = true;
        let steps = self.undo_mark();
        if keys.starts_with(BLOCK) {
            self.on_area(&keys);
        } else {
            for c in keys.chars() {
                self.command(c);
            }
        }
        if let Some(s) = typed.as_ref().filter(|_| self.vim.block_ins.is_some()) {
            self.insert(s);
            self.spread(s);
            self.cur = self.prev(self.cur).max(self.line(self.line_of(self.cur)).start);
            self.vim.mode = Mode::Normal;
        } else if let Some(s) = typed {
            if self.vim.mode == Mode::Insert {
                let digits = keys.trim_end_matches(['i', 'a', 'I', 'A', 'o', 'O']);
                let n = digits.parse().unwrap_or(1usize);
                let again = if keys.ends_with(['o', 'O']) { format!("\n{s}") } else { s.clone() };
                self.insert(&(s + &again.repeat(n - 1)));
                self.cur = self.prev(self.cur);
            }
            self.vim.mode = Mode::Normal;
        }
        self.join_undo(steps);
        self.vim.reset();
        self.clamp();
        self.vim.replaying = false;
    }

    pub fn in_block(&self) -> bool {
        self.anchor.is_some() && self.vim.on && self.vim.mode == Mode::VisualBlock
    }

    /// The part of each line inside the block, top to bottom.
    pub fn block(&self) -> Option<Vec<(usize, Range<usize>)>> {
        let (lines, cols) = self.block_area()?;
        Some(lines.map(|n| (n, self.at_col(n, cols.start)..self.at_col(n, cols.end))).collect())
    }

    /// The lines and columns of the block.
    pub fn block_area(&self) -> Option<(RangeInclusive<usize>, Range<usize>)> {
        let a = self.anchor.filter(|_| self.in_block())?;
        let (x, y) = (self.col_of(a), self.col_of(self.cur));
        let (lo, hi) = self.vim.edges.unwrap_or_else(|| (x.min(y), self.right_col(a).max(self.right_col(self.cur))));
        let hi = if self.vim.to_end { usize::MAX } else { hi };
        Some((self.line_of(a.min(self.cur))..=self.line_of(a.max(self.cur)), lo..hi))
    }

    /// The edit that inserts at a screen column of a line, or at its end. A line
    /// that is too short is filled up with spaces, or left alone.
    fn put_at(&self, line: usize, col: Option<usize>, s: &str, pad: bool) -> Option<(Range<usize>, String)> {
        let l = self.line(line);
        let long = self.col_of(l.end);
        let short = col.map_or(0, |c| c.saturating_sub(long));
        (short == 0 || pad).then(|| {
            let at = col.map_or(l.end, |c| self.at_col(line, c));
            (at..at, format!("{}{s}", " ".repeat(short)))
        })
    }

    /// Commands that act on a block. `None` leaves the key to the others.
    fn block_command(&mut self, c: char) -> Option<Out> {
        let rows = self.block()?;
        let rows_anchor = self.anchor?;
        let (first, last) = (rows[0].1.clone(), rows[rows.len() - 1].0);
        let left = rows.iter().map(|r| self.col_of(r.1.start)).max().unwrap_or(0);
        let lines: Vec<usize> = (rows[0].0..=last).collect();
        let each = |e: &mut Self, f: &dyn Fn(&str) -> String| {
            e.vim.mode = Mode::Normal;
            e.anchor = None;
            let edits: Vec<_> = rows.iter().map(|(_, r)| (r.clone(), f(&e.text[r.clone()]))).collect();
            e.grouped(|e| e.replace_many(&edits));
            e.cur = first.start;
        };
        let insert = |e: &mut Self, col: Option<usize>, pad: bool| {
            e.vim.mode = Mode::Insert;
            e.anchor = None;
            if let Some((r, s)) = e.put_at(lines[0], col, "", pad) {
                e.replace(r, &s);
            }
            e.cur = col.map_or(e.line(lines[0]).end, |c| e.at_col(lines[0], c));
            e.vim.ins_at = Some(e.cur);
            e.vim.corner = (c != 'c' && c != 's' && c != 'C').then_some(first.start);
            e.vim.rec.clear();
            e.vim.block_ins = Some((lines[1..].to_vec(), col, pad));
        };
        match c {
            '$' => {
                self.vim.to_end = true;
                return None;
            }
            'h' | 'l' | '0' | '^' | 'w' | 'b' | 'e' => {
                self.vim.to_end = false;
                return None;
            }
            'y' | 'd' | 'x' | 'c' | 's' | 'p' | 'P' | 'D' | 'C' | 'X' | 'Y' => {
                let put = matches!(c, 'p' | 'P').then(|| self.vim.reg.clone());
                let lines_put = self.vim.linewise;
                if matches!(c, 'D' | 'C') && !self.vim.to_end {
                    self.vim.to_end = true;
                    return self.block_command(c);
                }
                let taken: Vec<&str> = rows.iter().map(|r| &self.text[r.1.clone()]).collect();
                let taken = format!("{BLOCK}{}", taken.join("\n"));
                let out = Out::Yank(taken[1..].to_string());
                if matches!(c, 'y' | 'Y') {
                    self.vim.flash = rows.iter().map(|r| r.1.clone()).collect();
                }
                match self.vim.named.take() {
                    Some('_') => {}
                    Some(n) if n.is_alphanumeric() => _ = self.vim.regs.insert(n.to_ascii_lowercase(), (taken.clone(), false)),
                    _ => {}
                }
                if c != 'P' {
                    (self.vim.reg, self.vim.linewise) = (taken, false);
                }
                if matches!(c, 'y' | 'Y') {
                    self.vim.mode = Mode::Normal;
                    self.anchor = None;
                    self.cur = first.start;
                    return Some(out);
                }
                match put {
                    Some(s) if lines_put => {
                        // Whole lines go below the block.
                        let steps = self.undo_mark();
                        each(self, &|_| String::new());
                        let end = self.line(last).end;
                        self.replace(end..end, &format!("\n{}", s.strip_suffix('\n').unwrap_or(&s)));
                        self.cur = self.first_char(end + 1);
                        self.join_undo(steps);
                    }
                    Some(s) if !s.contains(['\n', BLOCK]) => each(self, &|_| s.clone()),
                    Some(s) => {
                        let steps = self.undo_mark();
                        each(self, &|_| String::new());
                        self.put_block(&s, 1, self.cur);
                        self.join_undo(steps);
                    }
                    None => each(self, &|_| String::new()),
                }
                if matches!(c, 'c' | 's' | 'C') {
                    insert(self, (!self.vim.to_end).then_some(left), false);
                }
                return Some(out);
            }
            'u' | 'U' | '~' => each(self, &|s| match c {
                'u' => s.to_lowercase(),
                'U' => s.to_uppercase(),
                _ => s.chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect(),
            }),
            'I' => {
                let at = self.vim.edges.map_or_else(|| self.col_of(rows_anchor).min(self.col_of(self.cur)), |e| e.0);
                insert(self, Some(at), false);
            }
            'A' => {
                let right = self.vim.edges.map_or_else(|| self.right_col(rows_anchor).max(self.right_col(self.cur)), |e| e.1);
                insert(self, (!self.vim.to_end).then_some(right), true);
            }
            '>' | '<' => {
                // From the left edge of the block on.
                let edits: Vec<_> = rows.iter().filter_map(|(n, r)| {
                    let rest = &self.text[r.start..self.line(*n).end];
                    let blank = rest.bytes().take_while(|b| *b == b' ').count();
                    match c {
                        '>' => (!rest.is_empty()).then(|| (r.start..r.start, "  ".to_string())),
                        _ => Some((r.start..r.start + blank.min(2), String::new())),
                    }
                }).collect();
                (self.vim.mode, self.anchor) = (Mode::Normal, None);
                self.grouped(|e| e.replace_many(&edits));
                self.cur = first.start;
            }
            '=' | 'S' | 'R' => {
                let r = self.line(lines[0]).start..self.line(last).end;
                return Some(self.operate(if c == '=' { c } else { 'c' }, r, true));
            }
            'O' => {
                let a = self.anchor?;
                let (x, y) = (self.col_of(a), self.col_of(self.cur));
                self.anchor = Some(self.at_col(self.line_of(a), y));
                self.cur = self.at_col(self.line_of(self.cur), x);
            }
            _ => return None,
        }
        Some(Out::Handled)
    }

    /// Pastes a block with its corner at `at`, one row under the other.
    fn put_block(&mut self, s: &str, n: usize, at: usize) {
        let rows: Vec<String> = s.trim_start_matches(BLOCK).split('\n').map(|r| r.repeat(n)).collect();
        let w = rows.iter().map(|r| crate::util::width(r)).max().unwrap_or(0);
        let (line, col) = (self.line_of(at), self.col_of(at));
        let end = self.text.len();
        let edits: Vec<_> = rows.iter().zip(line..).filter_map(|(row, n)| {
            if n >= self.line_count() {
                return Some((end..end, format!("\n{}{row}", " ".repeat(col))));
            }
            let inside = self.col_of(self.line(n).end) > col;
            let fill = if inside { w - crate::util::width(row) } else { 0 };
            self.put_at(n, Some(col), &format!("{row}{}", " ".repeat(fill)), true)
        }).collect();
        self.grouped(|e| e.replace_many(&edits));
        self.cur = self.at_col(line, col);
    }

    /// First character of the line at `p` that is not a space.
    fn first_char(&self, p: usize) -> usize {
        let l = self.line(self.line_of(p));
        l.start + self.text[l.clone()].len() - self.text[l].trim_start().len()
    }

    /// Turns a visual selection into an ordinary one, for commands from outside vim.
    pub fn plain_selection(&mut self) {
        if let Some(r) = self.selection().filter(|_| self.vim.visual()) {
            self.keep_selection();
            (self.anchor, self.cur, self.vim.mode) = (Some(r.start), r.end, Mode::Normal);
        }
    }

    fn keep_selection(&mut self) {
        if let (true, Some(a)) = (self.vim.visual(), self.anchor) {
            let at = |p: usize| (self.line_of(p), self.col_of(p));
            self.vim.seen = Some((at(a), at(self.cur), self.vim.mode, self.vim.to_end));
        }
    }

    /// Size of a selection: lines, or characters within one line.
    fn shape(&self, r: Range<usize>) -> Option<(usize, bool)> {
        let lines = self.line_of(r.end.max(r.start + 1) - 1) - self.line_of(r.start) + 1;
        match self.vim.mode {
            Mode::VisualLine => Some((lines, true)),
            Mode::VisualBlock => None,
            _ => (lines == 1).then(|| (self.text[r].chars().count(), false)),
        }
    }

    /// How many lines to join: those selected, which ends the selection, or `n`.
    fn joined(&mut self, n: usize) -> usize {
        let Some(r) = self.selection().filter(|_| self.vim.visual()) else { return n };
        self.vim.mode = Mode::Normal;
        self.anchor = None;
        self.cur = r.start;
        self.line_of(r.end.max(r.start + 1) - 1) - self.line_of(r.start) + 1
    }

    /// `J` and `gJ`: joins `n` lines from the cursor on.
    fn join(&mut self, n: usize, space: bool) {
        let line = self.line_of(self.cur);
        let l = self.line(line);
        let (mut end, mut open) = (l.end, !space || l.is_empty() || self.text[l].ends_with(' '));
        // Where the last two lines meet once all are joined.
        let (mut edits, mut gone, mut at) = (vec![], 0, self.cur);
        for next in line + 1..self.line_count().min(line + n.max(2)) {
            let nx = self.line(next);
            let s = &self.text[nx.clone()];
            let s = if space { s.trim_start() } else { s };
            let sep = if open || s.is_empty() || s.starts_with(')') { "" } else { " " };
            at = end - gone;
            gone += nx.end - s.len() - end - sep.len();
            edits.push((end..nx.end - s.len(), sep.to_string()));
            end = nx.end;
            if !s.is_empty() {
                open = !space || s.ends_with(' ');
            }
        }
        self.replace_many(&edits);
        self.cur = at;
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
        if let Some(out) = self.block_command(c) {
            return out;
        }
        let n = self.vim.count.unwrap_or(1);
        let cur = self.cur;
        if (matches!(c, 'm' | 'q' | '@' | '"') && self.vim.op.is_none()) || matches!(c, '\'' | '`') {
            self.vim.pend = Some(c);
            return Out::Handled;
        }
        if matches!(c, 'g' | 'f' | 't' | 'F' | 'T') || (matches!(c, 'i' | 'a') && (self.vim.op.is_some() || self.vim.visual())) || (c == 'r' && self.vim.op.is_none()) {
            self.vim.pend = Some(c);
            return Out::Handled;
        }
        if matches!(c, ';' | ',') {
            let Some((k, ch)) = self.vim.last_find else { return Out::Handled };
            let k = match (c, k.is_ascii_lowercase()) {
                (';', _) => k,
                (_, true) => k.to_ascii_uppercase(),
                _ => k.to_ascii_lowercase(),
            };
            // After `t` the cursor already touches its target.
            let near = match k {
                't' => self.text[self.next(cur)..].starts_with(ch),
                'T' => self.text[..cur].ends_with(ch),
                _ => false,
            };
            if let Some(r) = self.find_char(k, ch, n + usize::from(near)) {
                return self.apply_find(r);
            }
            self.vim.reset();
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
        if let (true, 'D' | 'X' | 'Y' | 'C' | 'S' | 'R', Some(r)) = (self.vim.visual(), c, self.selection()) {
            // Capitals take whole lines.
            let r = self.line(self.line_of(r.start)).start..self.line(self.line_of(r.end.max(r.start + 1) - 1)).end;
            return self.operate(match c { 'D' | 'X' => 'd', 'Y' => 'y', _ => 'c' }, r, true);
        }
        if matches!(c, 'd' | 'c' | 'y' | '>' | '<' | '=') || (self.vim.visual() && matches!(c, 'x' | 's' | 'u' | 'U' | '~')) {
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
            'o' if self.vim.visual() => {
                if let Some(a) = self.anchor.replace(cur) {
                    self.cur = a;
                }
            }
            'o' => {
                self.cur = l.end;
                self.newline();
                if let Some(e) = self.undo.last_mut() {
                    e.before = cur;
                }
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
            's' => return self.operate('c', cur..(0..n).fold(cur, |p, _| self.next(p).min(l.end)), false),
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
                if s.starts_with(BLOCK) && !self.vim.visual() {
                    self.vim.count = None;
                    let at = if c == 'p' { self.next(cur).min(l.end) } else { cur };
                    self.put_block(&s, n, at);
                    return Out::Handled;
                }
                let s = s.trim_start_matches(BLOCK).repeat(n);
                if let Some(r) = self.selection().filter(|_| self.vim.visual()) {
                    // Takes the place of the selection, which `p` keeps for the next paste.
                    let lines = self.vim.mode == Mode::VisualLine;
                    let old = self.text[r.clone()].to_string();
                    let body = s.strip_suffix('\n').filter(|_| linewise).unwrap_or(&s);
                    let new = if linewise && !lines { format!("\n{body}\n") } else { body.to_string() };
                    self.vim.reset();
                    self.vim.mode = Mode::Normal;
                    self.anchor = None;
                    let at = r.start;
                    self.replace(r, &new);
                    self.cur = if linewise { self.first_char((at + usize::from(!lines)).min(self.text.len())) } else if lines { at } else { self.prev(at + new.len()).max(at) };
                    if c == 'p' {
                        (self.vim.reg, self.vim.linewise) = if lines { (old + "\n", true) } else { (old, false) };
                    }
                    return Out::Handled;
                }
                if linewise {
                    let body = s.strip_suffix('\n').unwrap_or(&s).to_string();
                    if c == 'p' {
                        self.replace(l.end..l.end, &format!("\n{body}"));
                        self.cur = self.first_char(l.end + 1);
                    } else {
                        self.replace(l.start..l.start, &format!("{body}\n"));
                        self.cur = self.first_char(l.start);
                    }
                } else if !s.is_empty() {
                    let at = if c == 'p' { self.next(cur).min(l.end) } else { cur };
                    self.replace(at..at, &s);
                    self.cur = self.prev(self.cur);
                }
            }
            'u' | 'U' => {
                let old = self.text.clone();
                (0..n).for_each(|_| if c == 'u' { self.undo() } else { self.redo() });
                // A change to several lines leaves the cursor on the first of them.
                let same = old.bytes().zip(self.text.bytes()).take_while(|(a, b)| a == b).count();
                let at = (0..=same.min(self.text.len())).rev().find(|&i| self.text.is_char_boundary(i)).unwrap_or(0);
                if old != self.text && self.line_of(at) < self.line_of(self.cur) {
                    self.cur = at;
                }
            }
            'K' | ':' => return Out::Go(c),
            'J' => {
                let n = self.joined(n);
                self.join(n, true);
            }
            '~' => {
                let e = (0..n).fold(cur, |p, _| self.next(p).min(l.end));
                let s: String = self.text[cur..e].chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect();
                self.replace(cur..e, &s);
            }
            'H' => self.go(self.line(self.top.min(self.line_count() - 1)).start, self.vim.visual()),
            'M' | 'L' => {
                let page = self.page.min(self.line_count().saturating_sub(self.top)).max(1);
                let n = if c == 'L' { page - 1 } else { (page - 1) / 2 };
                self.go(self.line((self.top + n).min(self.line_count() - 1)).start, self.vim.visual());
            }
            'n' => _ = self.find(false, false),
            'N' => _ = self.find(true, false),
            '*' | '#' => {
                // The word at the cursor, or the next one on the line.
                let Some(at) = (cur..l.end).find(|&i| is_ident(self.text.as_bytes()[i])) else { return Out::Handled };
                self.search = self.text[self.word_at(at)].to_string();
                self.word = Some(self.search.clone());
                if c == '#' {
                    self.cur = self.word_at(at).start;
                }
                self.find(c == '#', false);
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
                if let Some(out) = self.block_command(c) {
                    return out;
                }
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
                    if self.vim.op.is_some() {
                        return self.apply(m.min(cur)..m.max(cur), p == '\'');
                    }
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
            ('g', 'e') => {
                // End of the word before.
                let b = self.text.as_bytes();
                let mut p = cur;
                for _ in 0..n {
                    let start = |i: usize| b[i].is_ascii_whitespace() || (i + 1 < b.len() && (b[i + 1].is_ascii_whitespace() || is_ident(b[i]) != is_ident(b[i + 1])));
                    p = (0..p).rev().find(|&i| !b[i].is_ascii_whitespace() && start(i)).unwrap_or(0);
                }
                if self.vim.op.is_some() {
                    return self.apply(p..self.next(cur), false);
                }
                return self.apply(p..cur, false);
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
                    return self.apply_find(r);
                }
                self.vim.reset();
            }
            ('r', _) if self.vim.visual() => {
                let rows = self.block().unwrap_or_else(|| self.selection().map(|r| (0, r)).into_iter().collect());
                self.vim.reset();
                self.vim.mode = Mode::Normal;
                self.anchor = None;
                let at = rows.first().map_or(cur, |r| r.1.start);
                let edits: Vec<_> = rows.into_iter().map(|(_, r)| {
                    let s = self.text[r.clone()].chars().map(|x| if x == '\n' { x } else { c }).collect();
                    (r, s)
                }).collect();
                self.grouped(|e| e.replace_many(&edits));
                self.cur = at;
            }
            ('r', _) => {
                let l = self.line(self.line_of(cur));
                let e = (0..n).fold(cur, |p, _| self.next(p).min(l.end));
                // With too few characters left vim changes none.
                if self.text[cur..e].chars().count() == n {
                    self.replace(cur..e, &c.to_string().repeat(n));
                    self.cur = self.prev(cur + c.len_utf8() * n);
                }
                self.vim.reset();
            }
            ('g', 'J') => {
                self.vim.reset();
                let n = self.joined(n);
                self.join(n, false);
            }
            ('g', 'v') => {
                self.vim.reset();
                if let Some((a, z, m, end)) = self.vim.seen {
                    let at = |(l, c): (usize, usize)| self.at_col(l.min(self.line_count() - 1), c);
                    (self.anchor, self.cur, self.vim.mode, self.vim.to_end) = (Some(at(a)), at(z), m, end);
                }
            }
            ('i' | 'a', _) => {
                if let Some(r) = self.object(p == 'a', c, n) {
                    if self.vim.visual() {
                        self.anchor = Some(r.start);
                        self.cur = self.prev(r.end).max(r.start);
                        if c == 'p' {
                            self.vim.mode = Mode::VisualLine;
                            self.cur = self.line(self.line_of(r.end)).start;
                        }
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
                if self.vim.op.is_some() && t == line {
                    // There is no such line, so nothing happens.
                    self.vim.reset();
                    return Some((self.cur..self.cur, false));
                }
                if self.vim.op.is_none() {
                    self.vertical(t as isize - line as isize, self.vim.visual());
                    self.vim.count = None;
                    return Some((self.cur..self.cur, false));
                }
                (self.line(line.min(t)).start..self.line(line.max(t)).end, true)
            }
            // `cw` stops at the end of the word instead of eating the space.
            'w' if self.vim.op == Some('c') => ranged(self.word_end(cur, n).max(self.next(cur).min(l.end))),
            'w' => {
                let to = rep(&|p| self.word_right(p));
                // An operator never takes the line break after the last word.
                if self.vim.op == Some('d') && l.is_empty() {
                    return Some((cur..self.next(cur), false));
                }
                let word = self.text[..to].trim_end().len().max(self.next(cur).min(l.end)).max(cur);
                ranged(if self.vim.op.is_some() && self.text[word.min(to)..to].contains('\n') { word } else { to })
            }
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
                // Over the blank lines at hand, then to the next one.
                let mut t = Some(line);
                for _ in 0..n {
                    t = t.and_then(|t| if c == '}' { (t..=last).skip_while(|&i| blank(i)).find(|&i| blank(i)) } else { (0..=t).rev().skip_while(|&i| blank(i)).find(|&i| blank(i)) });
                }
                ranged(t.map_or(if c == '}' { self.text.len() } else { 0 }, |t| self.line(t).start))
            }
            '%' => {
                let at = (cur..l.end).find(|&i| b"()[]".contains(&self.text.as_bytes()[i]) && self.matching(i).is_some_and(|m| m.0 == i))?;
                let p = self.matching(at)?.1;
                if self.vim.op.is_some() { (cur.min(p)..cur.max(p) + 1, false) } else { ranged(p) }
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

    /// The spaces after a text object, or else those before it.
    fn with_space(&self, a: usize, z: usize, l: &Range<usize>) -> (usize, usize) {
        let b = self.text.as_bytes();
        let end = (z..l.end).take_while(|&i| b[i].is_ascii_whitespace()).last().map_or(z, |i| i + 1);
        if end > z {
            return (a, end);
        }
        let from = (l.start..a).rev().take_while(|&i| b[i].is_ascii_whitespace()).last().unwrap_or(a);
        // Indentation belongs to the line, not to its first word.
        (if from == l.start { a } else { from }, z)
    }

    fn object(&self, around: bool, c: char, n: usize) -> Option<Range<usize>> {
        let b = self.text.as_bytes();
        let cur = self.cur;
        match c {
            'w' | 'W' => {
                let l = self.line(self.line_of(cur));
                let class = |i: usize| if b[i].is_ascii_whitespace() { 0 } else if c == 'W' || is_ident(b[i]) { 1 } else { 2 };
                if cur >= l.end {
                    return None;
                }
                let run = |i: usize| (i..l.end).take_while(|&j| class(j) == class(i)).last().map_or(i, |j| j + 1);
                let mut a = (l.start..cur).rev().take_while(|&i| class(i) == class(cur)).last().unwrap_or(cur);
                let mut z = run(cur);
                // On spaces `aw` takes them and the word after.
                let blank = class(cur) == 0;
                for i in 0..n {
                    if i > 0 {
                        z = run(z);
                    }
                    if around && (blank || (z < l.end && class(z) == 0)) {
                        z = run(z);
                    } else if around && i + 1 == n {
                        (a, z) = self.with_space(a, z, &l);
                    }
                }
                Some(a..z)
            }
            '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B' => {
                let (o, cl) = match c {
                    '[' | ']' => (b'[', b']'),
                    '{' | '}' | 'B' => (b'{', b'}'),
                    _ => (b'(', b')'),
                };
                let mut d = 0isize;
                let s = (0..=cur.min(b.len().checked_sub(1)?)).rev().find(|&i| {
                    if b[i] == cl && i != cur {
                        d += 1;
                    } else if b[i] == o {
                        d -= 1;
                    }
                    // `2i(` means the pair around this one.
                    d < 1 - n as isize
                });
                // Outside any pair, the next one on the line will do.
                let s = s.or_else(|| (n == 1).then_some(()).and_then(|()| (cur..self.line(self.line_of(cur)).end).find(|&i| b[i] == o)))?;
                // A bracket inside a string has no partner of its own.
                let e = self.matching(s).map(|m| m.1).filter(|&e| e > s)?;
                Some(if around { s..e + 1 } else { s + 1..e })
            }
            '\'' | '"' | '`' => {
                let l = self.line(self.line_of(cur));
                let q: Vec<usize> = (l.start..l.end).filter(|&i| b[i] == c as u8).collect();
                let p = q.as_chunks::<2>().0.iter().find(|p| p[1] >= cur)?;
                Some(if around {
                    let (a, z) = self.with_space(p[0], p[1] + 1, &l);
                    a..z
                } else {
                    p[0] + 1..p[1]
                })
            }
            'p' => {
                let blank = |i: usize| self.text[self.line(i)].trim().is_empty();
                let (l, lines) = (self.line_of(cur), self.line_count());
                // Paragraphs and the blank lines between them take turns.
                let first = |i: usize| (0..=i).rev().take_while(|&k| blank(k) == blank(i)).last().unwrap_or(i);
                let end = |i: usize| (i..lines).take_while(|&k| blank(k) == blank(i)).last().unwrap_or(i);
                let (mut a, mut z) = (first(l), end(l));
                for _ in 1..if around { 2 * n } else { n } {
                    if z + 1 < lines {
                        z = end(z + 1);
                    } else if around && a > 0 && !blank(a) {
                        // Without blank lines below, `ap` takes those above.
                        a = first(a - 1);
                    }
                }
                Some(self.line(a).start..self.line(z).end)
            }
            _ => None,
        }
    }

    /// Moves, extends the selection, or runs the pending operator.
    fn apply(&mut self, r: Range<usize>, line: bool) -> Out {
        if let Some(op) = self.vim.op {
            let r = if line { self.line(self.line_of(r.start)).start..self.line(self.line_of(r.end)).end } else { r };
            // A paragraph motion that stops at a line start leaves that line alone.
            let from = self.line(self.line_of(r.start)).start;
            if !line && self.vim.rec.ends_with(['{', '}']) && r.end == self.line(self.line_of(r.end)).start && from < self.line(self.line_of(r.end)).start {
                let whole = self.text[from..r.start].trim().is_empty();
                return self.operate(op, if whole { from } else { r.start }..r.end - 1, whole);
            }
            return self.operate(op, r, line);
        }
        let to = if r.start == self.cur { r.end } else { r.start };
        if to != self.cur {
            self.go(to, self.vim.visual());
        }
        self.vim.count = None;
        if self.vim.rec.ends_with('$') {
            // `j` and `k` stay at the line ends.
            self.goal = Some(usize::MAX);
        }
        Out::Handled
    }

    /// Forward finds end after a character; the cursor rests on it.
    fn apply_find(&mut self, r: Range<usize>) -> Out {
        let r = if self.vim.op.is_none() && r.start == self.cur { r.start..self.prev(r.end).max(r.start) } else { r };
        self.apply(r, false)
    }

    fn operate(&mut self, op: char, r: Range<usize>, line: bool) -> Out {
        self.vim.reset();
        let was_visual = self.vim.visual();
        self.vim.mode = Mode::Normal;
        self.anchor = None;
        if op == '=' {
            self.cur = self.first_char(r.start);
            return Out::Go('=');
        }
        if matches!(op, '>' | '<') {
            let n = self.line_of(r.start);
            self.anchor = Some(r.start);
            self.cur = r.end;
            if op == '>' { self.indent() } else { self.outdent() }
            self.anchor = None;
            self.cur = self.first_char(self.line(n).start);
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
                // A plain `p` pastes whatever was taken last.
                (self.vim.reg, self.vim.linewise) = e.clone();
            }
            _ => (self.vim.reg, self.vim.linewise) = (taken, line),
        }
        match op {
            'y' => {
                self.vim.flash = vec![r.clone()];
                if was_visual || !line {
                    self.cur = r.start;
                } else if r.start < self.line(self.line_of(self.cur)).start {
                    let col = self.cur - self.line(self.line_of(self.cur)).start;
                    let first = self.line(self.line_of(r.start));
                    let p = (first.start + col).min(first.end);
                    self.cur = (first.start..=p).rev().find(|&i| self.text.is_char_boundary(i)).unwrap_or(first.start);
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
        keys.chars().for_each(|c| press(&mut e, c));
        let mut s = e.text().to_string();
        s.insert(e.cur, '|');
        s
    }
    fn press(e: &mut Editor, c: char) {
        let k = if c == '\u{1b}' { KeyEvent::from(KeyCode::Esc) } else if c == '\u{16}' { KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL) } else { KeyEvent::from(KeyCode::Char(c)) };
        if let Out::Pass = e.vim_key(k)
            && let KeyCode::Char(c) = k.code
        {
            e.type_char(c);
        }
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
        assert_eq!(run("|a b", "ox y z\u{1b}u"), "|a b");
        assert_eq!(run("|a b c", "cwx y\u{1b}w.u"), "x y |b c");
        // Separate changes stay separate.
        assert_eq!(run("|a b c", "xxu"), "| b c");
        assert_eq!(run("|a b", "ix\u{1b}iy\u{1b}u"), "|xa b");
        assert_eq!(run("|a b", "cwq r\u{1b}uU"), "q r| b");
    }

    /// Runs the same keys here and in the real vim, and lists every difference.
    /// Needs `vim`: cargo test vim_parity -- --ignored --nocapture
    #[test]
    #[ignore]
    fn vim_parity() {
        let text = "select a.id, (beta + 12) as total\nfrom shop.orders o\n  where x = 'it is' and y > 3\n\ngroup by 1, 2\nlimit 100";
        let keys = "w|ww|www|wwww|b|e|ee|ge|W|WW|E|wwB|$|0|^|j^|2w|3e|jj|G|gg|2G|fa|2fa|ta|f,;|f,,|ta;|ta;;|2fa,|Fs|$Fa;|$Ta;|vfad|vtad|fawwww|dfa;|daWjdiW|dap.|gvd|vjgJ|2gJ|di(|ci(z\u{1b}|jjdi'|vip|yap|f(%|}|j}|G{|x|3x|X|$X|dw|d2w|2dw|dW|de|db|wdb|wwdiw|wwdaw|diw|daw|ciwz\u{1b}|cwz\u{1b}|cwz\u{1b}w.|ccz\u{1b}|Cz\u{1b}|Sz\u{1b}|sz\u{1b}|3sz\u{1b}|D|dd|2dd|dj|jdk|dG|jdgg|d}|d$|d0|wd0|wd^|yyp|yyP|2yyp|yy2p|yyjp|yiwP|yiwwP|ywwP|yw$p|ddp|xp|dwwP|dwu|dwuU|dd.|x..|3x.|J|2J|3J|jJ|~|3~|rz|3rz|f(di(|f(da(|f(ci(z\u{1b}|f(wdi(|f(wyi(P|jjf'di'|jjf'da'|jjf'ci'z\u{1b}|jjwdi'|dip|dap|yipP|vd|vwd|vey$p|veU|vjd|Vd|Vjd|VjJ|Vyp|viwd|vawd|vi(d|vjy|v$d|vGd|ved.|ox\u{1b}|Ox\u{1b}|Ax\u{1b}|Ix\u{1b}|jjIx\u{1b}|jjAx\u{1b}|ax\u{1b}|ix\u{1b}|3ix\u{1b}|3Ax\u{1b}|2ox\u{1b}|ix\u{1b}.|Ax\u{1b}j.|ox\u{1b}.|gUiw|guiw|g~iw|gUU|guu|g~~|gUw|gU$|gUj|wgUaw|gUiww.|>>|jj>>|jj<<|>j|2>>|\"ayiww\"aP|\"ayiwwP|\"ayw\"Ayw$\"ap|yiww\"_diwP|yiwwviwp|yiwwviwPwviwP|yyjVp|yiwwviwpwviwp|yiwVp|yyviwp|ddP|dt,|dT |df,|dF |$dFt|ct,z\u{1b}|yt,P|cf,z\u{1b}|dfa.|c$z\u{1b}|cGz\u{1b}|cjz\u{1b}|cwz\u{1b}u|oa b\u{1b}u|xxxu|xxx2u|xuU|majjd'a|majj`a|wmajd`a|*|#|*N|jdd'.|ylp|3l|3lx|10l|10lx|jjjx|jjjdd|jjjdw|jjjiq\u{1b}|jjjJ|GJ|Gdd|Gddp|Go\u{1b}|Gox\u{1b}|jwdiw|jwdaw|j$daw|$diw|$dw|$x|jD|j$p|r1|wwwwr[|dE|dB|WdB|cWz\u{1b}|cEz\u{1b}|yWP|dl|dh|ldh|5dd|G5dd|d5j|vlly$p|vjjd|VGd|gv|vey0gvd|viwovd|H|L|gJ|ggVGd|wyw$p|yb|wybP|y$P|y0|wy0P|yj|jyk|yG|P|p|cc\u{1b}|jjccz\u{1b}|jjSz\u{1b}|jjoz\u{1b}|jjOz\u{1b}";
        // Everyday sequences, one per line.
        let more = include_str!("parity.txt").replace("<Esc>", "\u{1b}").replace("<C-v>", "\u{16}");
        let keys = format!("{keys}|{}", more.trim().replace('\n', "|"));
        let keys: Vec<&str> = keys.split('|').collect();
        let dir = tempfile::tempdir().unwrap();
        let (script, out) = (dir.path().join("t.vim"), dir.path().join("out"));
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\u{1b}', "\\<Esc>").replace('\u{16}', "\\<C-v>"));
        let lines: Vec<String> = text.split('\n').map(quote).collect();
        let mut v = String::from("set nocp ai sw=2 et nosol nojs cpo-=_\nset iskeyword=@,48-57,_\nlet o=[]\n");
        for k in &keys {
            v += &format!("enew!\nsetlocal ai\ncall setline(1, [{}])\nset ul=1000\nlet &ul=&ul\ncall cursor(1,1)\nlet @/=''\nlet @a=''\nlet @\"=''\nsilent! exe \"normal! {}\"\ncall add(o, json_encode([line('.'), col('.'), getline(1,'$')]))\n", lines.join(","), quote(k).trim_matches('"').replace("\\\\\"", "\\\""));
        }
        v += &format!("call writefile(o, '{}')\nqa!\n", out.display());
        std::fs::write(&script, v).unwrap();
        std::process::Command::new("vim").args(["-Nu", "NONE", "-es", "-S"]).arg(&script).status().unwrap();
        let real = std::fs::read_to_string(out).unwrap();
        let mut bad = 0;
        for (k, r) in keys.iter().zip(real.lines()) {
            let v: serde_json::Value = serde_json::from_str(r).unwrap();
            let ls: Vec<&str> = v[2].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
            let (l, c) = (v[0].as_u64().unwrap() as usize - 1, v[1].as_u64().unwrap() as usize - 1);
            let at = ls[..l].iter().map(|l| l.len() + 1).sum::<usize>() + c;
            let mut want = ls.join("\n");
            want.insert(at.min(want.len()), '|');
            let got = run(&format!("|{text}"), k);
            if got != want {
                bad += 1;
                let same = got.replace('|', "") == want.replace('|', "");
                println!("{:12} {}\n   vim {:?}\n   bqx {:?}", k.replace('\u{1b}', "␛"), if same { "cursor" } else { "TEXT" }, want, got);
            }
        }
        println!("{bad} of {} differ", keys.len());
    }

    #[test]
    fn pasting_over_a_selection_replaces_it() {
        assert_eq!(run("|alpha, (beta + 1)", "yiwwwwviwp"), "alpha, (alph|a + 1)");
        assert_eq!(run("|a b c", "yiwwviwpwviwp"), "a a |b");
        assert_eq!(run("|a b c", "yiwwviwPwviwP"), "a a |a");
        assert_eq!(run("|one\ntwo\nthree", "yyjVp"), "one\n|one\nthree");
        assert_eq!(run("|a b", "yiwwviwpu"), "a |b");
        assert_eq!(run("|foo.bar", "viwod"), "|.bar");
        assert_eq!(run("|foo bar", "ve\u{1b}gvd"), "| bar");
        assert_eq!(run("|foo bar", "ved."), "|r");
        assert_eq!(run("|a b", "\"ayiwwP"), "a |ab");
    }

    #[test]
    fn blocks() {
        assert_eq!(run("|ab\ncd\nef", "\u{16}jjd"), "|b\nd\nf");
        assert_eq!(run("|ab\ncd\nef", "\u{16}jjI- \u{1b}"), "|- ab\n- cd\n- ef");
        assert_eq!(run("|ab\ncd\nef", "\u{16}jjI- \u{1b}u"), "|ab\ncd\nef");
        assert_eq!(run("|a\nbcd\ne", "\u{16}jj$A,\u{1b}"), "|a,\nbcd,\ne,");
        assert_eq!(run("|ab\ncd", "\u{16}jcxy\u{1b}"), "x|yb\nxyd");
        assert_eq!(run("|ab\ncd", "\u{16}jy$p"), "ab|a\ncdc");
        assert_eq!(run("|ab\ncd", "\u{16}jlr-"), "|--\n--");
        assert_eq!(run("|ab", "viwr-"), "|--");
        // `.` works on as large a block, and `gv` finds it after an edit.
        assert_eq!(run("|ab\ncd\nef\ngh", "\u{16}jd2j."), "b\nd\n|f\nh");
        assert_eq!(run("|ab\ncd\nef\ngh", "\u{16}jI- \u{1b}2j."), "- ab\n- cd\n|- ef\n- gh");
        assert_eq!(run("|ab\ncd", "\u{16}jI- \u{1b}gvld"), "|ab\ncd");
        assert_eq!(run("|a\nbcd\ne", "$\u{16}jjA,\u{1b}"), "|a,\nbcd,\ne,");
        assert_eq!(run("|ab\ncd", "\u{16}jgU"), "|Ab\nCd");
        assert_eq!(run("a|b\nc\ndef", "\u{16}jj>"), "a|  b\nc\nd  ef");
        assert_eq!(run("a|   b\na b\na  b", "\u{16}jj<"), "a| b\nab\nab");
        assert_eq!(run("|ab\ncd\nef", "\u{16}jjdu"), "|ab\ncd\nef");
        // A block pasted past the end makes new lines.
        assert_eq!(run("|ab\ncd\nef", "\u{16}jjyG$p"), "ab\ncd\nef|a\n  c\n  e");
        assert_eq!(run("|a\n  b\n\n  )\nc ", "5J"), "a b)| c ");
        assert_eq!(run("|a\n  b\n\nc", "3gJ"), "a  |b\nc");
        assert_eq!(run("|ab\ncd", "yy\u{16}jpu"), "|ab\ncd");
        assert_eq!(run("a|bc\nabc\nabc\n\n", "\u{16}jxjj."), "ac\nac\na|c\n\n");
        assert_eq!(run("a|\u{4e2d}b\na\u{4e2d}b", "\u{16}jA-\u{1b}"), "a|\u{4e2d}-b\na\u{4e2d}-b");
    }

    /// Commands on many lines read the tokens once.
    #[test]
    fn blocks_keep_the_tokens() {
        let sql = "select a, /* x\n  (b; @p) */ 'c'\n)\n( from t; -- '\n   where\n\n'''x\ny''' = 1;";
        for keys in ["jjd", "4jI-- \u{1b}", "6j$A'\u{1b}", "4j>", "5j<", "3jr;", "3jr'", "2jI'\u{1b}jj.", "4jc/*\u{1b}", "3jy$p", "6jI(\u{1b}u", "3j~"] {
            let mut e = Editor::new(sql);
            e.cur = 0;
            e.vim.on = true;
            e.vim.mode = Mode::Normal;
            for c in std::iter::once('\u{16}').chain(keys.chars()) {
                press(&mut e, c);
            }
            assert_eq!(e.toks, crate::sql::lex(&e.text), "{keys}: {}", e.text);
            assert_eq!(e.semicolons, e.toks.iter().filter(|t| t.text(&e.text) == ";").count(), "{keys}");
            assert_eq!(e.lines, std::iter::once(0).chain(e.text.match_indices('\n').map(|m| m.0 + 1)).collect::<Vec<_>>(), "{keys}");
        }
    }

    #[test]
    fn insertions_take_a_count() {
        assert_eq!(run("|x", "3iab\u{1b}"), "ababa|bx");
        assert_eq!(run("|x", "2iab\u{1b}u"), "|x");
        assert_eq!(run("|x", "2oy\u{1b}"), "x\ny\n|y");
        assert_eq!(run("|x", "2ia\u{1b}."), "aa|aax");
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
