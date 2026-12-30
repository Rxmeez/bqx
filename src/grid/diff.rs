//! Two results side by side in one sheet. Every column is there twice, with the
//! rows lined up, so switching sides only swaps which copy is on screen: the
//! cursor, the scroll, the filters and the sorts stay as they are.
use super::frame::{Col, Data, Frame};
use super::sheet::{Filter, Kind, Op, Sheet};
use super::{FxHashMap, FxHashSet, FxHasher, par_map, parts};
use crate::bq::types::{Field, Ty, Unit};
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

/// One of the two results.
#[derive(Clone)]
pub struct Side {
    pub name: String,
    pub frame: Arc<Frame>,
    /// Rows the result has, of which `frame` may hold the first part only.
    pub total: u64,
}

/// How a row of one result finds its partner in the other.
#[derive(Clone, Debug, PartialEq)]
pub enum By {
    Columns(Vec<String>),
    Position,
    /// Nothing identifies a row, so only equal rows are partners.
    Whole,
}

/// Cost & latency delta between Before and After runs in `VerifyRefactor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefactorDelta {
    pub old_bytes: u64,
    pub new_bytes: u64,
    pub old_ms: i64,
    pub new_ms: i64,
}

impl RefactorDelta {
    pub fn summary(&self, usd_per_tib: f64) -> String {
        let a_cost = crate::util::cost(self.old_bytes, usd_per_tib);
        let b_cost = crate::util::cost(self.new_bytes, usd_per_tib);
        let pct = if self.old_bytes > 0 {
            let d = (self.new_bytes as f64 - self.old_bytes as f64) / self.old_bytes as f64 * 100.0;
            format!(" ({:+.0}%)", d)
        } else {
            String::new()
        };
        format!(
            "Cost {} → {}{pct} · Time {} → {}",
            crate::util::usd(a_cost),
            crate::util::usd(b_cost),
            crate::util::duration(self.old_ms),
            crate::util::duration(self.new_ms)
        )
    }

    pub fn improved(&self) -> bool {
        self.new_bytes <= self.old_bytes
    }
}

