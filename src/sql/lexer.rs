//! GoogleSQL lexer. It never fails: unterminated strings and comments run to
//! the end of input, which is exactly how they should be coloured while typing.
use super::dict;
use super::is_ident;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Function,
    Type,
    Ident,
    Quoted,
    Str,
    Number,
    Comment,
    Param,
    Op,
    Punct,
    /// `{{ … }}` / `{% … %}`, so dbt models stay readable.
    Template,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, s: &'a str) -> &'a str {
        &s[self.start..self.end]
    }
    pub fn is(&self, s: &str, w: &str) -> bool {
        s[self.start..self.end].eq_ignore_ascii_case(w)
    }
}

pub fn lex(s: &str) -> Vec<Token> {
    let mut out = Vec::with_capacity(s.len() / 4);
    lex_from(s, 0, None, |t| {
        out.push(t);
        true
    });
    out
}

/// Brings the tokens of a text up to date after `old` of it was replaced and
/// now ends at `end`. Only those around the edit are read again, until one is
/// met that was there before: what follows depends on nothing else. Returns the
/// tokens that went, as they were, and how many are in their place at the index.
pub fn relex(s: &str, toks: &mut Vec<Token>, old: Range<usize>, end: usize) -> (Vec<Token>, Range<usize>) {
    let moved = |t: Token| Token { start: t.start + end - old.end, end: t.end + end - old.end, ..t };
    // A token looks at the byte behind it, and a word at the next token, for a `(`.
    let keep = toks.partition_point(|t| t.end < old.start).saturating_sub(1);
    let last = keep.checked_sub(1).map(|i| toks[i]);
    let (mut new, mut same) = (vec![], keep);
    let met = lex_from(s, last.map_or(0, |t| t.end), last, |t| {
        while toks.get(same).is_some_and(|x| x.start < old.end || moved(*x).start < t.start) {
            same += 1;
        }
        if t.start >= end && toks.get(same).is_some_and(|x| moved(*x) == t) {
            return false;
        }
        new.push(t);
        true
    });
    if !met {
        same = toks.len();
    }
    if end != old.end {
        toks[same..].iter_mut().for_each(|t| *t = moved(*t));
    }
    let now = keep..keep + new.len();
    (toks.splice(keep..same, new).collect(), now)
}

/// Hands over the tokens from `i` on, behind the token `last`, until `take`
/// refuses one. Says whether it did.
fn lex_from(s: &str, mut i: usize, mut last: Option<Token>, mut take: impl FnMut(Token) -> bool) -> bool {
    let b = s.as_bytes();
    while i < b.len() {
        let start = i;
        let c = b[i];
        let next = b.get(i + 1).copied().unwrap_or(0);
        let kind = match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            b'#' => {
                i = line_end(b, i);
                Kind::Comment
            }
            b'-' if next == b'-' => {
                i = line_end(b, i);
                Kind::Comment
            }
            b'/' if next == b'*' => {
                i = s[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                Kind::Comment
            }
            b'{' if next == b'{' || next == b'%' || next == b'#' => {
                let close = match next {
                    b'{' => "}}",
                    b'%' => "%}",
                    _ => "#}",
                };
                i = s[i + 2..].find(close).map_or(b.len(), |n| i + 2 + n + 2);
                Kind::Template
            }
            b'\'' | b'"' => {
                i = string_end(b, i);
                Kind::Str
            }
            b'`' => {
                i += 1;
                // An unclosed backtick must not swallow the rest of the query.
                while i < b.len() && b[i] != b'`' && b[i] != b'\n' {
                    i += 1;
                }
                if b.get(i) == Some(&b'`') {
                    i += 1;
                }
                Kind::Quoted
            }
            b'@' if next == b'@' || is_ident(next) => {
                i += 2;
                while i < b.len() && (is_ident(b[i]) || (next == b'@' && b[i] == b'.')) {
                    i += 1;
                }
                Kind::Param
            }
            b'0'..=b'9' => {
                i = number_end(b, i);
                Kind::Number
            }
            b'.' if next.is_ascii_digit() && !last.is_some_and(|t| t.end == i && matches!(t.kind, Kind::Ident | Kind::Quoted)) => {
                i = number_end(b, i);
                Kind::Number
            }
            _ if is_ident(c) => {
                while i < b.len() && is_ident(b[i]) {
                    i += 1;
                }
                let w = &s[start..i];
                let prefix = w.len() <= 2 && w.bytes().all(|x| matches!(x, b'r' | b'R' | b'b' | b'B'));
                if prefix && matches!(b.get(i), Some(b'\'' | b'"')) {
                    i = string_end(b, i);
                    Kind::Str
                } else {
                    let after_dot = last.is_some_and(|t| t.end == start && b[t.start] == b'.' && t.end - t.start == 1);
                    let call = b[i..].iter().find(|x| !x.is_ascii_whitespace()) == Some(&b'(');
                    classify(w, after_dot, call)
                }
            }
            b'(' | b')' | b',' | b';' | b'[' | b']' | b'.' | b'{' | b'}' => {
                i += 1;
                Kind::Punct
            }
            _ => {
                let two = [c, next];
                i += match &two {
                    b"|>" | b"=>" | b"<=" | b">=" | b"!=" | b"<>" | b"||" | b"<<" | b">>" | b"->" | b"+=" | b"-=" => 2,
                    _ => s[i..].chars().next().map_or(1, char::len_utf8),
                };
                Kind::Op
            }
        };
        let t = Token { kind, start, end: i };
        if !take(t) {
            return true;
        }
        last = Some(t);
    }
    false
}

