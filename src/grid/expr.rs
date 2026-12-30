//! Zero-dependency linear-time regex matcher (`~regex` / `!~regex` grid filters)
//! and lightweight computed column evaluator (`+` in grid, e.g. `margin = rev - cost`).
use super::FxHashMap;
use super::frame::{Col, Frame};
use crate::bq::types::{Field, Ty};
use crate::util::Needle;
use anyhow::{Result, anyhow, bail};

// ---- Linear-time Thompson NFA Regex ------------------------------------

#[derive(Clone, Debug)]
enum Inst {
    Char(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
    Start,
    End,
    Split(usize, usize),
    Jmp(usize),
    Match,
}

#[derive(Clone, Debug)]
pub struct MiniRegex {
    prog: Vec<Inst>,
    anchored_start: bool,
    /// Text that every match contains, and whether it is the whole pattern.
    needs: Option<(Needle, bool)>,
}

impl MiniRegex {
    /// Compiles a case-insensitive regex pattern into a linear-time NFA.
    /// Supports `.`, `^`, `$`, `*`, `+`, `?`, `|`, `(...)`, `[a-z]`, `[^a-z]`, `\d`, `\w`, `\s`.
    pub fn compile(pattern: &str) -> Result<Self> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = RegexParser { chars: &chars, pos: 0 };
        let node = p.parse_alt()?;
        if p.pos < p.chars.len() {
            bail!("Unexpected '{}' in regex at position {}", p.chars[p.pos], p.pos);
        }
        let mut prog = Vec::new();
        emit(&node, &mut prog);
        prog.push(Inst::Match);
        let anchored_start = matches!(prog.first(), Some(Inst::Start));
        let text = needed(&node);
        // One instruction for each letter and `Match`: there is nothing else.
        let whole = prog.len() == text.len() + 1;
        let needs = (!text.is_empty()).then(|| (Needle::new(&text), whole));
        Ok(Self { prog, anchored_start, needs })
    }

    /// Returns true if any substring of `hay` matches the compiled pattern
    /// (case-insensitive). `memo` keeps what was learned about the pattern: use
    /// one for each thread, with this pattern only.
    pub fn is_match(&self, hay: &str, memo: &mut Memo) -> bool {
        match &self.needs {
            Some((n, true)) => n.is_in(hay),
            Some((n, false)) if !n.is_in(hay) => false,
            _ => self.scan(hay, memo),
        }
    }

    /// One pass over the text. The places in the pattern that a match can have
    /// reached form a state, and what a letter does to a state is worked out once.
    fn scan(&self, hay: &str, m: &mut Memo) -> bool {
        if m.states.is_empty() {
            m.restart(self);
        }
        let (bytes, mut i, mut at) = (hay.as_bytes(), 0, 0);
        if m.states[0].matched {
            return true;
        }
        while let Some(&b) = bytes.get(i) {
            let known = if b < 128 { m.next[at][b as usize] } else { UNKNOWN };
            if known < DEAD {
                at = known as usize;
                i += 1;
                continue;
            }
            if known == MATCHED {
                return true;
            }
            if known == DEAD {
                return false;
            }
            let ch = hay[i..].chars().next().expect("steps end between letters");
            i += ch.len_utf8();
            for low in ch.to_lowercase() {
                let to = m.step(self, at, low);
                if to == MATCHED || to == DEAD {
                    return to == MATCHED;
                }
                at = to as usize;
            }
        }
        m.states[at].at_end
    }

    /// Adds the places reachable from `pc` without reading a letter. `at` says
    /// whether this is the start and the end of the text. True on a match.
    fn add(&self, pc: usize, at: (bool, bool), list: &mut Vec<u32>, seen: &mut [u64], mark: u64) -> bool {
        if seen[pc] == mark {
            return false;
        }
        seen[pc] = mark;
        match self.prog[pc] {
            Inst::Match => return true,
            Inst::Jmp(to) => return self.add(to, at, list, seen, mark),
            Inst::Split(a, b) => return self.add(a, at, list, seen, mark) || self.add(b, at, list, seen, mark),
            Inst::Start => return at.0 && self.add(pc + 1, at, list, seen, mark),
            Inst::End if at.1 => return self.add(pc + 1, at, list, seen, mark),
            // Also `$`: the text may end here.
            _ => list.push(pc as u32),
        }
        false
    }
}