#[derive(Clone, Debug)]
pub struct Diff {
    /// The side on screen.
    pub old: bool,
    pub names: [String; 2],
    pub by: By,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub same: usize,
    /// Columns only one side has: gone, then new.
    pub lost: usize,
    pub gained: usize,
    /// Rows compared and rows there are, for each side that is not all here.
    pub part: [Option<(u64, u64)>; 2],
    /// BigQuery did the comparison, and kept the equal rows to itself.
    pub sql: bool,
    /// Optional refactor verification cost & latency delta.
    pub refactor: Option<RefactorDelta>,
    /// For each column of the frame: its side, and the same column of the other.
    pub(super) cols: Vec<Place>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Place {
    /// `None` for the column that says what happened, and for keys that are
    /// there only once.
    pub old: Option<bool>,
    pub twin: Option<usize>,
    /// Some cell of this column changed.
    pub hot: bool,
}

impl Diff {
    pub fn twin(&self, src: usize) -> Option<usize> {
        self.cols[src].twin
    }
    /// The column has changed cells.
    pub fn hot(&self, src: usize) -> bool {
        self.cols[src].hot
    }
    /// For a column only one side has: whether it is the old one.
    pub fn alone(&self, src: usize) -> Option<bool> {
        self.cols[src].old.filter(|_| self.cols[src].twin.is_none())
    }
    /// The old copy of a column that both sides have.
    pub fn is_old(&self, src: usize) -> bool {
        self.cols[src].old == Some(true) && self.cols[src].twin.is_some()
    }
    /// The side on screen does not have this cell.
    pub fn absent(&self, f: &Frame, src: usize, row: usize) -> bool {
        if src == 0 {
            return false;
        }
        self.alone(src).is_some_and(|old| old != self.old)
            || match f.cols[0].str(row) {
                Some("added") => self.old,
                Some("removed") => !self.old,
                _ => false,
            }
    }
    pub fn changed(&self, f: &Frame, src: usize, row: usize) -> bool {
        self.cols[src].hot && f.cols[0].str(row) == Some("changed") && self.cols[src].twin.is_some_and(|t| !same(f, src, row, f, t, row))
    }
    /// A missing cell shows nothing, unless it is the key that names the row.
    pub fn blank(&self, src: usize) -> bool {
        self.alone(src).is_some() || (self.sql && self.cols[src].twin.is_some())
    }
    pub fn differs(&self) -> bool {
        self.added + self.removed + self.changed > 0
    }
}

/// Sums of FLOAT64 differ in their last digits from run to run.
fn close(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(b.abs())
}

fn number(f: &Field) -> bool {
    f.ty.numeric() && !f.repeated
}

fn same(a: &Frame, ca: usize, i: usize, b: &Frame, cb: usize, j: usize) -> bool {
    let (x, y) = (&a.cols[ca], &b.cols[cb]);
    if x.is_null(i) || y.is_null(j) {
        return x.is_null(i) == y.is_null(j);
    }
    match (&x.data, &y.data) {
        (Data::Int(p), Data::Int(q)) | (Data::Ts(p), Data::Ts(q)) => p[i] == q[j],
        (Data::Float(p), Data::Float(q)) => close(p[i], q[j]),
        (Data::Bool(p), Data::Bool(q)) => p[i] == q[j],
        (Data::Text(p), Data::Text(q)) if p.get(i) == q.get(j) => true,
        // Large NUMERIC values differ in digits a float cannot hold.
        (Data::Text(_), Data::Text(_)) if a.fields[ca].ty == b.fields[cb].ty => false,
        _ if number(&a.fields[ca]) && number(&b.fields[cb]) => matches!((x.num(i), y.num(j)), (Some(p), Some(q)) if close(p, q)),
        _ => a.text(ca, i) == b.text(cb, j),
    }
}

/// One hash per row of a column. `text` makes columns of two types comparable.
fn hashes(c: &Col, n: usize, text: bool) -> Vec<u64> {
    let part = |rows: Range<usize>| {
        let mut buf = String::new();
        let one = |r| {
            if c.is_null(r) {
                return 1;
            }
            let mut h = FxHasher::default();
            match &c.data {
                Data::Int(v) | Data::Ts(v) if !text => v[r].hash(&mut h),
                Data::Text(t) => t.get(r).hash(&mut h),
                _ => {
                    buf.clear();
                    c.write(r, &mut buf);
                    buf.hash(&mut h);
                }
            }
            h.finish()
        };
        rows.map(one).collect::<Vec<u64>>()
    };
    par_map(parts(n), part).concat()
}

fn mix(into: &mut [u64], with: &[u64]) {
    into.iter_mut().zip(with).for_each(|(a, b)| *a = (a.rotate_left(5) ^ b).wrapping_mul(0x517c_c1b7_2722_0a95));
}

/// The keys as a set, or nothing when one comes twice.
fn unique(keys: &[u64]) -> Option<FxHashSet<u64>> {
    let mut seen = FxHashSet::with_capacity_and_hasher(keys.len(), Default::default());
    keys.iter().all(|k| seen.insert(*k)).then_some(seen)
}

/// Hashes of a set of columns, for both sides.
type Keys = [Vec<u64>; 2];

struct Match<'a> {
    a: &'a Frame,
    b: &'a Frame,
    /// Columns both have, in the order of the new result.
    both: Vec<(usize, usize)>,
    /// Cached per-column hashes so multi-column key search never hashes a column twice.
    cache: RefCell<Vec<Option<Keys>>>,
}

