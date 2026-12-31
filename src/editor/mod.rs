//! Text editor model. One `String` holds the buffer so byte offsets are shared
//! with the lexer, completion and error positions. Every change goes through
//! `replace`, which makes undo exact by construction.
pub mod vim;
use crate::sql::{self, Token, is_ident};
use crate::util::width;
use std::cell::Cell;
use std::ops::Range;
use std::time::Instant;
use unicode_segmentation::GraphemeCursor;

struct Edit {
    at: usize,
    removed: String,
    inserted: String,
    before: usize,
    /// Where the cursor goes when this is done again, unless behind it.
    after: Option<usize>,
    group: u32,
}

/// An answer for one version of the text and one place of the cursor.
type Kept<T> = Cell<Option<(u64, usize, T)>>;

pub struct Editor {
    text: String,
    lines: Vec<usize>,
    toks: Vec<Token>,
    semicolons: usize,
    params: usize,
    /// Every key and frame asks for these several times: the statement, and the
    /// name of the CTE around the cursor.
    stmt: Kept<(usize, usize)>,
    cte: Kept<Option<Token>>,
    pub cur: usize,
    pub anchor: Option<usize>,
    goal: Option<usize>,
    pub top: usize,
    /// Rows of the top line scrolled away, for a line taller than the view.
    pub skip: usize,
    /// Width at which long lines wrap; 0 before the first frame.
    pub wrap: usize,
    /// What each row on screen shows, from the last frame.
    pub rows: Vec<Range<usize>>,
    /// Bumped on every change; debounced work keys off it.
    pub version: u64,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    group: u32,
    last: Instant,
    pub search: String,
    /// Set by `*`: a search for this text matches whole words only.
    word: Option<String>,
    pub vim: vim::Vim,
    pub page: usize,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new("")
    }
}