/// More states than this are forgotten and found again. Few patterns have more
/// than ten.
const MAX_STATES: usize = 2_000;
const UNKNOWN: u32 = u32::MAX;
const MATCHED: u32 = u32::MAX - 1;
/// No match can start any more.
const DEAD: u32 = u32::MAX - 2;

/// The states of a pattern met so far.
#[derive(Default)]
pub struct Memo {
    states: Vec<State>,
    ids: FxHashMap<Box<[u32]>, u32>,
    /// Where each ASCII letter leads from each state.
    next: Vec<[u32; 128]>,
    /// The same for all other letters.
    far: FxHashMap<(u32, char), u32>,
    seen: Vec<u64>,
    mark: u64,
}

struct State {
    places: Box<[u32]>,
    matched: bool,
    /// The text matches if it ends here.
    at_end: bool,
}

impl Memo {
    fn restart(&mut self, re: &MiniRegex) {
        self.states.clear();
        self.ids.clear();
        self.next.clear();
        self.far.clear();
        self.seen.resize(re.prog.len(), 0);
        self.enter(re, &[0], true);
    }

    /// The state of being at `from` and at all places these lead to. `first` is
    /// the start of the text.
    fn enter(&mut self, re: &MiniRegex, from: &[u32], first: bool) -> u32 {
        let mut places = vec![];
        self.mark += 1;
        let matched = from.iter().any(|&pc| re.add(pc as usize, (first, false), &mut places, &mut self.seen, self.mark));
        match matched {
            true if first => self.keep(re, vec![], true, true),
            true => MATCHED,
            false if places.is_empty() && re.anchored_start && !first => DEAD,
            false => {
                places.sort_unstable();
                self.keep(re, places, first, false)
            }
        }
    }

    fn keep(&mut self, re: &MiniRegex, places: Vec<u32>, first: bool, matched: bool) -> u32 {
        // The first state is never met again: `^` only holds there.
        if !first && let Some(&id) = self.ids.get(places.as_slice()) {
            return id;
        }
        self.mark += 1;
        let ends = |&pc: &u32| matches!(re.prog[pc as usize], Inst::End) && re.add(pc as usize, (first, true), &mut vec![], &mut self.seen, self.mark);
        let at_end = places.iter().any(ends);
        let (id, places) = (self.states.len() as u32, places.into_boxed_slice());
        if !first {
            self.ids.insert(places.clone(), id);
        }
        self.states.push(State { places, matched, at_end });
        self.next.push([UNKNOWN; 128]);
        id
    }

    /// Reads one lowercase letter.
    fn step(&mut self, re: &MiniRegex, mut at: usize, ch: char) -> u32 {
        let known = if ch.is_ascii() { self.next[at][ch as usize] } else { self.far.get(&(at as u32, ch)).copied().unwrap_or(UNKNOWN) };
        if known != UNKNOWN {
            return known;
        }
        if self.states.len() >= MAX_STATES || self.far.len() >= 50 * MAX_STATES {
            let here = std::mem::take(&mut self.states[at].places).into_vec();
            self.restart(re);
            at = if at == 0 { 0 } else { self.keep(re, here, false, false) as usize };
        }
        let reads = |pc: &u32| match &re.prog[*pc as usize] {
            Inst::Char(c) => *c == ch,
            Inst::Any => ch != '\n',
            Inst::Class { neg, ranges } => ranges.iter().any(|&(a, b)| ch >= a && ch <= b) != *neg,
            _ => false,
        };
        let mut from: Vec<u32> = self.states[at].places.iter().filter(|pc| reads(pc)).map(|pc| pc + 1).collect();
        // A match may also start after this letter.
        if !re.anchored_start {
            from.push(0);
        }
        let to = self.enter(re, &from, false);
        if ch.is_ascii() {
            self.next[at][ch as usize] = to;
            self.next[at][ch.to_ascii_uppercase() as usize] = to;
        } else {
            self.far.insert((at as u32, ch), to);
        }
        to
    }
}