impl Match<'_> {
    fn new<'a>(a: &'a Frame, b: &'a Frame, both: Vec<(usize, usize)>) -> Match<'a> {
        let cache = RefCell::new(vec![None; both.len()]);
        Match { a, b, both, cache }
    }

    fn hash(&self, i: usize) -> Keys {
        if let Some(k) = &self.cache.borrow()[i] {
            return k.clone();
        }
        let (a, b) = self.both[i];
        let text = self.a.fields[a].ty != self.b.fields[b].ty || self.a.fields[a].repeated != self.b.fields[b].repeated;
        let k = [hashes(&self.a.cols[a], self.a.len, text), hashes(&self.b.cols[b], self.b.len, text)];
        self.cache.borrow_mut()[i] = Some(k.clone());
        k
    }

    fn hash_all(&self, by: impl IntoIterator<Item = usize>) -> Keys {
        let mut k = [vec![7; self.a.len], vec![7; self.b.len]];
        for i in by {
            // Ensure cached, then mix directly without cloning the whole Keys pair.
            if self.cache.borrow()[i].is_none() {
                let _ = self.hash(i);
            }
            let c = self.cache.borrow();
            let h = c[i].as_ref().unwrap();
            mix(&mut k[0], &h[0]);
            mix(&mut k[1], &h[1]);
        }
        k
    }

    fn role(&self, i: usize) -> Option<bool> {
        let (a, b) = self.both[i];
        measure(&self.a.fields[a]).and(measure(&self.b.fields[b]))
    }

    /// The columns whose values name each row once in both results.
    fn key(&self) -> Option<(Vec<usize>, Keys)> {
        let few = self.a.len.min(self.b.len).max(1) as f64;
        // Share of rows that find a partner, when the keys are unique.
        let shared = |k: &Keys| -> Option<f64> {
            let mut sets = par_map(vec![&k[0], &k[1]], |k| unique(k)).into_iter();
            let (x, y) = (sets.next()??, sets.next()??);
            Some(x.iter().filter(|v| y.contains(v)).count() as f64 / few)
        };
        let mut best: Option<(f64, Vec<usize>, Keys)> = None;
        let mut measure: Option<(f64, Vec<usize>, Keys)> = None;
        let mut names = vec![];
        for i in 0..self.both.len() {
            let Some(m) = self.role(i) else { continue };
            if !m {
                names.push(i);
            }
            let k = self.hash(i);
            let Some(s) = shared(&k) else { continue };
            let slot = if m { &mut measure } else { &mut best };
            if slot.as_ref().is_none_or(|b| s > b.0) {
                *slot = Some((s, vec![i], k));
            }
            if !m && s == 1.0 {
                break;
            }
        }
        // Several columns together, as after GROUP BY: from the left until every
        // row has a name of its own, then without those that add nothing.
        if best.as_ref().is_none_or(|b| b.0 < 0.5) && names.len() > 1 {
            let mut by: Vec<usize> = vec![];
            for &i in names.iter().take(8) {
                by.push(i);
                let k = self.hash_all(by.iter().copied());
                if by.len() == 1 || shared(&k).is_none() {
                    continue;
                }
                for i in by.clone() {
                    let less: Vec<usize> = by.iter().copied().filter(|x| *x != i).collect();
                    if less.len() > 1 && shared(&self.hash_all(less.iter().copied())).is_some() {
                        by = less;
                    }
                }
                let k = self.hash_all(by.iter().copied());
                let s = shared(&k).unwrap_or(0.0);
                if best.as_ref().is_none_or(|b| s > b.0) {
                    best = Some((s, by, k));
                }
                break;
            }
        }
        // A number that happens to be unique is a poor name unless it fits well.
        best.or(measure.filter(|m| m.0 >= 0.5)).map(|(_, by, k)| (by, k))
    }

    fn rows_equal(&self, i: usize, j: usize) -> bool {
        self.both.iter().all(|&(a, b)| same(self.a, a, i, self.b, b, j))
    }
}

/// Whether a column that could name a row is more likely a measure; nothing
/// for a column that cannot name one.
pub fn measure(f: &Field) -> Option<bool> {
    if f.repeated || matches!(f.ty, Ty::Float | Ty::Record | Ty::Json | Ty::Geography | Ty::Range | Ty::Interval) {
        return None;
    }
    let n = f.name.to_lowercase();
    let id = n == "id" || ["_id", "_key", "_no", "_code", "_number"].iter().any(|e| n.ends_with(e)) || f.name.ends_with("Id") || f.name.ends_with("ID");
    let part = ["year", "quarter", "month", "week", "day", "hour", "minute", "weekday"].iter().any(|p| n == *p || n.ends_with(&format!("_{p}")));
    Some(number(f) && !id && !part)
}

/// Partners by key. Equal keys pair up in order: first with first.
fn partners(k: &Keys) -> Vec<Option<u32>> {
    let mut first: FxHashMap<u64, u32> = FxHashMap::with_capacity_and_hasher(k[0].len(), Default::default());
    let mut next = vec![u32::MAX; k[0].len()];
    for (i, h) in k[0].iter().enumerate().rev() {
        if let Some(n) = first.insert(*h, i as u32) {
            next[i] = n;
        }
    }
    k[1].iter()
        .map(|h| {
            let at = first.get_mut(h).filter(|i| **i != u32::MAX)?;
            let i = *at;
            *at = next[i as usize];
            Some(i)
        })
        .collect()
}