impl Editor {
    pub fn new(text: &str) -> Self {
        let mut e = Self {
            text: String::new(),
            lines: vec![0],
            toks: vec![],
            semicolons: 0,
            params: 0,
            stmt: Cell::new(None),
            cte: Cell::new(None),
            cur: 0,
            anchor: None,
            goal: None,
            top: 0,
            skip: 0,
            wrap: 0,
            rows: vec![],
            version: 1,
            undo: vec![],
            redo: vec![],
            group: 0,
            last: Instant::now(),
            search: String::new(),
            word: None,
            vim: vim::Vim::default(),
            page: 20,
        };
        e.splice(0..0, &normalise(text));
        e
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn toks(&self) -> &[Token] {
        &self.toks
    }
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
    pub fn semicolons(&self) -> usize {
        self.semicolons
    }
    pub fn has_params(&self) -> bool {
        self.params > 0
    }
    /// Name of the CTE around the cursor, and where it is defined.
    pub fn cte(&self) -> Option<(&str, usize)> {
        let at = (self.version, self.cur);
        let t = match self.cte.get() {
            Some((v, c, t)) if (v, c) == at => t,
            _ => {
                let t = sql::cte_at(&self.text, &self.toks, self.statement(), self.cur);
                self.cte.set(Some((at.0, at.1, t)));
                t
            }
        }?;
        Some((t.text(&self.text).trim_matches('`'), t.start))
    }

    /// Replaces text, and brings the lines and tokens up to date.
    fn splice(&mut self, r: Range<usize>, s: &str) -> String {
        let removed = self.text[r.clone()].to_string();
        self.text.replace_range(r.clone(), s);
        let end = r.start + s.len();
        let (a, b) = (self.lines.partition_point(|&l| l <= r.start), self.lines.partition_point(|&l| l <= r.end));
        if end != r.end {
            self.lines[b..].iter_mut().for_each(|l| *l = *l + end - r.end);
        }
        self.lines.splice(a..b, s.match_indices('\n').map(|(i, _)| r.start + i + 1));
        let (gone, now) = sql::relex(&self.text, &mut self.toks, r.clone(), end);
        let (text, old) = (self.text.as_bytes(), removed.as_bytes());
        for t in gone {
            let first = match t.start {
                p if p < r.start => text[p],
                p => *old.get(p - r.start).unwrap_or_else(|| &text[p + end - r.end]),
            };
            self.semicolons -= usize::from(first == b';' && t.kind == sql::Kind::Punct);
            self.params -= usize::from(t.kind == sql::Kind::Param);
        }
        for t in &self.toks[now] {
            self.semicolons += usize::from(text[t.start] == b';' && t.kind == sql::Kind::Punct);
            self.params += usize::from(t.kind == sql::Kind::Param);
        }
        removed
    }

    /// Byte range of a line without its newline.
    pub fn line(&self, n: usize) -> Range<usize> {
        let a = self.lines[n];
        a..self.lines.get(n + 1).map_or(self.text.len(), |e| e - 1)
    }
    pub fn line_of(&self, pos: usize) -> usize {
        self.lines.partition_point(|&s| s <= pos) - 1
    }
    /// Display column of a byte offset.
    pub fn col_of(&self, pos: usize) -> usize {
        width(&self.text[self.lines[self.line_of(pos)]..pos])
    }
    /// The screen rows of a line. Long lines break after a space when they can.
    pub fn segments(&self, line: usize) -> Vec<Range<usize>> {
        let l = self.line(line);
        let w = self.wrap;
        if w < 8 || l.len() <= w {
            return vec![l];
        }
        let mut out = vec![];
        // One line can be a whole file, and its letters are nearly always ASCII.
        let b = self.text.as_bytes();
        if b[l.clone()].iter().all(|c| (b' '..=b'~').contains(c)) {
            let mut a = l.start;
            while l.end - a > w {
                let cut = a + memchr::memrchr(b' ', &b[a..a + w]).map_or(w, |i| i + 1);
                out.push(a..cut);
                a = cut;
            }
            out.push(a..l.end);
            return out;
        }
        let (mut a, mut used, mut space) = (l.start, 0, None);
        for (i, c) in self.text[l.clone()].char_indices().map(|(i, c)| (l.start + i, c)) {
            let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if used + cw > w {
                let cut = space.filter(|&s| s > a).unwrap_or(i);
                out.push(a..cut);
                a = cut;
                used = width(&self.text[a..i]);
                space = None;
            }
            used += cw;
            if c == ' ' {
                space = Some(i + 1);
            }
        }
        out.push(a..l.end);
        out
    }

    /// Index of the segment holding `p`.
    fn seg_of(segs: &[Range<usize>], p: usize) -> usize {
        segs.iter().position(|s| p < s.end).unwrap_or(segs.len() - 1)
    }

    /// Screen rows the whole text takes, counting at most `max`.
    pub fn height(&self, max: usize) -> usize {
        let mut n = 0;
        let w = self.wrap;
        for l in 0..self.line_count() {
            let r = self.line(l);
            n += if w < 8 || r.len() <= w { 1 } else { self.segments(l).len() };
            if n >= max {
                return max;
            }
        }
        n
    }

    /// Moves by screen rows, so a long wrapped line can be walked through.
    pub fn vertical_row(&mut self, d: isize, select: bool) {
        let l = self.line_of(self.cur);
        let segs = self.segments(l);
        let i = Self::seg_of(&segs, self.cur);
        let col = self.goal.unwrap_or_else(|| width(&self.text[segs[i].start..self.cur]));
        let p = match i.checked_add_signed(d) {
            Some(j) if j < segs.len() => self.at_width(segs[j].clone(), col, j + 1 < segs.len()),
            _ => {
                let n = l.saturating_add_signed(d);
                if (n == l && d < 0) || n >= self.line_count() {
                    return self.vertical(d, select);
                }
                let next = self.segments(n);
                let j = if d < 0 { next.len() - 1 } else { 0 };
                self.at_width(next[j].clone(), col, j + 1 < next.len())
            }
        };
        self.go(p, select);
        self.goal = Some(col);
    }

    /// The position `col` cells into a row. `inner` rows continue on the next
    /// one, so their end belongs to it.
    fn at_width(&self, r: Range<usize>, col: usize, inner: bool) -> usize {
        let p = self.at_range(r.clone(), col);
        if inner && p == r.end { self.prev(p) } else { p }
    }

    /// The position under a cell of the last frame.
    pub fn at_cell(&self, row: usize, col: usize) -> usize {
        match self.rows.get(row) {
            Some(r) => {
                let len = self.text.len();
                let mut start = r.start.min(len);
                while start > 0 && !self.text.is_char_boundary(start) {
                    start -= 1;
                }
                let mut end = r.end.min(len).max(start);
                while end > start && !self.text.is_char_boundary(end) {
                    end -= 1;
                }
                let line_end = self.line(self.line_of(start)).end;
                self.at_width(start..end, col, end < line_end)
            }
            None => self.at_col(self.line_count() - 1, col),
        }
    }

    pub fn at_col(&self, line: usize, col: usize) -> usize {
        self.at_range(self.line(line), col)
    }
    fn at_range(&self, r: Range<usize>, col: usize) -> usize {
        let mut w = 0;
        for (i, c) in self.text[r.clone()].char_indices() {
            let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if w + cw > col {
                return r.start + i;
            }
            w += cw;
        }
        r.end
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let a = self.anchor?;
        let (lo, hi) = (a.min(self.cur), a.max(self.cur));
        match self.vim.mode {
            vim::Mode::VisualLine if self.vim.on => Some(self.lines[self.line_of(lo)]..self.line(self.line_of(hi)).end),
            vim::Mode::Visual | vim::Mode::VisualBlock if self.vim.on => Some(lo..self.next(hi)),
            _ => (lo != hi).then_some(lo..hi),
        }
    }
    pub fn selected(&self) -> Option<&str> {
        self.selection().map(|r| &self.text[r])
    }
    /// The statement around the cursor without its `;`, which a draft in its
    /// place must not take away.
    pub fn body(&self) -> (usize, usize) {
        self.bare(self.statement())
    }
    fn bare(&self, (a, z): (usize, usize)) -> (usize, usize) {
        (a, a + self.text[a..z].trim_end_matches(|c: char| c == ';' || c.is_whitespace()).len())
    }
    pub fn around(&self) -> &str {
        let r = self.body();
        &self.text[r.0..r.1]
    }
    /// Where this body of a statement is now: around the cursor, else the only
    /// place that has it. `None` when it was edited.
    pub fn statement_or(&self, was: &str) -> Option<(usize, usize)> {
        if self.around() == was {
            return Some(self.body());
        }
        if was.trim().is_empty() {
            return None;
        }
        // Whole ones only: `select 1` is not what it was as `select 10`.
        let mut at = self.text.match_indices(was).map(|(i, _)| (i, i + was.len())).filter(|r| self.bare(sql::statement_at(&self.text, &self.toks, r.1)) == *r);
        at.next().filter(|_| at.next().is_none())
    }
    /// Byte range of the statement around the cursor.
    pub fn statement(&self) -> (usize, usize) {
        let at = (self.version, self.cur);
        if let Some((_, _, r)) = self.stmt.get().filter(|x| (x.0, x.1) == at) {
            return r;
        }
        let r = sql::statement_at(&self.text, &self.toks, self.cur);
        self.stmt.set(Some((at.0, at.1, r)));
        r
    }

    // ---- editing -------------------------------------------------------

    /// The only mutation. Leaves the cursor after the inserted text.
    pub fn replace(&mut self, r: Range<usize>, s: &str) {
        let s = normalise(s);
        if r.is_empty() && s.is_empty() {
            return;
        }
        // Consecutive typing undoes as one step; spaces and pauses split it.
        let typing = r.is_empty() && s.chars().count() == 1 && s != "\n" && s != " ";
        let joins = typing
            && self.last.elapsed().as_millis() < 900
            && self.undo.last().is_some_and(|e| e.group == self.group && e.removed.is_empty() && e.at + e.inserted.len() == r.start && !e.inserted.ends_with([' ', '\n']));
        self.last = Instant::now();
        self.redo.clear();
        let before = self.cur;
        let removed = self.splice(r.clone(), &s);
        self.cur = r.start + s.len();
        if joins {
            self.undo.last_mut().unwrap().inserted.push_str(&s);
        } else {
            self.undo.push(Edit { at: r.start, removed, inserted: s, before, after: None, group: self.group });
        }
        self.anchor = None;
        self.goal = None;
        self.version += 1;
    }

    /// Edits in the order of the text, which must not overlap. Together they are
    /// one change, so thousands of them are quick. The cursor stays behind the first.
    fn replace_many(&mut self, edits: &[(Range<usize>, String)]) {
        let (Some((first, s)), Some((last, _))) = (edits.first(), edits.last()) else { return };
        let mut new = String::with_capacity(last.end - first.start + edits.iter().map(|e| e.1.len()).sum::<usize>());
        let mut at = first.start;
        for (r, s) in edits {
            new += &self.text[at..r.start];
            new += s;
            at = r.end;
        }
        let steps = self.undo.len();
        self.replace(first.start..last.end, &new);
        self.cur = first.start + s.len();
        self.undo.iter_mut().skip(steps).for_each(|e| e.after = Some(first.start + s.len()));
    }

    /// Runs several edits as a single undo step.
    fn grouped(&mut self, f: impl FnOnce(&mut Self)) {
        self.group += 1;
        let n = self.undo.len();
        f(self);
        let g = self.group;
        self.undo[n..].iter_mut().for_each(|e| e.group = g);
        self.group += 1;
    }

    /// Where a change that takes several edits begins; see `join_undo`.
    fn undo_mark(&mut self) -> usize {
        // A new even group, so typing does not join the edit before it.
        self.group += 2;
        self.undo.len()
    }

    /// Makes every edit since `undo_mark` a single step.
    fn join_undo(&mut self, from: usize) {
        self.group += 1;
        let g = self.group;
        self.undo.iter_mut().skip(from).for_each(|e| e.group = g);
        self.group += 1;
    }

    fn revert(&mut self, back: bool) {
        let mut group = None;
        while let Some(e) = if back { self.undo.last() } else { self.redo.last() } {
            // Even groups hold standalone edits, so each is its own step.
            if group.is_some_and(|g| g != e.group || g % 2 == 0) {
                break;
            }
            group = Some(e.group);
            let e = if back { self.undo.pop() } else { self.redo.pop() }.unwrap();
            let (old, new) = if back { (&e.inserted, &e.removed) } else { (&e.removed, &e.inserted) };
            self.splice(e.at..e.at + old.len(), new);
            self.cur = if back { e.before } else { e.after.unwrap_or(e.at + new.len()) };
            if back { self.redo.push(e) } else { self.undo.push(e) }
        }
        if group.is_some() {
            (self.anchor, self.goal) = (None, None);
            self.version += 1;
        }
    }
    pub fn undo(&mut self) {
        self.revert(true);
    }
    pub fn redo(&mut self) {
        self.revert(false);
    }

    /// Replaces everything, undoably.
    pub fn set(&mut self, s: &str) {
        self.replace(0..self.text.len(), s);
        self.last = Instant::now() - std::time::Duration::from_secs(5);
    }

    /// Puts a column name where it makes sense near the cursor: after the word
    /// being typed is replaced, never glued to a neighbour, with a comma where
    /// the clause is a list.
    /// `by` is the table's alias where several tables are read.
    pub fn insert_name(&mut self, name: &str, by: Option<&str>) {
        use crate::sql::Kind as K;
        let mut full = by.map_or_else(|| name.to_string(), |b| format!("{b}.{name}"));
        if self.selection().is_some() {
            return self.insert(&full);
        }
        let toks: Vec<Token> = self.toks.iter().filter(|t| t.kind != K::Comment).copied().collect();
        let word = |t: &Token| matches!(t.kind, K::Keyword | K::Function | K::Type | K::Ident | K::Quoted | K::Str | K::Number | K::Param);
        let typing = self.vim.typing();
        let mut at = self.cur;
        let mut from = at;
        if let Some(t) = toks.iter().find(|t| t.start < at && at < t.end || !typing && t.start == at) {
            // Never inside a token; `(` and `,` in normal mode are passed too.
            at = t.end;
            from = at;
        } else if let Some(t) = toks.iter().find(|t| t.end == at && t.kind == K::Ident) {
            let typed = t.text(&self.text);
            if name.len() > typed.len() && name.get(..typed.len()).is_some_and(|p| p.eq_ignore_ascii_case(typed)) {
                from = t.start;
            }
        }
        let is = |t: &Token, w: &str| t.text(&self.text).eq_ignore_ascii_case(w);
        let before: Vec<&Token> = toks.iter().take_while(|t| t.end <= from).collect();
        let clause = before.iter().rev().find(|t| ["select", "by", "from", "where", "on", "having", "limit", "qualify"].iter().any(|w| is(t, w)));
        let list = clause.is_some_and(|t| is(t, "select") || is(t, "by"));
        // `select *` is an item; in `a * ` the star multiplies.
        let star = before.len() > 1 && before.last().is_some_and(|t| is(t, "*")) && ["select", "distinct", "all", ",", "."].iter().any(|w| is(before[before.len() - 2], w));
        let operand = |t: &Token| star || (word(t) && t.kind != K::Keyword) || is(t, ")") || (t.kind == K::Keyword && ["end", "null", "true", "false", "asc", "desc", "last", "first"].iter().any(|w| is(t, w)));
        let (mut pre, mut post) = ("", "");
        if let Some(p) = before.last() {
            if is(p, ".") {
                full = name.into();
            }
            let glued = p.end == from;
            let open = is(p, "(") || is(p, ".") || is(p, "[");
            pre = match (list && operand(p) && !self.text[p.end..from].contains(';'), glued) {
                (true, true) => ", ",
                // `by 1 |` keeps the space that is there and adds the comma.
                (true, false) => {
                    from = p.end;
                    ", "
                }
                (_, true) if !open => " ",
                _ => "",
            };
        }
        if let Some(n) = toks.iter().find(|t| t.start >= at) {
            // After `select` or a comma a star is an item, not a product.
            let all = is(n, "*") && before.last().is_some_and(|p| !operand(p));
            let begins = all || (word(n) && n.kind != K::Keyword) || is(n, "(");
            post = match (list && begins, n.start == at) {
                (true, _) if n.start == at => ", ",
                (true, _) => ",",
                (false, true) if word(n) => " ",
                _ => "",
            };
        }
        self.replace(from..at, &format!("{pre}{full}{post}"));
        self.cur -= post.len();
    }

    pub fn insert(&mut self, s: &str) {
        let r = self.selection().unwrap_or(self.cur..self.cur);
        self.replace(r, s);
    }

    pub fn type_char(&mut self, c: char) {
        let next = self.text[self.cur..].chars().next();
        let prev = self.text[..self.cur].chars().next_back();
        let pair = match c {
            '(' => Some(')'),
            '[' => Some(']'),
            '\'' | '"' | '`' => Some(c),
            _ => None,
        };
        if let (Some(close), Some(r)) = (pair, self.selection()) {
            let inner = self.text[r.clone()].to_string();
            self.replace(r, &format!("{c}{inner}{close}"));
            return;
        }
        let closer = matches!(c, ')' | ']' | '\'' | '"' | '`');
        if closer && next == Some(c) {
            self.cur += c.len_utf8();
            return;
        }
        let mut buf = [0; 4];
        self.insert(c.encode_utf8(&mut buf));
        let word = |x: Option<char>| x.is_some_and(|x| x.is_alphanumeric() || x == '_');
        let quote = matches!(c, '\'' | '"' | '`');
        if let Some(close) = pair
            && !word(next)
            && next != Some('`')
            && !(quote && (word(prev) || prev == Some(c)))
        {
            let at = self.cur;
            self.replace(at..at, close.encode_utf8(&mut buf));
            self.cur = at;
        }
    }

    pub fn newline(&mut self) {
        let at = self.selection().map_or(self.cur, |r| r.start);
        let l = self.line(self.line_of(at));
        let lead: String = self.text[l.start..at].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let open = self.text[l.start..at].trim_end().ends_with('(');
        let close = self.text[at..].starts_with(')');
        self.insert(&format!("\n{lead}{}", if open { "  " } else { "" }));
        if open && close {
            let c = self.cur;
            self.replace(c..c, &format!("\n{lead}"));
            self.cur = c;
        }
    }

    pub fn backspace(&mut self) {
        if let Some(r) = self.selection() {
            return self.replace(r, "");
        }
        let p = self.prev(self.cur);
        let pair = matches!((self.text[p..self.cur].chars().next(), self.text[self.cur..].chars().next()),
            (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('\''), Some('\'')) | (Some('"'), Some('"')) | (Some('`'), Some('`')));
        let end = if pair { self.cur + 1 } else { self.cur };
        self.replace(p..end, "");
    }
    pub fn delete(&mut self) {
        let r = self.selection().unwrap_or(self.cur..self.next(self.cur));
        self.replace(r, "");
    }
    pub fn delete_word_back(&mut self) {
        let r = self.selection().unwrap_or(self.word_left(self.cur)..self.cur);
        self.replace(r, "");
    }
    pub fn delete_to_start(&mut self) {
        let r = self.selection().unwrap_or(self.line(self.line_of(self.cur)).start..self.cur);
        self.replace(r, "");
    }

    fn sel_lines(&self) -> (usize, usize) {
        let r = self.selection().unwrap_or(self.cur..self.cur);
        let b = self.line_of(r.end);
        let a = self.line_of(r.start);
        // A selection ending at column 0 does not include that line.
        (a, if b > a && r.end == self.lines[b] { b - 1 } else { b })
    }

    fn map_lines(&mut self, f: impl Fn(&str) -> String) {
        let (a, b) = self.sel_lines();
        let r = self.line(a).start..self.line(b).end;
        let had = self.anchor.is_some();
        let old = self.text[r.clone()].to_string();
        let new = old.split('\n').map(f).collect::<Vec<_>>().join("\n");
        let (cur, len) = (self.cur, old.len());
        self.grouped(|e| e.replace(r.clone(), &new));
        if had {
            self.anchor = Some(r.start);
        } else {
            self.cur = (cur + new.len()).saturating_sub(len).clamp(r.start, r.start + new.len());
            while !self.text.is_char_boundary(self.cur) {
                self.cur -= 1;
            }
        }
    }
    pub fn indent(&mut self) {
        self.map_lines(|l| if l.is_empty() { String::new() } else { format!("  {l}") });
    }
    pub fn outdent(&mut self) {
        self.map_lines(|l| l.strip_prefix("  ").or(l.strip_prefix(' ')).unwrap_or(l).to_string());
    }
    pub fn toggle_comment(&mut self) {
        let (a, b) = self.sel_lines();
        let all = (a..=b).all(|n| {
            let l = self.text[self.line(n)].trim_start();
            l.is_empty() || l.starts_with("--")
        });
        self.map_lines(|l| {
            let ind = l.len() - l.trim_start().len();
            let body = &l[ind..];
            if all {
                let body = body.strip_prefix("--").unwrap_or(body);
                format!("{}{}", &l[..ind], body.strip_prefix(' ').unwrap_or(body))
            } else if body.is_empty() {
                l.to_string()
            } else {
                format!("{}-- {body}", &l[..ind])
            }
        });
    }

    pub fn duplicate(&mut self) {
        let (a, b) = self.sel_lines();
        let r = self.line(a).start..self.line(b).end;
        let s = format!("\n{}", &self.text[r.clone()]);
        let cur = self.cur;
        self.replace(r.end..r.end, &s);
        self.cur = cur + s.len();
    }

    pub fn move_lines(&mut self, down: bool) {
        let (a, b) = self.sel_lines();
        if (down && b + 1 >= self.lines.len()) || (!down && a == 0) {
            return;
        }
        let (x, y) = if down { (a, b + 1) } else { (a - 1, b) };
        let r = self.line(x).start..self.line(y).end;
        let mut v: Vec<&str> = self.text[r.clone()].split('\n').collect();
        let shift = if down { v[v.len() - 1].len() + 1 } else { v[0].len() + 1 };
        if down { v.rotate_right(1) } else { v.rotate_left(1) }
        let s = v.join("\n");
        let (cur, anchor) = (self.cur, self.anchor);
        self.grouped(|e| e.replace(r, &s));
        // A selection may end on the line below, which has moved up.
        let m = |p: usize| if down { (p + shift).min(self.text.len()) } else { p - shift };
        self.anchor = anchor.map(m);
        self.cur = m(cur);
    }

    /// Removes the current line (or selected lines) and returns the text.
    pub fn cut_lines(&mut self) -> String {
        let (a, b) = self.sel_lines();
        let r = self.line(a).start..self.line(b).end;
        let s = format!("{}\n", &self.text[r.clone()]);
        let r = if r.end < self.text.len() { r.start..r.end + 1 } else { r.start.saturating_sub(1)..r.end };
        let line = a;
        self.replace(r, "");
        self.cur = self.lines[line.min(self.lines.len() - 1)];
        s
    }

    pub fn replace_all(&mut self, from: &str, to: &str) -> usize {
        let n = self.text.matches(from).count();
        if n > 0 && !from.is_empty() {
            let s = self.text.replace(from, to);
            let cur = self.cur.min(s.len());
            self.set(&s);
            self.cur = cur;
            while !self.text.is_char_boundary(self.cur) {
                self.cur -= 1;
            }
        }
        n
    }

    // ---- movement ------------------------------------------------------

    pub fn next(&self, p: usize) -> usize {
        GraphemeCursor::new(p, self.text.len(), true).next_boundary(&self.text, 0).ok().flatten().unwrap_or(self.text.len())
    }
    pub fn prev(&self, p: usize) -> usize {
        GraphemeCursor::new(p, self.text.len(), true).prev_boundary(&self.text, 0).ok().flatten().unwrap_or(0)
    }
    pub fn word_left(&self, mut p: usize) -> usize {
        let b = self.text.as_bytes();
        while p > 0 && b[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        let w = p > 0 && is_ident(b[p - 1]);
        while p > 0 && !b[p - 1].is_ascii_whitespace() && is_ident(b[p - 1]) == w {
            p -= 1;
        }
        p
    }
    pub fn word_right(&self, mut p: usize) -> usize {
        let b = self.text.as_bytes();
        let w = p < b.len() && is_ident(b[p]);
        while p < b.len() && !b[p].is_ascii_whitespace() && is_ident(b[p]) == w {
            p += 1;
        }
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        p
    }
    pub fn word_at(&self, p: usize) -> Range<usize> {
        let b = self.text.as_bytes();
        let (mut a, mut z) = (p, p);
        while a > 0 && is_ident(b[a - 1]) {
            a -= 1;
        }
        while z < b.len() && is_ident(b[z]) {
            z += 1;
        }
        a..z
    }

    pub fn go(&mut self, p: usize, select: bool) {
        match (select, self.anchor) {
            (true, None) => self.anchor = Some(self.cur),
            (false, _) if !self.vim.visual() => self.anchor = None,
            _ => {}
        }
        self.cur = p.min(self.text.len());
        self.goal = None;
    }
    pub fn left(&mut self, select: bool) {
        // Collapsing a selection lands on its edge, as in every other editor.
        let p = match self.selection().filter(|_| !select && !self.vim.on) {
            Some(r) => r.start,
            None => self.prev(self.cur),
        };
        self.go(p, select);
    }
    pub fn right(&mut self, select: bool) {
        let p = match self.selection().filter(|_| !select && !self.vim.on) {
            Some(r) => r.end,
            None => self.next(self.cur),
        };
        self.go(p, select);
    }
    pub fn vertical(&mut self, d: isize, select: bool) {
        let col = self.goal.unwrap_or_else(|| self.col_of(self.cur));
        let l = self.line_of(self.cur);
        let n = l.saturating_add_signed(d).min(self.lines.len() - 1);
        let p = match n == l && d != 0 {
            true if d < 0 => 0,
            true => self.text.len(),
            false => self.at_col(n, col),
        };
        self.go(p, select);
        self.goal = Some(col);
    }
    pub fn home(&mut self, select: bool) {
        let r = self.line(self.line_of(self.cur));
        let first = r.start + self.text[r.clone()].len() - self.text[r.clone()].trim_start().len();
        self.go(if self.cur == first { r.start } else { first }, select);
    }
    pub fn end(&mut self, select: bool) {
        self.go(self.line(self.line_of(self.cur)).end, select);
    }
    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cur = self.text.len();
    }

    /// The bracket paired with the one at (or just before) the cursor.
    pub fn matching(&self, p: usize) -> Option<(usize, usize)> {
        let bracket = |t: &Token| Some(self.text.as_bytes()[t.start]).filter(|c| t.kind == sql::Kind::Punct && b"()[]".contains(c));
        let at = |p: usize| self.toks.binary_search_by_key(&p, |t| t.start).ok().filter(|&i| bracket(&self.toks[i]).is_some());
        let i = at(p).or_else(|| at(p.checked_sub(1)?))?;
        let opens = |c: u8| matches!(c, b'(' | b'[');
        let open = opens(bracket(&self.toks[i])?);
        let mut d = 0;
        let mut closes = |t: &&Token| {
            let Some(c) = bracket(t) else { return false };
            d += if opens(c) == open { 1 } else { -1 };
            d == 0
        };
        let m = if open { self.toks[i..].iter().find(&mut closes) } else { self.toks[..=i].iter().rev().find(&mut closes) };
        m.map(|m| (self.toks[i].start, m.start))
    }

    pub fn find(&mut self, back: bool, from_here: bool) -> bool {
        if self.search.is_empty() {
            return false;
        }
        let (hay, n) = (self.text.to_ascii_lowercase(), self.search.to_ascii_lowercase());
        let b = hay.as_bytes();
        let whole = self.word.as_deref() == Some(&self.search);
        let hits: Vec<usize> = hay.match_indices(&n).map(|m| m.0).filter(|&i| !whole || !((i > 0 && is_ident(b[i - 1])) || b.get(i + n.len()).is_some_and(|&c| is_ident(c)))).collect();
        let hit = if back {
            hits.iter().rev().find(|&&i| i < self.cur).or(hits.last())
        } else {
            let s = if from_here { self.cur } else { self.next(self.cur) };
            hits.iter().find(|&&i| i >= s).or(hits.first())
        }
        .copied();
        if let Some(p) = hit {
            self.go(p, false);
        }
        hit.is_some()
    }

    /// Moves the view by `d` lines; the cursor follows only to stay visible.
    pub fn wheel(&mut self, d: isize) {
        let n = self.line_count();
        self.top = self.top.saturating_add_signed(d).min(n.saturating_sub(self.page));
        let l = self.line_of(self.cur);
        let to = l.clamp(self.top, (self.top + self.page - 1).min(n - 1).max(self.top));
        if to != l {
            self.vertical(to as isize - l as isize, false);
        }
    }

    /// Keeps the cursor inside a viewport of `h` rows and `w` columns.
    pub fn scroll(&mut self, h: usize, w: usize) {
        self.page = h.max(1);
        self.wrap = w;
        let l = self.line_of(self.cur);
        self.top = self.top.max((l + 1).saturating_sub(h)).min(l).min(self.lines.len().saturating_sub(1));
        let row = Self::seg_of(&self.segments(l), self.cur);
        // Wrapped lines take more rows, so the top may have to move further.
        let mut above: Vec<usize> = (self.top..l).map(|n| self.segments(n).len()).collect();
        let mut sum: usize = above.iter().sum();
        above.reverse();
        while sum + row >= h && self.top < l {
            sum -= above.pop().unwrap_or(0);
            self.top += 1;
        }
        self.skip = if self.top == l { (row + 1).saturating_sub(h) } else { 0 };
    }
}

fn normalise(s: &str) -> String {
    if s.contains(['\r', '\t', '\u{a0}']) { s.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "  ").replace('\u{a0}', " ") } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever is typed, removed or pasted, the tokens are those of the text.
    #[test]
    fn tokens_follow_every_edit() {
        let sql = "with a as (\n  select\n    day\n    , count(*) as n -- it's\n    , sum\n    (x) as y\n\n  from `p.d.t` where s = 'a\\'b' and b = @p\n)\nselect * from a; select 1;\n{# note #} {{ ref('x') }} /* long\n one */ select left\n\n( 'x', 1 )";
        let bits = ["(", ")", ",", ", ", ";", "'", "\"", "\\", "\n", " ", "/*", "*/", "/", "*", "{", "#", "}", "@x", "a", "1", ".", "`", "-", "--", "select", "''", "count", "\n(", ""];
        let mut seed = 7u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let mut e = Editor::new(sql);
        for i in 0..6000 {
            let a = any(e.text.len() + 1);
            let b = (a + any(4) * any(2)).min(e.text.len());
            let new = bits[any(bits.len())];
            let old = e.text[a..b].to_string();
            e.replace(a..b, new);
            assert_eq!(e.toks, sql::lex(&e.text), "{i}: {old:?} at {a} became {new:?} in\n{}", e.text);
            let semis = e.toks.iter().filter(|t| t.text(&e.text) == ";").count();
            assert_eq!((e.semicolons, e.params), (semis, e.toks.iter().filter(|t| t.kind == sql::Kind::Param).count()));
            assert_eq!(e.lines, std::iter::once(0).chain(e.text.match_indices('\n').map(|m| m.0 + 1)).collect::<Vec<_>>());
            if e.text.len() > 900 {
                e = Editor::new(sql);
            } else if i % 5 == 0 {
                e.undo();
                assert_eq!(e.toks, sql::lex(&e.text));
            }
        }
    }

