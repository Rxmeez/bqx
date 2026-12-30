//! Lightweight name resolution: which tables and CTEs are visible at a point,
//! and which columns they expose. Works on incomplete SQL.
use super::lexer::{Kind, Token};
use crate::bq::types::{Field, TableRef, Ty};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, Range};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Table(TableRef),
    Cte(String),
    /// Token range inside the parentheses.
    Sub(Range<usize>),
}

#[derive(Clone, Debug)]
pub struct Rel {
    pub alias: String,
    pub target: Target,
}

pub struct Ctx<'a> {
    pub sql: &'a str,
    /// Tokens of the statement, without comments.
    pub toks: Vec<Token>,
    /// Billing project, used to resolve `dataset.table`.
    pub project: &'a str,
    pub ctes: Vec<(String, Range<usize>)>,
    /// For every bracket the token of the other one, and `NONE` elsewhere.
    pairs: Vec<u32>,
    /// Where a CTE is in `ctes`, by its name in lower case.
    named: HashMap<String, usize>,
    /// Columns already worked out. Every column of a CTE is looked up in the one
    /// before it, so without this each CTE of a chain multiplies the work by its
    /// number of columns.
    made: RefCell<Kept>,
}

/// Columns by the tokens of the query they come from, and the depth.
type Kept = HashMap<(Range<usize>, u8), Rc<[Field]>>;

/// Columns of a relation, without copying those of a table.
pub enum Cols<'c> {
    Table(&'c [Field]),
    Made(Rc<[Field]>),
}

impl Deref for Cols<'_> {
    type Target = [Field];
    fn deref(&self) -> &[Field] {
        match self {
            Self::Table(f) => f,
            Self::Made(f) => f,
        }
    }
}

const NONE: u32 = u32::MAX;

const AFTER_REL: &[&str] = &[
    "ON", "USING", "WHERE", "GROUP", "ORDER", "HAVING", "QUALIFY", "LIMIT", "LEFT", "RIGHT", "INNER", "FULL", "CROSS", "JOIN", "UNION", "EXCEPT",
    "INTERSECT", "WINDOW", "SELECT", "SET", "WHEN", "TABLESAMPLE", "FOR", "PIVOT", "UNPIVOT", "VALUES", "NATURAL", "WITH", "AS",
];

/// Resolves a dotted name. One-part names are never real tables here.
pub fn parse_path(p: &str, project: &str) -> Option<TableRef> {
    let p = p.trim_matches('`').replace('`', "");
    let mut it = p.rsplitn(3, '.');
    let (t, d) = (it.next()?, it.next()?);
    let pr = it.next().unwrap_or(project);
    (!t.is_empty() && !d.is_empty() && !pr.is_empty()).then(|| TableRef::new(pr, d, t))
}

impl<'a> Ctx<'a> {
    pub fn new(sql: &'a str, toks: &[Token], stmt: (usize, usize), project: &'a str) -> Self {
        let (lo, hi) = (toks.partition_point(|t| t.start < stmt.0), toks.partition_point(|t| t.end <= stmt.1));
        let toks: Vec<Token> = toks[lo..hi.max(lo)].iter().filter(|t| t.kind != Kind::Comment).copied().collect();
        let (mut pairs, mut open) = (vec![NONE; toks.len()], vec![]);
        for (i, t) in toks.iter().enumerate().filter(|(_, t)| t.kind == Kind::Punct) {
            match sql.as_bytes()[t.start] {
                b'(' | b'[' => open.push(i),
                b')' | b']' => {
                    if let Some(o) = open.pop() {
                        (pairs[o], pairs[i]) = (i as u32, o as u32);
                    }
                }
                _ => {}
            }
        }
        let mut c = Self { sql, toks, project, ctes: vec![], pairs, named: HashMap::new(), made: RefCell::default() };
        c.ctes = c.find_ctes();
        for (i, (n, _)) in c.ctes.iter().enumerate() {
            c.named.entry(n.to_ascii_lowercase()).or_insert(i);
        }
        c
    }

    fn cte(&self, name: &str) -> Option<&(String, Range<usize>)> {
        if self.ctes.is_empty() {
            return None;
        }
        self.named.get(&name.to_ascii_lowercase()).map(|&i| &self.ctes[i])
    }