/// Compares two results. `pins` names key columns the user chose.
pub fn compare(old: &Side, new: &Side, pins: &[String]) -> Result<Sheet, String> {
    let (a, b) = (&*old.frame, &*new.frame);
    let mut free: Vec<Option<usize>> = (0..a.fields.len()).map(Some).collect();
    let both: Vec<(usize, usize)> = (0..b.fields.len())
        .filter_map(|j| {
            let i = free.iter().position(|i| i.is_some_and(|i| a.fields[i].name.eq_ignore_ascii_case(&b.fields[j].name)))?;
            free[i].take().map(|i| (i, j))
        })
        .collect();
    if both.is_empty() {
        return Err("These two results have no column in common".into());
    }
    let m = Match::new(a, b, both);
    let pinned: Vec<usize> = (0..m.both.len()).filter(|&i| pins.contains(&b.fields[m.both[i].1].name)).collect();

    let named = |key: &[usize]| By::Columns(key.iter().map(|&i| b.fields[m.both[i].1].name.clone()).collect());
    let (by, key, pairs) = if !pinned.is_empty() {
        let k = m.hash_all(pinned.iter().copied());
        (named(&pinned), pinned, partners(&k))
    } else if (a.len, b.len) == (1, 1) {
        (By::Position, vec![], vec![Some(0)])
    } else if let Some((by, k)) = m.key() {
        (named(&by), by, partners(&k))
    } else {
        // Without a name for the rows, their order is the next best thing, unless
        // it is clearly not the same.
        let whole = partners(&m.hash_all(0..m.both.len()));
        let in_place = (0..a.len.min(b.len)).filter(|&i| m.rows_equal(i, i)).count();
        if a.len != b.len || whole.iter().flatten().count() > in_place {
            (By::Whole, (0..m.both.len()).collect(), whole)
        } else {
            (By::Position, vec![], (0..b.len as u32).map(Some).collect())
        }
    };

    // Rows in the order of the new result; a removed row stays behind the row it followed.
    let mut home = vec![None; a.len];
    pairs.iter().enumerate().for_each(|(j, p)| {
        if let Some(i) = p {
            home[*i as usize] = Some(j);
        }
    });
    let mut gone: Vec<(usize, u32)> = vec![];
    let mut after = 0;
    for (i, h) in home.iter().enumerate() {
        match h {
            Some(j) => after = j + 1,
            None => gone.push((after, i as u32)),
        }
    }
    gone.sort();
    let mut rows: Vec<(Option<u32>, Option<u32>)> = Vec::with_capacity(b.len + gone.len());
    let mut gone = gone.into_iter().peekable();
    for (j, p) in pairs.iter().enumerate() {
        while let Some((_, i)) = gone.next_if(|g| g.0 <= j) {
            rows.push((Some(i), None));
        }
        rows.push((*p, Some(j as u32)));
    }
    rows.extend(gone.map(|(_, i)| (Some(i), None)));

    let part = |s: &Side| (s.total > s.frame.len as u64).then_some((s.frame.len as u64, s.total));
    let mut d = Diff { old: false, names: [old.name.clone(), new.name.clone()], by, added: 0, removed: 0, changed: 0, same: 0, lost: a.fields.len() - m.both.len(), gained: b.fields.len() - m.both.len(), part: [part(old), part(new)], sql: false, refactor: None, cols: vec![] };

    let mut what = Field::new("change", Ty::String);
    what.unit = Unit::Change;
    let (wide, high) = (b.fields.len(), a.fields.len());
    let fields = [what].into_iter().chain(b.fields.iter().cloned()).chain(a.fields.iter().cloned()).collect();
    d.cols.push(Place { old: None, twin: None, hot: false });
    d.cols.extend((0..wide).map(|_| Place { old: Some(false), twin: None, hot: false }));
    d.cols.extend((0..high).map(|_| Place { old: Some(true), twin: None, hot: false }));
    for &(i, j) in &m.both {
        d.cols[1 + j].twin = Some(1 + wide + i);
        d.cols[1 + wide + i].twin = Some(1 + j);
    }
    // What happened to each row, and which columns differ somewhere.
    let both = &m.both;
    let looked = par_map(parts(rows.len()), |p| {
        let mut hot = vec![false; both.len()];
        let words: Vec<&str> = rows[p]
            .iter()
            .map(|&(i, j)| match (i, j) {
                (None, _) => "added",
                (_, None) => "removed",
                (Some(i), Some(j)) => {
                    let mut diff = false;
                    for (&(ca, cb), hot) in both.iter().zip(&mut hot) {
                        let other = !same(a, ca, i as usize, b, cb, j as usize);
                        (diff, *hot) = (diff | other, *hot | other);
                    }
                    if diff { "changed" } else { "same" }
                }
            })
            .collect();
        (words, hot)
    });
    let mut change = Col::new(Ty::String, false);
    change.reserve_exact(rows.len(), rows.len() * 7);
    for (words, hot) in looked {
        for (&(ca, cb), _) in both.iter().zip(hot).filter(|x| x.1) {
            d.cols[1 + cb].hot = true;
            d.cols[1 + wide + ca].hot = true;
        }
        for w in words {
            *match w {
                "added" => &mut d.added,
                "removed" => &mut d.removed,
                "changed" => &mut d.changed,
                _ => &mut d.same,
            } += 1;
            change.push_str(w);
        }
    }
    // A key names its row on both sides, also when only one has the row.
    let fill = |j: usize, i: usize| key.iter().any(|&k| both[k] == (i, j));
    let cols = par_map((0..wide + high).collect(), |c| {
        // The column of its own side, and the one that can stand in for it.
        let twin = d.cols[1 + c].twin.map(|t| t - 1);
        let (own, other, new) = match c.checked_sub(wide) {
            None => (&b.cols[c], twin.map(|t| t - wide).filter(|&i| fill(c, i)).map(|i| &a.cols[i]), true),
            Some(i) => (&a.cols[i], twin.filter(|&j| fill(j, i)).map(|j| &b.cols[j]), false),
        };
        let f = if new { &b.fields[c] } else { &a.fields[c - wide] };
        let mut col = Col::new(f.ty, f.repeated);
        for &(ra, rb) in &rows {
            let (mine, theirs) = if new { (rb, ra) } else { (ra, rb) };
            match (mine, theirs, other) {
                (Some(r), ..) => col.push_from(own, r as usize),
                (None, Some(r), Some(other)) => col.push_from(other, r as usize),
                _ => col.push_null(),
            }
        }
        col
    });
    let f = Frame { fields, cols: [change].into_iter().chain(cols).collect(), len: rows.len() };

    let differs = d.differs();
    let keys: Vec<usize> = if d.by == By::Whole { vec![] } else { key.iter().map(|&k| 1 + m.both[k].1).collect() };
    let mut s = Sheet::new("compare", Kind::Data, Arc::new(f));
    s.cols.retain(|c| !d.is_old(c.src));
    s.cols.iter_mut().for_each(|c| c.pinned = c.src == 0 || keys.contains(&c.src));
    s.diff = Some(d);
    if differs {
        s.add_filter(only());
    }
    s.autosize();
    // Start on something worth looking at.
    s.first_change();
    Ok(s)
}

