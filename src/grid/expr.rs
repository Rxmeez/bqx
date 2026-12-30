//! Zero-dependency linear-time regex matcher (`~regex` / `!~regex` grid filters)
//! and lightweight computed column evaluator (`+` in grid, e.g. `margin = rev - cost`).
use super::frame::{Col, Frame};
use crate::bq::types::{Field, Ty};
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
        Ok(Self { prog, anchored_start })
    }

    /// Returns true if any substring of `hay` matches the compiled pattern (case-insensitive).
    /// One pass over the text: a match may start at every character, so the
    /// first state joins the others at each of them.
    pub fn is_match(&self, hay: &str) -> bool {
        let mut chars = hay.chars().flat_map(char::to_lowercase).peekable();
        let mut cur = Vec::with_capacity(self.prog.len());
        let mut next = Vec::with_capacity(self.prog.len());
        let mut seen = vec![0u32; self.prog.len()];
        let mut mark = 1u32;
        if self.add(0, (true, chars.peek().is_none()), &mut cur, &mut seen, mark) {
            return true;
        }
        while let Some(ch) = chars.next() {
            if cur.is_empty() && self.anchored_start {
                return false;
            }
            let at = (false, chars.peek().is_none());
            next.clear();
            mark = mark.wrapping_add(1);
            for &pc in &cur {
                let ok = match &self.prog[pc] {
                    Inst::Char(c) => *c == ch,
                    Inst::Any => ch != '\n',
                    Inst::Class { neg, ranges } => ranges.iter().any(|&(a, b)| ch >= a && ch <= b) != *neg,
                    _ => false,
                };
                if ok && self.add(pc + 1, at, &mut next, &mut seen, mark) {
                    return true;
                }
            }
            if !self.anchored_start && self.add(0, at, &mut next, &mut seen, mark) {
                return true;
            }
            std::mem::swap(&mut cur, &mut next);
        }
        false
    }

    /// Adds the states reachable from `pc` without reading a character. `at`
    /// says whether this is the start and the end of the text. True on a match.
    fn add(&self, pc: usize, at: (bool, bool), list: &mut Vec<usize>, seen: &mut [u32], mark: u32) -> bool {
        if seen[pc] == mark {
            return false;
        }
        seen[pc] = mark;
        match self.prog[pc] {
            Inst::Match => return true,
            Inst::Jmp(to) => return self.add(to, at, list, seen, mark),
            Inst::Split(a, b) => return self.add(a, at, list, seen, mark) || self.add(b, at, list, seen, mark),
            Inst::Start => return at.0 && self.add(pc + 1, at, list, seen, mark),
            Inst::End => return at.1 && self.add(pc + 1, at, list, seen, mark),
            _ => list.push(pc),
        }
        false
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

#[derive(Clone, Debug)]
enum Expr {
    Num(f64),
    Col(usize),
    Neg(Box<Expr>),
    Bin(char, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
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

    let mut col = Col::new(Ty::Float, false);
    let mut buf = String::new();
    for r in 0..frame.len {
        match eval_row(&ast, frame, r, &col_sums, &mut buf) {
            Some(v) if v.is_finite() => col.push_float((v * 1e6).round() / 1e6),
            _ => col.push_null(),
        }
    }
    Ok((Field::new(&name, Ty::Float), col))
}

fn precompute_sums(e: &Expr, frame: &Frame, sums: &mut [Option<f64>]) {
    match e {
        Expr::Call(name, args) => {
            if name == "pct"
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
        Expr::Call(name, args) => match name.as_str() {
            "abs" => eval_row(args.first()?, frame, r, sums, buf).map(f64::abs),
            "round" => {
                let v = eval_row(args.first()?, frame, r, sums, buf)?;
                let digits = args.get(1).and_then(|d| eval_row(d, frame, r, sums, buf)).unwrap_or(0.0);
                let factor = 10f64.powi(digits.clamp(-6.0, 6.0) as i32);
                Some((v * factor).round() / factor)
            }
            "floor" => eval_row(args.first()?, frame, r, sums, buf).map(f64::floor),
            "ceil" => eval_row(args.first()?, frame, r, sums, buf).map(f64::ceil),
            "sqrt" => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v >= 0.0).then(|| v.sqrt())),
            "log" | "log10" => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v > 0.0).then(|| v.log10())),
            "ln" => eval_row(args.first()?, frame, r, sums, buf).and_then(|v| (v > 0.0).then(|| v.ln())),
            "coalesce" => args.iter().find_map(|a| eval_row(a, frame, r, sums, buf)),
            "pct" => {
                let Expr::Col(c) = args.first()? else { return None };
                let total = sums[*c]?;
                (total != 0.0).then(|| frame.cols[*c].num(r).map(|v| v / total * 100.0)).flatten()
            }
            "len" => {
                let Expr::Col(c) = args.first()? else { return None };
                if frame.cols[*c].is_null(r) {
                    return None;
                }
                buf.clear();
                frame.cols[*c].write(r, buf);
                Some(buf.chars().count() as f64)
            }
            _ => None,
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
                    let lower = name.to_ascii_lowercase();
                    if !matches!(lower.as_str(), "abs" | "round" | "floor" | "ceil" | "sqrt" | "log" | "log10" | "ln" | "coalesce" | "pct" | "len") {
                        bail!("Unknown function '{name}'. Supported: abs, round, floor, ceil, sqrt, log, ln, coalesce, pct, len");
                    }
                    return Ok(Expr::Call(lower, args));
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

    #[test]
    fn mini_regex_supports_anchors_classes_groups_and_alternation() {
        let re = MiniRegex::compile(r"^(us|eu)_[0-9]+$").unwrap();
        assert!(re.is_match("US_42"));
        assert!(re.is_match("eu_007"));
        assert!(!re.is_match("ap_42"));
        assert!(!re.is_match("prefix_us_42"));

        let re2 = MiniRegex::compile(r"err_\d+\w*").unwrap();
        assert!(re2.is_match("fatal ERR_503_timeout"));
        assert!(!re2.is_match("ok_200"));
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
        for _ in 0..20_000 {
            let pattern: String = (0..1 + rnd(5)).map(|_| atoms[rnd(atoms.len())]).collect();
            let Ok(re) = MiniRegex::compile(&pattern) else { continue };
            let text: String = (0..rnd(9)).map(|_| ["a", "B", "1", " ", "\n", "É"][rnd(6)]).collect();
            let want = matches_from_some_start(&re, &text);
            assert_eq!(re.is_match(&text), want, "/{pattern}/ on {text:?}");
            if want { yes += 1 } else { no += 1 }
        }
        assert!(yes > 1000 && no > 1000, "{yes} {no}");
    }

    #[test]
    fn long_values_take_time_in_proportion() {
        // Trying again from every character would take 40,000,000,000 steps.
        let text = "word ".repeat(40_000);
        assert!(!MiniRegex::compile(r".*\d").unwrap().is_match(&text));
        assert!(!MiniRegex::compile(r"[a-z ]+!$").unwrap().is_match(&text));
        assert!(MiniRegex::compile(r"d.*word $").unwrap().is_match(&text));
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