enum RNode {
    Empty,
    Char(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
    Start,
    End,
    Seq(Vec<RNode>),
    Alt(Vec<RNode>),
    Star(Box<RNode>),
    Plus(Box<RNode>),
    Opt(Box<RNode>),
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl RegexParser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn parse_alt(&mut self) -> Result<RNode> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { RNode::Alt(branches) })
    }
    fn parse_seq(&mut self) -> Result<RNode> {
        let mut items = vec![];
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let mut atom = self.parse_atom()?;
            while let Some(q) = self.peek() {
                match q {
                    '*' => {
                        self.pos += 1;
                        atom = RNode::Star(Box::new(atom));
                    }
                    '+' => {
                        self.pos += 1;
                        atom = RNode::Plus(Box::new(atom));
                    }
                    '?' => {
                        self.pos += 1;
                        atom = RNode::Opt(Box::new(atom));
                    }
                    _ => break,
                }
            }
            items.push(atom);
        }
        Ok(match items.len() {
            0 => RNode::Empty,
            1 => items.pop().unwrap(),
            _ => RNode::Seq(items),
        })
    }
    fn parse_atom(&mut self) -> Result<RNode> {
        let c = self.peek().ok_or_else(|| anyhow!("Unexpected end of regex"))?;
        self.pos += 1;
        match c {
            '.' => Ok(RNode::Any),
            '^' => Ok(RNode::Start),
            '$' => Ok(RNode::End),
            '(' => {
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    bail!("Unclosed '(' in regex");
                }
                self.pos += 1;
                Ok(inner)
            }
            '[' => self.parse_class(),
            '\\' => {
                let esc = self.peek().ok_or_else(|| anyhow!("Trailing '\\' in regex"))?;
                self.pos += 1;
                Ok(match esc {
                    'd' => RNode::Class { neg: false, ranges: vec![('0', '9')] },
                    'D' => RNode::Class { neg: true, ranges: vec![('0', '9')] },
                    'w' => RNode::Class { neg: false, ranges: vec![('a', 'z'), ('0', '9'), ('_', '_')] },
                    'W' => RNode::Class { neg: true, ranges: vec![('a', 'z'), ('0', '9'), ('_', '_')] },
                    's' => RNode::Class { neg: false, ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')] },
                    'S' => RNode::Class { neg: true, ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')] },
                    other => RNode::Char(other.to_ascii_lowercase()),
                })
            }
            other => Ok(RNode::Char(other.to_lowercase().next().unwrap_or(other))),
        }
    }
    fn parse_class(&mut self) -> Result<RNode> {
        let neg = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = vec![];
        while let Some(c) = self.peek() {
            if c == ']' && !ranges.is_empty() {
                self.pos += 1;
                return Ok(RNode::Class { neg, ranges });
            }
            self.pos += 1;
            let a = c.to_lowercase().next().unwrap_or(c);
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&x| x != ']') {
                self.pos += 1;
                let b_raw = self.chars[self.pos];
                self.pos += 1;
                let b = b_raw.to_lowercase().next().unwrap_or(b_raw);
                ranges.push((a.min(b), a.max(b)));
            } else {
                ranges.push((a, a));
            }
        }
        bail!("Unclosed '[' in regex")
    }
}

/// The longest ASCII text that every match of `node` contains.
fn needed(node: &RNode) -> String {
    let longer = |a: String, b: String| if b.len() > a.len() { b } else { a };
    match node {
        RNode::Char(c) if c.is_ascii() => c.to_string(),
        RNode::Plus(inner) => needed(inner),
        RNode::Seq(items) => {
            let (mut best, mut run) = (String::new(), String::new());
            for it in items {
                match it {
                    RNode::Char(c) if c.is_ascii() => run.push(*c),
                    _ => best = longer(longer(best, std::mem::take(&mut run)), needed(it)),
                }
            }
            longer(best, run)
        }
        _ => String::new(),
    }
}