/// Hides the rows that did not change.
pub fn only() -> Filter {
    Filter { col: 0, op: Op::Ne, val: "same".into() }
}

impl Sheet {
    /// Shows the other side in place.
    pub fn flip(&mut self) {
        let Some(d) = &mut self.diff else { return };
        d.old = !d.old;
        for c in &mut self.cols {
            c.src = d.twin(c.src).unwrap_or(c.src);
        }
    }

    pub(super) fn first_change(&mut self) {
        self.next_change(false, true);
        let hot = self.visible_src().iter().position(|&c| self.diff.as_ref().is_some_and(|d| d.hot(c)));
        self.col = self.col.max(hot.unwrap_or(0));
    }

    /// Goes to the next changed cell, or added or removed row.
    pub fn next_change(&mut self, back: bool, here: bool) -> bool {
        let Some(d) = &self.diff else { return false };
        let (n, vis) = (self.rows.len(), self.visible_src());
        for step in 0..=n {
            let i = if back { (self.row + n - step % n.max(1)) % n.max(1) } else { (self.row + step) % n.max(1) };
            let Some(&r) = self.rows.get(i) else { return false };
            let r = r as usize;
            let word = self.frame.cols[0].str(r).unwrap_or("same");
            if word == "same" {
                continue;
            }
            if word != "changed" {
                if step > 0 || here {
                    self.row = i;
                    return true;
                }
                continue;
            }
            let hit = |c: &usize| d.changed(&self.frame, vis[*c], r);
            // On the first row only what lies ahead counts; the last step is that row again.
            let c = match (step, back) {
                (0, _) if here => (0..vis.len()).find(hit),
                (0, false) => (self.col + 1..vis.len()).find(hit),
                (0, true) => (0..self.col).rev().find(hit),
                (_, false) => (0..vis.len()).find(hit),
                (_, true) => (0..vis.len()).rev().find(hit),
            };
            if let Some(c) = c {
                (self.row, self.col) = (i, c);
                return true;
            }
        }
        false
    }