fn classify(w: &str, after_dot: bool, call: bool) -> Kind {
    if after_dot {
        // Namespaced functions such as NET.HOST or ML.PREDICT.
        return if call { Kind::Function } else { Kind::Ident };
    }
    if call && dict::is_function(w) {
        return Kind::Function;
    }
    if dict::is_keyword(w) {
        return Kind::Keyword;
    }
    if dict::is_type(w) {
        return Kind::Type;
    }
    if call { Kind::Function } else { Kind::Ident }
}

fn line_end(b: &[u8], i: usize) -> usize {
    b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n)
}

fn string_end(b: &[u8], mut i: usize) -> usize {
    let q = b[i];
    let triple = b[i..].starts_with(&[q, q, q]);
    i += if triple { 3 } else { 1 };
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'\n' if !triple => return i,
            c if c == q && !triple => return i + 1,
            c if c == q && b[i..].starts_with(&[q, q, q]) => return i + 3,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

fn number_end(b: &[u8], mut i: usize) -> usize {
    if b[i] == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X')) {
        i += 2;
        while i < b.len() && b[i].is_ascii_hexdigit() {
            i += 1;
        }
        return i;
    }
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        i += 1;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        if b.get(i + 1 + sign).is_some_and(u8::is_ascii_digit) {
            i += 1 + sign;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    fn kinds(s: &str) -> Vec<(Kind, &str)> {
        lex(s).iter().map(|t| (t.kind, t.text(s))).collect()
    }

    #[test]
    fn basics() {
        assert_eq!(
            kinds("SELECT count(*) AS n, t.date FROM `a-b.c` -- hi"),
            [
                (Keyword, "SELECT"), (Function, "count"), (Punct, "("), (Op, "*"), (Punct, ")"), (Keyword, "AS"),
                (Ident, "n"), (Punct, ","), (Ident, "t"), (Punct, "."), (Ident, "date"), (Keyword, "FROM"),
                (Quoted, "`a-b.c`"), (Comment, "-- hi"),
            ]
        );
    }

    #[test]
    fn googlesql_strings() {
        assert_eq!(kinds(r#"r'a\'b' '''x'y''' b"z""#), [(Str, r"r'a\'b'"), (Str, "'''x'y'''"), (Str, "b\"z\"")]);
        assert_eq!(kinds("'open\nselect")[1], (Keyword, "select"));
    }

    #[test]
    fn context_sensitive_words() {
        assert_eq!(kinds("left(x) left join")[0].0, Function);
        assert_eq!(kinds("left(x) left join")[4].0, Keyword);
        assert_eq!(kinds("date '2024-01-01'")[0].0, Type);
        assert_eq!(kinds("date(x)")[0].0, Function);
        assert_eq!(kinds("x in (1)")[1].0, Keyword);
    }

    #[test]
    fn params_pipes_templates_numbers() {
        assert_eq!(kinds("@p |> {{ ref('x') }} 1.5e-3 # c").iter().map(|k| k.0).collect::<Vec<_>>(), [Param, Op, Template, Number, Comment]);
    }

    #[test]
    fn never_panics_and_covers_input() {
        for s in ["", "'", "`", "/*", "é→ü", "{{", "@", "\\", "0x", "1e", "'''", "select 'ünï", "€"] {
            for t in lex(s) {
                assert!(s.is_char_boundary(t.start) && s.is_char_boundary(t.end) && t.end > t.start, "{s}");
            }
        }
    }
}