fn emit(node: &RNode, prog: &mut Vec<Inst>) {
    match node {
        RNode::Empty => {}
        RNode::Char(c) => prog.push(Inst::Char(*c)),
        RNode::Any => prog.push(Inst::Any),
        RNode::Class { neg, ranges } => prog.push(Inst::Class { neg: *neg, ranges: ranges.clone() }),
        RNode::Start => prog.push(Inst::Start),
        RNode::End => prog.push(Inst::End),
        RNode::Seq(items) => {
            for it in items {
                emit(it, prog);
            }
        }
        RNode::Alt(branches) => {
            let mut jmp_patches = vec![];
            for (i, br) in branches.iter().enumerate() {
                if i + 1 < branches.len() {
                    let split_at = prog.len();
                    prog.push(Inst::Split(split_at + 1, 0));
                    emit(br, prog);
                    jmp_patches.push(prog.len());
                    prog.push(Inst::Jmp(0));
                    let next_branch = prog.len();
                    prog[split_at] = Inst::Split(split_at + 1, next_branch);
                } else {
                    emit(br, prog);
                }
            }
            let end = prog.len();
            for j in jmp_patches {
                prog[j] = Inst::Jmp(end);
            }
        }
        RNode::Star(inner) => {
            let start = prog.len();
            prog.push(Inst::Split(start + 1, 0));
            emit(inner, prog);
            prog.push(Inst::Jmp(start));
            let end = prog.len();
            prog[start] = Inst::Split(start + 1, end);
        }
        RNode::Plus(inner) => {
            let start = prog.len();
            emit(inner, prog);
            let after = prog.len() + 1;
            prog.push(Inst::Split(start, after));
        }
        RNode::Opt(inner) => {
            let split_at = prog.len();
            prog.push(Inst::Split(split_at + 1, 0));
            emit(inner, prog);
            let end = prog.len();
            prog[split_at] = Inst::Split(split_at + 1, end);
        }
    }
}

// ---- Computed Column Evaluator (`margin = revenue - cost`) -------------

#[derive(Clone, Debug)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
}

#[derive(Clone, Copy, Debug)]
enum Func {
    Abs,
    Round,
    Floor,
    Ceil,
    Sqrt,
    Log10,
    Ln,
    Coalesce,
    Pct,
    Len,
}

impl Func {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "abs" => Some(Self::Abs),
            "round" => Some(Self::Round),
            "floor" => Some(Self::Floor),
            "ceil" => Some(Self::Ceil),
            "sqrt" => Some(Self::Sqrt),
            "log" | "log10" => Some(Self::Log10),
            "ln" => Some(Self::Ln),
            "coalesce" => Some(Self::Coalesce),
            "pct" => Some(Self::Pct),
            "len" => Some(Self::Len),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Num(f64),
    Col(usize),
    Neg(Box<Expr>),
    Bin(char, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
}

/// Evaluates `name = expr` (or `expr`) directly against a `Frame` in memory.
/// Supports `+`, `-`, `*`, `/`, `(...)`, column names, and `abs`, `round`,
/// `floor`, `ceil`, `sqrt`, `log`, `coalesce`, `pct(col)`, `len(col)`.
pub fn eval_column(frame: &Frame, raw: &str) -> Result<(Field, Col)> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("Enter a formula like: margin = revenue - cost");
    }
    let (name, expr_src) = match raw.split_once('=') {
        Some((l, r)) if !l.trim().is_empty() && !r.trim().is_empty() => (l.trim().trim_matches('`').to_string(), r.trim()),
        _ => {
            let clean: String = raw.chars().filter(|c| c.is_alphanumeric() || *c == '_').take(20).collect();
            (if clean.is_empty() { "calc".into() } else { clean }, raw)
        }
    };
    let toks = lex_expr(expr_src)?;
    let mut parser = ExprParser { toks: &toks, pos: 0, frame };
    let ast = parser.parse_add()?;
    if parser.pos < parser.toks.len() {
        bail!("Unexpected token near end of formula");
    }

    // Precompute column sums if `pct(col)` is used.
    let mut col_sums: Vec<Option<f64>> = vec![None; frame.cols.len()];
    precompute_sums(&ast, frame, &mut col_sums);

    let part = |rows: std::ops::Range<usize>| {
        let mut col = Col::new(Ty::Float, false);
        col.reserve_exact(rows.len(), 0);
        let mut buf = String::new();
        for r in rows {
            match eval_row(&ast, frame, r, &col_sums, &mut buf) {
                Some(v) if v.is_finite() => col.push_float((v * 1e6).round() / 1e6),
                _ => col.push_null(),
            }
        }
        col
    };
    let col = Col::concat(super::par_map(super::parts(frame.len), part));
    Ok((Field::new(&name, Ty::Float), col))
}