    /// Shows only the rows of one kind; the same kind again brings back all differences.
    pub fn only_change(&mut self, word: &str) {
        let f = Filter { col: 0, op: Op::Eq, val: word.into() };
        let again = self.filters.contains(&f);
        self.mark(false);
        self.filters.retain(|f| f.col != 0);
        let all = self.diff.as_ref().is_some_and(|d| d.sql);
        match again {
            true if all => {}
            true => self.filters.push(only()),
            false => self.filters.push(f),
        }
        self.rebuild();
    }

    /// Differences only, or every row.
    pub fn toggle_same(&mut self) {
        self.mark(false);
        let had = self.filters.len();
        self.filters.retain(|f| f.col != 0);
        if self.filters.len() == had {
            self.filters.push(only());
        }
        self.rebuild();
    }

    /// Both values of the cell under the cursor when they differ: old, new, and
    /// by how much for numbers.
    pub fn change_here(&self) -> Option<(String, String, String)> {
        let d = self.diff.as_ref()?;
        let (c, r) = (self.src()?, self.cur()?);
        let t = d.twin(c).filter(|_| d.changed(&self.frame, c, r))?;
        let (a, b) = if d.old { (c, t) } else { (t, c) };
        let show = |c: usize| if self.frame.cols[c].is_null(r) { "null".into() } else { self.frame.text(c, r) };
        let by = match (self.frame.cols[a].num(r), self.frame.cols[b].num(r)) {
            (Some(x), Some(y)) if number(&self.frame.fields[a]) && number(&self.frame.fields[b]) => {
                let n = y - x;
                let sign = if n > 0.0 { "+" } else { "" };
                let n = if n.abs() >= 1000.0 { crate::util::count(n.abs().round() as u64) } else { format!("{}", (n.abs() * 1e6).round() / 1e6) };
                let sign = if sign.is_empty() { "−" } else { sign };
                if x == 0.0 { format!("{sign}{n}") } else { format!("{sign}{n}, {sign}{:.1}%", ((y - x) / x).abs() * 100.0) }
            }
            _ => String::new(),
        };
        Some((show(a), show(b), by))
    }