    #[test]
    fn a_statement_is_found_again_only_whole() {
        let mut e = Editor::new("select 1;\nselect 2");
        e.cur = 3;
        assert_eq!(e.statement_or("select 1"), Some((0, 8)));
        // The cursor has moved on, or lines came in above.
        e.cur = e.text.len();
        assert_eq!(e.statement_or("select 1"), Some((0, 8)));
        e.replace(0..0, "-- hi\nselect 0;\n");
        e.cur = 0;
        assert_eq!(e.statement_or("select 1").map(|r| &e.text[r.0..r.1]), Some("select 1"));
        // Edited, or there twice.
        let e = Editor::new("select 10");
        assert_eq!(e.statement_or("select 1"), None);
        let mut e = Editor::new("select 1; select 1; select 2");
        e.cur = e.text.len();
        assert_eq!((e.statement_or("select 1"), e.statement_or("")), (None, None));
    }

    #[test]
    fn a_selection_to_the_end_moves_down() {
        let mut e = Editor::new("a\nb\nc");
        (e.anchor, e.cur) = (Some(0), 4);
        e.move_lines(true);
        assert_eq!((e.text.as_str(), e.cur <= e.text.len()), ("c\na\nb", true));
    }

    fn at(s: &str) -> Editor {
        let p = s.find('|').unwrap();
        let mut e = Editor::new(&s.replace('|', ""));
        e.cur = p;
        e
    }
    fn show(e: &Editor) -> String {
        let mut s = e.text().to_string();
        s.insert(e.cur, '|');
        s
    }
    fn typed(e: &mut Editor, s: &str) {
        s.chars().for_each(|c| e.type_char(c));
    }