fn precompute_sums(e: &Expr, frame: &Frame, sums: &mut [Option<f64>]) {
    match e {
        Expr::Call(func, args) => {
            if matches!(func, Func::Pct)
                && let Some(Expr::Col(c)) = args.first()
                && sums[*c].is_none()
            {
                let s: f64 = (0..frame.len).filter_map(|r| frame.cols[*c].num(r)).sum();
                sums[*c] = Some(s);
            }
            for a in args {
                precompute_sums(a, frame, sums);
            }
        }
        Expr::Neg(x) => precompute_sums(x, frame, sums),
        Expr::Bin(_, a, b) => {
            precompute_sums(a, frame, sums);
            precompute_sums(b, frame, sums);
        }
        _ => {}
    }
}

fn eval_row(e: &Expr, frame: &Frame, r: usize, sums: &[Option<f64>], buf: &mut String) -> Option<f64> {
    match e {
        Expr::Num(n) => Some(*n),
        Expr::Col(c) => frame.cols[*c].num(r),
        Expr::Neg(x) => eval_row(x, frame, r, sums, buf).map(|v| -v),
        Expr::Bin(op, a, b) => {
            let av = eval_row(a, frame, r, sums, buf)?;
            let bv = eval_row(b, frame, r, sums, buf)?;
            match op {
                '+' => Some(av + bv),
                '-' => Some(av - bv),
                '*' => Some(av * bv),
                '/' => (bv != 0.0).then_some(av / bv),
                _ => None,
            }
        }
        Expr::Call(func, args) => match func {
            Func::Abs => eval_row(args.first()?, frame, r, sums, buf).map(f64::abs),
            Func::Round => {
                let v = eval_row(args.first()?, frame, r, sums, buf)?;
                let digits = args.get(1).and_then(|d| eval_row(d, frame, r, sums, buf)).unwrap_or(0.0);
                let factor = 10f64.powi(digits.clamp(-6.0, 6.0) as i32);
                Some((v * factor).round() / factor)
            }
            Func::Floor => eval_row(args.first()?, frame, r, sums, buf).map(f64::floor),
            Func::Ceil => eval_row(args.first()?, frame, r, sums, buf).map(f64::ceil),
            Func::Sqrt => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v >= 0.0).then(|| v.sqrt())),
            Func::Log10 => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v > 0.0).then(|| v.log10())),
            Func::Ln => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v > 0.0).then(|| v.ln())),
            Func::Coalesce => args.iter().find_map(|a| eval_row(a, frame, r, sums, buf)),
            Func::Pct => {
                let Expr::Col(c) = args.first()? else { return None };
                let total = sums[*c]?;
                (total != 0.0).then(|| frame.cols[*c].num(r).map(|v| v / total * 100.0)).flatten()
            }
            Func::Len => {
                let Expr::Col(c) = args.first()? else { return None };
                let col = &frame.cols[*c];
                if col.is_null(r) {
                    return None;
                }
                if let Some(s) = col.str(r) {
                    return Some(s.chars().count() as f64);
                }
                buf.clear();
                col.write(r, buf);
                Some(buf.len() as f64)
            }
        },
    }
}