    pub fn t(&self, i: usize) -> &'a str {
        self.toks.get(i).map_or("", |t| &self.sql[t.start..t.end])
    }
    pub fn is(&self, i: usize, w: &str) -> bool {
        self.t(i).eq_ignore_ascii_case(w)
    }

    /// Index of the token closing the bracket at `open`, or the end of input.
    pub fn close(&self, open: usize) -> usize {
        self.pairs.get(open).filter(|&&c| c != NONE && c as usize > open).map_or(self.toks.len(), |&c| c as usize)
    }

    fn name_at(&self, i: usize) -> Option<String> {
        let t = self.toks.get(i)?;
        matches!(t.kind, Kind::Ident | Kind::Quoted | Kind::Type).then(|| self.t(i).trim_matches('`').to_string())
    }

    fn find_ctes(&self) -> Vec<(String, Range<usize>)> {
        let mut out = vec![];
        for i in (1..self.toks.len()).filter(|&i| matches!(self.toks[i].kind, Kind::Ident | Kind::Quoted | Kind::Type)) {
            let lead = self.is(i - 1, "WITH") || self.is(i - 1, ",") || self.is(i - 1, "RECURSIVE");
            if lead && self.is(i + 1, "AS") && self.is(i + 2, "(")
                && let Some(n) = self.name_at(i)
            {
                out.push((n, i + 3..self.close(i + 2)));
            }
        }
        out
    }

    /// The innermost query containing token index `at`. Those beside it, joined
    /// by `UNION ALL` and the like, have tables of their own.
    pub fn block(&self, at: usize) -> Range<usize> {
        let sets = |i: usize| ["UNION", "INTERSECT", "EXCEPT"].iter().any(|k| self.is(i, k)) && (self.is(i + 1, "ALL") || self.is(i + 1, "DISTINCT")) && !(i > 0 && self.t(i - 1) == "|>");
        let (mut i, mut start, mut next, mut end) = (at.min(self.toks.len()), None, at, self.toks.len());
        while i > 0 {
            i -= 1;
            match self.t(i) {
                ")" | "]" => i = Some(self.pairs[i] as usize).filter(|&o| o < i).unwrap_or(i),
                "(" => {
                    if self.is(i + 1, "SELECT") || self.is(i + 1, "WITH") || self.is(i + 1, "FROM") {
                        (start, end) = (start.or(Some(i + 1)), self.close(i));
                        break;
                    }
                    next = self.close(i);
                }
                _ if start.is_none() && sets(i) => start = Some(i + 2),
                _ => {}
            }
        }
        while next < end && !sets(next) {
            next = if matches!(self.t(next), "(" | "[") { self.close(next) } else { next } + 1;
        }
        start.unwrap_or(0)..next.min(end)
    }

    /// Reads a table path at `i`, allowing dashes in unquoted project names.
    fn path(&self, i: usize) -> Option<(String, usize)> {
        let first = self.toks.get(i)?;
        if !matches!(first.kind, Kind::Ident | Kind::Quoted | Kind::Type) && !(first.kind == Kind::Keyword && self.is(i + 1, ".")) {
            return None;
        }
        let mut j = i + 1;
        while j < self.toks.len() && self.toks[j].start == self.toks[j - 1].end {
            let ok = matches!(self.t(j), "." | "-" | "*") || matches!(self.toks[j].kind, Kind::Ident | Kind::Quoted | Kind::Type | Kind::Number | Kind::Keyword);
            if !ok {
                break;
            }
            j += 1;
        }
        Some((self.sql[first.start..self.toks[j - 1].end].to_string(), j))
    }

    /// Relations in the FROM/JOIN/UPDATE clauses directly inside `r`.
    pub fn rels(&self, r: Range<usize>) -> Vec<Rel> {
        let mut out = vec![];
        let mut i = r.start;
        let mut in_from = false;
        while i < r.end {
            let w = self.t(i);
            let is = |k: &str| w.eq_ignore_ascii_case(k);
            let expects = match w.len() {
                1 => in_from && w == ",",
                4 => is("FROM") || is("JOIN") || is("INTO"),
                // `USING tbl` belongs to MERGE; `USING (col)` is a join.
                5 => is("MERGE") || (is("USING") && !self.is(i + 1, "(")),
                6 => is("UPDATE"),
                _ => false,
            };
            if in_from != expects && self.toks[i].kind == Kind::Keyword {
                let ends = ["SELECT", "WHERE", "GROUP", "ORDER", "HAVING", "QUALIFY", "LIMIT", "WINDOW", "SET", "UNION", "INTERSECT", "WHEN", "VALUES"];
                in_from = expects || !ends.iter().any(|k| is(k));
            }
            if !expects {
                i = if w == "(" { self.close(i) + 1 } else { i + 1 };
                continue;
            }
            i += 1;
            while self.is(i, "INTO") {
                i += 1;
            }
            let (target, mut next, default) = if self.is(i, "(") {
                let c = self.close(i);
                (Target::Sub(i + 1..c), c + 1, String::new())
            } else if self.is(i, "UNNEST") {
                i = self.close(i + 1) + 1;
                continue;
            } else if let Some((p, j)) = self.path(i) {
                let bare = p.trim_matches('`');
                let last = bare.rsplit('.').next().unwrap_or("").trim_matches('`').to_string();
                let cte = self.cte(bare);
                match (cte, parse_path(&p, self.project)) {
                    (Some(c), _) => (Target::Cte(c.0.clone()), j, last),
                    (None, Some(t)) => (Target::Table(t), j, last),
                    _ => {
                        i = j;
                        continue;
                    }
                }
            } else {
                continue;
            };
            let explicit = self.is(next, "AS");
            next += usize::from(explicit);
            let alias = self.name_at(next).filter(|n| next < r.end && !AFTER_REL.iter().any(|k| n.eq_ignore_ascii_case(k)));
            next += usize::from(alias.is_some());
            out.push(Rel { alias: alias.unwrap_or(default), target });
            i = next;
        }
        out
    }

    /// Every real table the statement reads or writes.
    pub fn tables(&self) -> Vec<TableRef> {
        let mut out: Vec<TableRef> = vec![];
        let blocks = std::iter::once(0..self.toks.len()).chain((0..self.toks.len()).filter(|&i| self.is(i, "(")).map(|i| i + 1..self.close(i)));
        for b in blocks {
            for r in self.rels(b) {
                if let Target::Table(t) = r.target
                    && !out.contains(&t)
                {
                    out.push(t);
                }
            }
        }
        out
    }

    /// Columns of a relation. `lookup` returns `None` for unknown schemas; it
    /// has to be the same for every call, as the answers are kept.
    pub fn columns<'c>(&self, t: &Target, lookup: &dyn Fn(&TableRef) -> Option<&'c [Field]>, depth: u8) -> Cols<'c> {
        let query = match t {
            _ if depth == 0 => None,
            Target::Table(r) => return Cols::Table(lookup(r).unwrap_or_default()),
            Target::Sub(r) => Some(r.clone()),
            Target::Cte(n) => self.cte(n).map(|c| c.1.clone()),
        };
        let Some(r) = query else { return Cols::Table(&[]) };
        let key = (r, depth);
        if let Some(f) = self.made.borrow().get(&key) {
            return Cols::Made(f.clone());
        }
        let f: Rc<[Field]> = self.projected(key.0.clone(), lookup, depth - 1).into();
        self.made.borrow_mut().insert(key, f.clone());
        Cols::Made(f)
    }

    /// Output columns of the SELECT inside `r`: aliases, bare names, and `*`.
    fn projected<'c>(&self, r: Range<usize>, lookup: &dyn Fn(&TableRef) -> Option<&'c [Field]>, depth: u8) -> Vec<Field> {
        let mut i = r.start;
        // Skip a nested WITH: its bodies are parenthesised.
        while i < r.end && !self.is(i, "SELECT") {
            i = if self.is(i, "(") { self.close(i) + 1 } else { i + 1 };
        }
        i += 1;
        while self.is(i, "DISTINCT") || self.is(i, "ALL") {
            i += 1;
        }
        let rels = self.rels(r.clone());
        let mut out: Vec<Field> = vec![];
        let mut start = i;
        while i <= r.end {
            let end = i == r.end || self.is(i, "FROM");
            if end || self.is(i, ",") {
                if i > start {
                    self.project_item(start..i, &rels, lookup, depth, &mut out);
                }
                start = i + 1;
            }
            if end {
                break;
            }
            i = if matches!(self.t(i), "(" | "[") { self.close(i) + 1 } else { i + 1 };
        }
        out
    }

    fn project_item<'c>(&self, r: Range<usize>, rels: &[Rel], lookup: &dyn Fn(&TableRef) -> Option<&'c [Field]>, depth: u8, out: &mut Vec<Field>) {
        let star = (r.start..r.end).find(|&i| self.t(i) == "*" && (i == r.start || self.t(i - 1) == "."));
        if let Some(s) = star.filter(|&s| s <= r.start + 2) {
            let q = (s > r.start).then(|| self.t(r.start));
            let except: Vec<_> = match self.is(s + 1, "EXCEPT") {
                true => (s + 2..self.close(s + 2)).filter_map(|i| self.name_at(i)).collect(),
                false => vec![],
            };
            for rel in rels.iter().filter(|x| q.is_none_or(|q| x.alias.eq_ignore_ascii_case(q))) {
                out.extend(self.columns(&rel.target, lookup, depth).iter().filter(|f| !except.contains(&f.name)).cloned());
            }
            return;
        }
        let last = r.end - 1;
        let Some(name) = self.name_at(last) else { return };
        let bare = r.len() == 1 || self.t(last - 1) == ".";
        let known = bare.then(|| {
            let q = (r.len() == 3).then(|| self.t(r.start));
            rels.iter()
                .filter(|x| q.is_none_or(|q| x.alias.eq_ignore_ascii_case(q)))
                .find_map(|x| self.columns(&x.target, lookup, depth).iter().find(|f| f.name.eq_ignore_ascii_case(&name)).cloned())
        });
        out.push(known.flatten().unwrap_or_else(|| Field::new(&name, Ty::String)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::lex;
    use super::*;

    fn rels(sql: &str) -> Vec<(String, Target)> {
        let c = Ctx::new(sql, &lex(sql), (0, sql.len()), "p");
        c.rels(0..c.toks.len()).into_iter().map(|r| (r.alias, r.target)).collect()
    }

    #[test]
    fn finds_tables_and_aliases() {
        let r = rels("select * from d.orders o left join `x-y.d.users` as u on o.id=u.id, d.third where a");
        let t = |p, t| Target::Table(TableRef::new(p, "d", t));
        assert_eq!(r, [("o".into(), t("p", "orders")), ("u".into(), t("x-y", "users")), ("third".into(), t("p", "third"))]);
    }

    #[test]
    fn unquoted_dashed_project() {
        assert_eq!(rels("select 1 from my-proj.d.t")[0].1, Target::Table(TableRef::new("my-proj", "d", "t")));
    }

    #[test]
    fn select_commas_are_not_tables() {
        assert_eq!(rels("select a.b, c.d from x.y").len(), 1);
        assert_eq!(rels("select extract(year from a.b), c.d from x.y").len(), 1);
    }

    #[test]
    fn cte_columns_flow_through_star() {
        let sql = "with a as (select id, sum(x) as total from d.t group by 1), b as (select * except(id) from a) select * from b";
        let c = Ctx::new(sql, &lex(sql), (0, sql.len()), "p");
        let schema = [Field::new("id", Ty::Int), Field::new("x", Ty::Int)];
        let look = |_: &TableRef| Some(&schema[..]);
        let names = |n: &str| c.columns(&Target::Cte(n.into()), &look, 8).iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("a"), ["id", "total"]);
        assert_eq!(names("b"), ["total"]);
        assert_eq!(c.tables(), [TableRef::new("p", "d", "t")]);
    }

    /// Forty columns through a chain of CTEs: without keeping what was worked
    /// out this takes forty times as long for each of them.
    #[test]
    fn columns_flow_through_a_long_chain() {
        let cols: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
        let mut sql = format!("with a0 as (select {} from d.t)", cols.join(", "));
        for i in 1..12 {
            sql += &format!(", a{i} as (select {}, x.c1 as again from a{} x)", cols.join(", "), i - 1);
        }
        let c = Ctx::new(&sql, &lex(&sql), (0, sql.len()), "p");
        let schema: Vec<Field> = cols.iter().map(|n| Field::new(n, Ty::Int)).collect();
        let look = |_: &TableRef| Some(&schema[..]);
        let of = |n: &str| c.columns(&Target::Cte(n.into()), &look, 8).iter().map(|f| (f.name.clone(), f.ty)).collect::<Vec<_>>();
        let a6 = of("A6");
        assert_eq!(a6.len(), 41);
        assert!(a6[..40].iter().zip(&cols).all(|(f, n)| f.0 == *n && f.1 == Ty::Int), "{a6:?}");
        // Too far from the table to know a type, but the names are there.
        assert_eq!(of("a11")[0], ("c0".into(), Ty::String));
        assert_eq!(of("a6"), a6, "asking for another CTE in between changes nothing");
    }

    #[test]
    fn self_referencing_cte_terminates() {
        let sql = "with recursive a as (select * from a) select * from a";
        let c = Ctx::new(sql, &lex(sql), (0, sql.len()), "p");
        assert!(c.columns(&Target::Cte("a".into()), &|_| None, 8).is_empty());
    }
}