    #[test]
    fn pairs_open_close_and_delete() {
        let mut e = at("select |");
        typed(&mut e, "count(x)");
        assert_eq!(show(&e), "select count(x)|");
        let mut e = at("f|");
        typed(&mut e, "(");
        assert_eq!(show(&e), "f(|)");
        e.backspace();
        assert_eq!(show(&e), "f|");
        let mut e = at("it|");
        typed(&mut e, "'s");
        assert_eq!(show(&e), "it's|");
    }

    #[test]
    fn undo_redo_round_trips() {
        let mut e = at("|");
        typed(&mut e, "select a");
        e.newline();
        typed(&mut e, "from t");
        let full = e.text().to_string();
        let mut n = 0;
        while !e.text().is_empty() {
            e.undo();
            n += 1;
            assert!(n < 30);
        }
        for _ in 0..n {
            e.redo();
        }
        assert_eq!(e.text(), full);
    }

    #[test]
    fn line_operations() {
        let mut e = at("a\nb|\nc");
        e.move_lines(false);
        assert_eq!(show(&e), "b|\na\nc");
        e.move_lines(true);
        assert_eq!(show(&e), "a\nb|\nc");
        e.duplicate();
        assert_eq!(show(&e), "a\nb\nb|\nc");
        e.toggle_comment();
        assert_eq!(e.text(), "a\nb\n-- b\nc");
        e.toggle_comment();
        assert_eq!(show(&e), "a\nb\nb|\nc");
        assert_eq!(e.cut_lines(), "b\n");
        assert_eq!(show(&e), "a\nb\n|c");
    }