fn lex_expr(src: &str) -> Result<Vec<Tok>> {
    let mut out = vec![];
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'+' => {
                out.push(Tok::Plus);
                i += 1;
            }
            b'-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            b'*' => {
                out.push(Tok::Star);
                i += 1;
            }
            b'/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            b'(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            b',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            b'`' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
                if i >= bytes.len() {
                    bail!("Unclosed backtick in formula");
                }
                out.push(Tok::Ident(src[start..i].to_string()));
                i += 1;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let n: f64 = src[start..i].parse().map_err(|_| anyhow!("Invalid number '{}'", &src[start..i]))?;
                out.push(Tok::Num(n));
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.') {
                    i += 1;
                }
                out.push(Tok::Ident(src[start..i].to_string()));
            }
            other => bail!("Unexpected character '{}' in formula", other as char),
        }
    }
    Ok(out)
}

struct ExprParser<'a> {
    toks: &'a [Tok],
    pos: usize,
    frame: &'a Frame,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn parse_add(&mut self) -> Result<Expr> {
        let mut lhs = self.parse_mul()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Tok::Plus => '+',
                Tok::Minus => '-',
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_mul()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_mul(&mut self) -> Result<Expr> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Tok::Star => '*',
                Tok::Slash => '/',
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<Expr> {
        if matches!(self.peek(), Some(Tok::Minus)) {
            self.pos += 1;
            return Ok(Expr::Neg(Box::new(self.parse_unary()?)));
        }
        self.parse_primary()
    }
    fn parse_primary(&mut self) -> Result<Expr> {
        let tok = self.peek().cloned().ok_or_else(|| anyhow!("Unexpected end of formula"))?;
        self.pos += 1;
        match tok {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::LParen => {
                let inner = self.parse_add()?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    bail!("Unclosed '(' in formula");
                }
                self.pos += 1;
                Ok(inner)
            }
            Tok::Ident(name) => {
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.pos += 1;
                    let mut args = vec![];
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            args.push(self.parse_add()?);
                            if matches!(self.peek(), Some(Tok::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        bail!("Unclosed '(' in call to {name}()");
                    }
                    self.pos += 1;
                    let Some(func) = Func::parse(&name.to_ascii_lowercase()) else {
                        bail!("Unknown function '{name}'. Supported: abs, round, floor, ceil, sqrt, log, ln, coalesce, pct, len");
                    };
                    return Ok(Expr::Call(func, args));
                }
                let col = self
                    .frame
                    .fields
                    .iter()
                    .position(|f| f.name == name)
                    .or_else(|| self.frame.fields.iter().position(|f| f.name.eq_ignore_ascii_case(&name)))
                    .ok_or_else(|| anyhow!("Unknown column '{name}'"))?;
                Ok(Expr::Col(col))
            }
            other => bail!("Unexpected token {other:?} in formula"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(re: &MiniRegex, text: &str) -> bool {
        re.is_match(text, &mut Memo::default())
    }

    #[test]
    fn mini_regex_supports_anchors_classes_groups_and_alternation() {
        let re = MiniRegex::compile(r"^(us|eu)_[0-9]+$").unwrap();
        assert!(hit(&re, "US_42"));
        assert!(hit(&re, "eu_007"));
        assert!(!hit(&re, "ap_42"));
        assert!(!hit(&re, "prefix_us_42"));

        let re2 = MiniRegex::compile(r"err_\d+\w*").unwrap();
        assert!(hit(&re2, "fatal ERR_503_timeout"));
        assert!(!hit(&re2, "ok_200"));
    }

    /// The definition of a match, tried from every character on its own.
    fn matches_from_some_start(re: &MiniRegex, hay: &str) -> bool {
        fn go(re: &MiniRegex, pc: usize, text: &[char], at: usize, been: &mut std::collections::HashSet<(usize, usize)>) -> bool {
            if !been.insert((pc, at)) {
                return false;
            }
            let ch = text.get(at).copied();
            match &re.prog[pc] {
                Inst::Match => true,
                Inst::Jmp(to) => go(re, *to, text, at, been),
                Inst::Split(a, b) => go(re, *a, text, at, been) || go(re, *b, text, at, been),
                Inst::Start => at == 0 && go(re, pc + 1, text, at, been),
                Inst::End => ch.is_none() && go(re, pc + 1, text, at, been),
                Inst::Char(c) => ch == Some(*c) && go(re, pc + 1, text, at + 1, been),
                Inst::Any => ch.is_some_and(|c| c != '\n') && go(re, pc + 1, text, at + 1, been),
                Inst::Class { neg, ranges } => ch.is_some_and(|c| ranges.iter().any(|r| (r.0..=r.1).contains(&c)) != *neg) && go(re, pc + 1, text, at + 1, been),
            }
        }
        let text: Vec<char> = hay.chars().flat_map(char::to_lowercase).collect();
        (0..=text.len()).any(|at| go(re, 0, &text, at, &mut Default::default()))
    }

    #[test]
    fn one_pass_finds_what_every_start_would() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        let atoms = ["a", "b", ".", "[ab]", "[^a]", r"\d", r"\w", "(a|b1)", "(ab)*", "a+", "b?", ".*", "^", "$", "|", "(^a|b$)"];
        let (mut yes, mut no) = (0, 0);
        for _ in 0..4_000 {
            let pattern: String = (0..1 + rnd(5)).map(|_| atoms[rnd(atoms.len())]).collect();
            let Ok(re) = MiniRegex::compile(&pattern) else { continue };
            // What was learned from one text holds for the next.
            let mut memo = Memo::default();
            for _ in 0..8 {
                let text: String = (0..rnd(9)).map(|_| ["a", "B", "1", " ", "\n", "É", "İ"][rnd(7)]).collect();
                let want = matches_from_some_start(&re, &text);
                assert_eq!(re.is_match(&text, &mut memo), want, "/{pattern}/ on {text:?}");
                if want { yes += 1 } else { no += 1 }
            }
        }
        assert!(yes > 1000 && no > 1000, "{yes} {no}");
    }

    #[test]
    fn a_pattern_with_too_many_states_forgets_some() {
        // Which of the last twelve letters were an `a` makes 4,096 states.
        let re = MiniRegex::compile("a[abé]...........c$").unwrap();
        let (mut memo, mut seed) = (Memo::default(), 7u32);
        for len in [40_000, 3, 20, 40_000] {
            let mut text: String = (0..len).map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ['a', 'b', 'é', 'b'][(seed >> 16) as usize % 4]
            }).collect();
            text.push('c');
            let letters: Vec<char> = text.chars().collect();
            let want = letters.len() >= 14 && letters[letters.len() - 14] == 'a';
            assert_eq!(re.is_match(&text, &mut memo), want);
            assert!(memo.states.len() <= MAX_STATES);
        }
        assert!(memo.states.len() > 100);
    }

    #[test]
    fn long_values_take_time_in_proportion() {
        // Trying again from every character would take 40,000,000,000 steps.
        let text = "word ".repeat(40_000);
        assert!(!hit(&MiniRegex::compile(r".*\d").unwrap(), &text));
        assert!(!hit(&MiniRegex::compile(r"[a-z ]+!$").unwrap(), &text));
        assert!(hit(&MiniRegex::compile(r"d.*word $").unwrap(), &text));
    }

    #[test]
    fn computes_derived_columns_cleanly() {
        let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("rev", Ty::Float), Field::new("cost", Ty::Float)]);
        for (c, r, co) in [("Oslo", 100.0, 40.0), ("Rome", 200.0, 50.0), ("Paris", 100.0, 100.0)] {
            f.cols[0].push_str(c);
            f.cols[1].push_float(r);
            f.cols[2].push_float(co);
            f.len += 1;
        }
        let (field, col) = eval_column(&f, "margin_pct = round((rev - cost) / rev * 100, 1)").unwrap();
        assert_eq!(field.name, "margin_pct");
        assert_eq!(col.num(0), Some(60.0));
        assert_eq!(col.num(1), Some(75.0));
        assert_eq!(col.num(2), Some(0.0));

        let (_, share) = eval_column(&f, "share = pct(rev)").unwrap();
        assert_eq!(share.num(0), Some(25.0));
        assert_eq!(share.num(1), Some(50.0));

        let (_, clen) = eval_column(&f, "city_len = len(city)").unwrap();
        assert_eq!(clen.num(0), Some(4.0));
        assert_eq!(clen.num(2), Some(5.0));
    }
}