    /// The row under the cursor with both sides next to each other.
    pub(super) fn both_sides(&self) -> Option<Sheet> {
        let (d, r) = (self.diff.as_ref()?, self.cur()?);
        let mut what = Field::new("change", Ty::String);
        what.unit = Unit::Change;
        let mut f = Frame::new(vec![Field::new("column", Ty::String), Field::new(&d.names[0], Ty::String), Field::new(&d.names[1], Ty::String), what]);
        for c in self.visible_src().into_iter().filter(|c| *c > 0) {
            f.cols[0].push_str(self.name(c));
            let twin = d.twin(c);
            let word = self.frame.cols[0].str(r);
            let sides = match (d.alone(c), twin) {
                (Some(true), _) => [Some(c), None],
                (Some(false), _) => [None, Some(c)],
                (None, Some(t)) if d.old => [Some(c), Some(t)],
                (None, None) => [Some(c), Some(c)],
                (None, t) => [t, Some(c)],
            };
            for (i, side) in sides.into_iter().enumerate() {
                let gone = word == Some(if i == 0 { "added" } else { "removed" });
                match side.filter(|&c| !gone && !self.frame.cols[c].is_null(r)) {
                    Some(c) => f.cols[1 + i].push_str(&self.frame.text(c, r)),
                    None => f.cols[1 + i].push_null(),
                }
            }
            f.cols[3].push_str(match d.alone(c) {
                Some(true) => "removed",
                Some(false) => "added",
                None if word == Some("changed") && !d.changed(&self.frame, c, r) => "same",
                None => word.unwrap_or("same"),
            });
            f.len += 1;
        }
        Some(Sheet::new(format!("row {}", self.row + 1), Kind::Record, Arc::new(f)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(cols: &[(&str, Ty)], rows: &[&[&str]]) -> Side {
        let mut f = Frame::new(cols.iter().map(|(n, t)| Field::new(n, *t)).collect());
        for r in rows {
            for (c, v) in f.cols.iter_mut().zip(*r) {
                if *v == "null" { c.push_null() } else { c.push_str(v) }
            }
            f.len += 1;
        }
        Side { name: "x".into(), total: f.len as u64, frame: Arc::new(f) }
    }

    fn words(s: &Sheet) -> Vec<String> {
        (0..s.frame.len).map(|r| s.frame.text(0, r)).collect()
    }

    const SALES: &[(&str, Ty)] = &[("city", Ty::String), ("orders", Ty::Int), ("revenue", Ty::Float)];

    #[test]
    fn finds_added_removed_and_changed_rows() {
        let a = side(SALES, &[&["Oslo", "1", "10"], &["Rome", "2", "20"], &["Bern", "3", "30"]]);
        let b = side(SALES, &[&["Bern", "3", "30.000000000001"], &["Oslo", "1", "15"], &["Kyiv", "9", "9"]]);
        let mut s = compare(&a, &b, &[]).unwrap();
        assert_eq!(words(&s), ["same", "changed", "removed", "added"], "a removed row stays near its neighbour");
        assert_eq!(s.diff.as_ref().unwrap().by, By::Columns(vec!["city".into()]));
        assert_eq!(s.rows, [1, 2, 3], "opens on the differences");
        assert_eq!((s.row, s.cell().unwrap().as_str()), (0, "15"), "and on the first changed value");
        assert_eq!(s.change_here().unwrap(), ("10".into(), "15".into(), "+5, +50.0%".into()));
        let (row, col, top) = (s.row, s.col, s.top);
        s.flip();
        assert_eq!((s.row, s.col, s.top, s.cell().unwrap().as_str()), (row, col, top, "10"));
        assert_eq!(s.change_here().unwrap().2, "+5, +50.0%", "the direction does not depend on the side");
        assert_eq!(s.frame.text(s.cols[1].src, 2), "Rome");
        s.flip();
        assert_eq!(s.frame.text(s.cols[1].src, 2), "Rome", "the key stays when the row is gone");
        assert!(s.diff.as_ref().unwrap().absent(&s.frame, 2, 2) && s.frame.cols[2].is_null(2));
    }

    #[test]
    fn walks_through_the_changes() {
        let c = &[("id", Ty::Int), ("a", Ty::Int), ("b", Ty::Int)];
        let a = side(c, &[&["1", "1", "1"], &["2", "2", "2"], &["3", "3", "3"]]);
        let b = side(c, &[&["1", "5", "6"], &["2", "2", "2"], &["4", "4", "4"], &["3", "3", "7"]]);
        let mut s = compare(&a, &b, &[]).unwrap();
        s.toggle_same();
        assert_eq!(s.rows.len(), 4);
        (s.row, s.col) = (0, 0);
        let mut seen = vec![];
        for _ in 0..5 {
            assert!(s.next_change(false, false));
            seen.push((s.row, s.src().unwrap()));
        }
        assert_eq!(seen, [(0, 2), (0, 3), (2, 3), (3, 3), (0, 2)], "it goes round");
        assert!(s.next_change(true, false));
        assert_eq!((s.row, s.src().unwrap()), (3, 3));
        s.only_change("added");
        assert_eq!(s.rows, [2]);
        s.only_change("added");
        assert_eq!(s.rows, [0, 2, 3]);
    }

    #[test]
    fn picks_the_columns_that_name_a_row() {
        // `n` is unique as well, and must not be taken for the key.
        let c = &[("n", Ty::Int), ("country", Ty::String), ("device", Ty::String)];
        let a = side(c, &[&["1", "NO", "web"], &["2", "NO", "app"], &["3", "IT", "web"]]);
        let b = side(c, &[&["3", "NO", "web"], &["4", "NO", "app"], &["5", "IT", "web"]]);
        let s = compare(&a, &b, &[]).unwrap();
        assert_eq!(s.diff.as_ref().unwrap().by, By::Columns(vec!["country".into(), "device".into()]));
        assert_eq!(words(&s), ["changed"; 3]);
        // The user knows better.
        let s = compare(&a, &b, &["n".into()]).unwrap();
        let d = s.diff.unwrap();
        assert_eq!((d.added, d.removed, d.changed), (2, 2, 1));
    }

    #[test]
    fn rows_without_a_key_use_their_place_or_the_whole_row() {
        let c = &[("name", Ty::String), ("n", Ty::Float)];
        let a = side(c, &[&["x", "1"], &["x", "2"], &["y", "3"]]);
        let moved = side(c, &[&["y", "3"], &["x", "1"], &["x", "2"]]);
        let d = compare(&a, &moved, &[]).unwrap().diff.unwrap();
        assert!(!d.differs(), "another order is no difference");
        let one = side(c, &[&["x", "1"], &["x", "5"], &["y", "3"]]);
        let d = compare(&a, &one, &[]).unwrap().diff.unwrap();
        assert_eq!((d.by.clone(), d.changed), (By::Position, 1));
        let twice = side(c, &[&["x", "1"], &["x", "1"], &["x", "2"], &["y", "3"]]);
        let d = compare(&a, &twice, &[]).unwrap().diff.unwrap();
        assert_eq!((d.by.clone(), d.added, d.removed), (By::Whole, 1, 0));
        // A total is one row, whatever its value.
        let t = &[("total", Ty::Int)];
        let s = compare(&side(t, &[&["5"]]), &side(t, &[&["7"]]), &[]).unwrap();
        assert_eq!(s.diff.unwrap().changed, 1);
    }

    #[test]
    fn columns_may_differ() {
        let a = side(&[("id", Ty::Int), ("Price", Ty::Int), ("old", Ty::String)], &[&["1", "5", "o"], &["2", "6", "null"]]);
        let b = side(&[("id", Ty::Int), ("new", Ty::String), ("price", Ty::Numeric)], &[&["1", "n", "5.0"], &["2", "n", "null"]]);
        let mut s = compare(&a, &b, &[]).unwrap();
        let d = s.diff.as_ref().unwrap();
        assert_eq!((d.lost, d.gained, d.changed, d.same), (1, 1, 1, 1), "5 is 5.0, and a new column changes no row");
        let shown = |s: &Sheet| s.visible_src().iter().map(|&c| (s.frame.fields[c].name.clone(), s.diff.as_ref().unwrap().absent(&s.frame, c, 0))).collect::<Vec<_>>();
        let names = |v: &[(&str, bool)]| v.iter().map(|(n, a)| (n.to_string(), *a)).collect::<Vec<_>>();
        assert_eq!(shown(&s), names(&[("change", false), ("id", false), ("new", false), ("price", false), ("old", true)]));
        s.flip();
        assert_eq!(shown(&s), names(&[("change", false), ("id", false), ("new", true), ("Price", false), ("old", false)]));
        let v = s.both_sides().unwrap();
        assert_eq!((0..v.frame.len).map(|r| v.frame.text(3, r)).collect::<Vec<_>>(), ["same", "added", "changed", "removed"]);
        let other = side(&[("z", Ty::Int)], &[&["1"]]);
        assert!(compare(&a, &other, &[]).is_err());
    }

    #[test]
    fn filters_and_sorts_survive_a_flip() {
        let a = side(SALES, &[&["Oslo", "1", "10"], &["Rome", "2", "20"]]);
        let b = side(SALES, &[&["Oslo", "8", "11"], &["Rome", "3", "21"]]);
        let mut s = compare(&a, &b, &[]).unwrap();
        s.goto_src(2);
        s.sort(super::super::sheet::Sort::Only(false));
        assert_eq!(s.rows, [1, 0]);
        s.flip();
        assert_eq!(s.rows, [1, 0], "rows stay where they are");
        s.mark(false);
        s.add_filter(s.cell_filter(true).unwrap());
        assert_eq!(s.rows, [1], "a filter means the side it was made on");
        s.flip();
        s.rebuild();
        assert_eq!(s.rows, [1]);
    }

    #[test]
    fn empty_results() {
        let a = side(SALES, &[]);
        let b = side(SALES, &[&["Oslo", "8", "11"]]);
        assert_eq!(compare(&a, &b, &[]).unwrap().diff.unwrap().added, 1);
        assert_eq!(compare(&b, &a, &[]).unwrap().diff.unwrap().removed, 1);
        let mut s = compare(&a, &a, &[]).unwrap();
        s.flip();
        assert!(!s.next_change(false, false) && !s.next_change(true, false));
    }
}