    #[test]
    fn indents_after_open_paren() {
        let mut e = at("  from (|)");
        e.newline();
        assert_eq!(show(&e), "  from (\n    |\n  )");
    }

    #[test]
    fn unicode_is_safe() {
        let mut e = at("'héllo 👨‍👩‍👧 wörld'|");
        for _ in 0..30 {
            e.left(false);
        }
        assert_eq!(e.cur, 0);
        for _ in 0..30 {
            e.right(true);
        }
        e.backspace();
        assert_eq!(e.text(), "");
    }

    #[test]
    fn brackets_ignore_strings() {
        let e = at("|f(')', (x))");
        assert_eq!(e.matching(1), Some((1, 10)));
        assert_eq!(e.matching(10), Some((10, 1)));
    }

    /// What is kept between keys has to be what a fresh look at the text gives.
    #[test]
    fn kept_answers_follow_every_edit() {
        let mut seed = 11u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let parts = ["with a as (select 1), ", "`b c` as (", "select f(x[0]) ", "from t;\n", ";", "(", ")", "[", "]", "'(' ", "-- ) ;\n", "é ", "declare x int64;", "\n"];
        for _ in 0..200 {
            let mut e = Editor::new("");
            for _ in 0..30 {
                match rnd(8) {
                    0 => e.undo(),
                    1 => e.redo(),
                    2 => e.backspace(),
                    _ => e.insert(parts[rnd(parts.len())]),
                }
                for _ in 0..3 {
                    e.cur = e.next(rnd(e.text.len() + 1).saturating_sub(1)).min(e.text.len());
                    while !e.text.is_char_boundary(e.cur) {
                        e.cur -= 1;
                    }
                    let toks = sql::lex(&e.text);
                    let stmt = sql::statement_at(&e.text, &toks, e.cur);
                    assert_eq!(e.statement(), stmt);
                    let cte = sql::cte_at(&e.text, &toks, stmt, e.cur).map(|t| (t.text(&e.text).trim_matches('`').to_string(), t.start));
                    assert_eq!(e.cte().map(|c| (c.0.to_string(), c.1)), cte);
                    // The pair of a bracket, counted over all of them.
                    let br: Vec<(usize, bool)> = toks.iter().filter(|t| t.kind == sql::Kind::Punct && ["(", ")", "[", "]"].contains(&t.text(&e.text))).map(|t| (t.start, ["(", "["].contains(&t.text(&e.text)))).collect();
                    let i = br.iter().position(|b| b.0 == e.cur).or_else(|| br.iter().position(|b| b.0 + 1 == e.cur));
                    let pair = i.and_then(|i| {
                        let mut d = 0;
                        let mut closes = |b: &&(usize, bool)| {
                            d += if b.1 == br[i].1 { 1 } else { -1 };
                            d == 0
                        };
                        let m = if br[i].1 { br[i..].iter().find(&mut closes) } else { br[..=i].iter().rev().find(&mut closes) };
                        m.map(|m| (br[i].0, m.0))
                    });
                    assert_eq!(e.matching(e.cur), pair, "{:?} at {}", e.text, e.cur);
                }
            }
        }
    }

    #[test]
    fn names_are_inserted_at_token_boundaries() {
        let put = |s: &str| {
            let mut e = at(s);
            e.insert_name("city", None);
            show(&e)
        };
        assert_eq!(put("select a from t group by |1"), "select a from t group by city|, 1");
        assert_eq!(put("select a from t group by 1|"), "select a from t group by 1, city|");
        assert_eq!(put("select a from t group| by 1"), "select a from t group city| by 1");
        assert_eq!(put("select | from t"), "select city| from t");
        assert_eq!(put("select |from t"), "select city| from t");
        assert_eq!(put("select| * from t"), "select city|, * from t");
        assert_eq!(put("select a, |* from t"), "select a, city|, * from t");
        assert_eq!(put("select a| from t"), "select a, city| from t");
        assert_eq!(put("select a | from t"), "select a, city| from t");
        assert_eq!(put("select ci| from t"), "select city| from t");
        assert_eq!(put("select sum(|) from t"), "select sum(city|) from t");
        assert_eq!(put("select 1 from t where | = 'x'"), "select 1 from t where city| = 'x'");
        assert_eq!(put("select 1 from t where a > |'2026'"), "select 1 from t where a > city| '2026'");
        assert_eq!(put("|"), "city|");
        assert_eq!(put("select a from t order by a desc|"), "select a from t order by a desc, city|");
        assert_eq!(put("select *| from t"), "select *, city| from t");
        assert_eq!(put("select a *| from t"), "select a * city| from t");
        let by = |s: &str| {
            let mut e = at(s);
            e.insert_name("city", Some("o"));
            show(&e)
        };
        assert_eq!(by("select a,| from t o join u using (id)"), "select a, o.city| from t o join u using (id)");
        assert_eq!(by("select ci| from t o join u using (id)"), "select o.city| from t o join u using (id)");
        assert_eq!(by("select o.| from t o join u using (id)"), "select o.city| from t o join u using (id)");
    }

    #[test]
    fn long_lines_wrap() {
        let mut e = at("|aaaa bbbb cccc\ndd");
        e.scroll(5, 10);
        assert_eq!(e.segments(0), [0..10, 10..14]);
        e.vertical_row(1, false);
        assert_eq!(e.cur, 10);
        e.vertical_row(1, false);
        assert_eq!(show(&e), "aaaa bbbb cccc\n|dd");
        e.vertical_row(-1, false);
        assert_eq!(e.cur, 10);
        e.scroll(1, 10);
        assert_eq!((e.top, e.skip), (0, 1), "a line taller than the view scrolls inside itself");
        let long = Editor { wrap: 10, ..Editor::new(&"é".repeat(25)) };
        assert_eq!(long.segments(0).len(), 3);
        // The short way through plain text breaks where the other one does.
        for n in 0..300usize {
            let text: String = (0..n * 7 % 90).map(|i| if (i * i + n * 5) % 11 < n % 4 { ' ' } else { 'x' }).collect();
            let plain = Editor { wrap: 9 + n % 7, ..Editor::new(&text) };
            let other = Editor { wrap: plain.wrap, ..Editor::new(&(text + "é")) };
            let starts = |e: &Editor| e.segments(0).iter().map(|s| s.start).collect::<Vec<_>>();
            let (a, b) = (starts(&plain), starts(&other));
            assert_eq!(a, b[..a.len()], "{:?}", plain.text());
        }
    }

    #[test]
    fn vertical_keeps_goal_column() {
        let mut e = at("abcdef|\nx\nabcdef");
        e.vertical(1, false);
        e.vertical(1, false);
        assert_eq!(show(&e), "abcdef\nx\nabcdef|");
    }
}
