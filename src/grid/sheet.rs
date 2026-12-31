//! A sheet is a view over a shared frame: row order, filters, column layout and
//! a cursor. Derived sheets (frequency, group, describe) own a new frame.
use super::expr::{Memo, MiniRegex};
use super::frame::{Col, Data, Frame, write_ts};
use super::{FxHashMap, FxHashSet, par_map, parts};
use crate::bq::types::{Field, Ty};
use crate::util::{Needle, width};
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

/// What a sort key does to the order there is. True means descending.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    /// This column after the others. The other way round it keeps its place,
    /// and the same again takes it out.
    Toggle(bool),
    /// Only this column. The same again clears it.
    Only(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Contains,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Null,
    NotNull,
    NotContains,
    Regex,
    NotRegex,
    OneOf { vals: Vec<String>, include_null: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub col: usize,
    pub op: Op,
    pub val: String,
}

impl Filter {
    /// Parses `>10`, `!=x`, `=x`, `~regex`, `!~regex`, `!text`, `null`, `!null` or plain text.
    pub fn parse(col: usize, s: &str) -> Option<Self> {
        let s = s.trim();
        let (op, val) = match s {
            "" => return None,
            "null" => (Op::Null, ""),
            "!null" => (Op::NotNull, ""),
            _ => [
                ("!~", Op::NotRegex),
                ("~", Op::Regex),
                ("!=", Op::Ne),
                (">=", Op::Ge),
                ("<=", Op::Le),
                (">", Op::Gt),
                ("<", Op::Lt),
                ("=", Op::Eq),
                ("!", Op::NotContains),
            ]
                .into_iter()
                .find_map(|(p, op)| s.strip_prefix(p).map(|r| (op, r.trim())))
                .unwrap_or((Op::Contains, s)),
        };
        if matches!(op, Op::Regex | Op::NotRegex) && val.is_empty() {
            return None;
        }
        Some(Self { col, op, val: val.into() })
    }

    pub fn label(&self, f: &Frame) -> String {
        let n = &f.fields[self.col].name;
        match self.op {
            Op::Contains => format!("{n} ~ {}", self.val),
            Op::NotContains => format!("{n} !~ {}", self.val),
            Op::Regex => format!("{n} =~ /{}/", self.val),
            Op::NotRegex => format!("{n} !~= /{}/", self.val),
            Op::Null => format!("{n} is null"),
            Op::NotNull => format!("{n} not null"),
            Op::Eq => format!("{n} = {}", self.val),
            Op::Ne => format!("{n} ≠ {}", self.val),
            Op::Lt => format!("{n} < {}", self.val),
            Op::Le => format!("{n} ≤ {}", self.val),
            Op::Gt => format!("{n} > {}", self.val),
            Op::Ge => format!("{n} ≥ {}", self.val),
            Op::OneOf { ref vals, include_null } => {
                let mut items: Vec<&str> = vals.iter().map(String::as_str).collect();
                if include_null {
                    items.push("NULL");
                }
                if items.len() <= 3 {
                    format!("{n} in ({})", items.join(", "))
                } else {
                    format!("{n} in ({} values)", items.len())
                }
            }
        }
    }

    /// The label in at most `w` columns. The value says more than the name, so
    /// the name is cut first.
    pub fn short_label(&self, f: &Frame, w: usize) -> String {
        let (n, all) = (&f.fields[self.col].name, self.label(f));
        let rest = &all[n.len()..];
        let room = w.saturating_sub(crate::util::width(rest)).max(3);
        crate::util::fit(&format!("{}{rest}", crate::util::fit_mid(n, room)), w)
    }

    /// The filter with all that is worked out once for all rows.
    fn ready<'a>(&'a self, f: &'a Frame) -> Ready<'a> {
        let (col, field) = (&f.cols[self.col], &f.fields[self.col]);
        let number = if field.ty.numeric() && !field.repeated { self.val.replace(',', "") } else { String::new() };
        let one_of = match &self.op {
            Op::OneOf { vals, .. } => vals.iter().map(String::as_str).collect(),
            _ => FxHashSet::default(),
        };
        Ready {
            col,
            op: &self.op,
            val: &self.val,
            needle: Needle::new(&self.val),
            int: number.parse().ok(),
            num: number.parse().ok(),
            times: matches!(col.data, Data::Ts(_)).then(|| moments(&self.val)),
            regex: matches!(self.op, Op::Regex | Op::NotRegex).then(|| MiniRegex::compile(&self.val).ok()).flatten(),
            one_of,
        }
    }
}

/// The years 0 to 9999, in which times sort like their text does.
const TIMES: Range<i64> = -62_167_219_200_000_000..253_402_300_800_000_000;

/// The first moment whose text is not below `val`, and the first above it.
fn moments(val: &str) -> (i64, i64) {
    let first = |after: Ordering| {
        let (mut lo, mut hi, mut buf) = (TIMES.start, TIMES.end, String::new());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            buf.clear();
            write_ts(mid, &mut buf);
            if buf.as_str().cmp(val) < after { lo = mid + 1 } else { hi = mid }
        }
        lo
    };
    (first(Ordering::Equal), first(Ordering::Greater))
}

struct Ready<'a> {
    col: &'a Col,
    op: &'a Op,
    val: &'a str,
    needle: Needle,
    int: Option<i64>,
    num: Option<f64>,
    times: Option<(i64, i64)>,
    regex: Option<MiniRegex>,
    one_of: FxHashSet<&'a str>,
}

impl Ready<'_> {
    /// Keeps the rows that pass, in their order.
    fn keep(&self, rows: &mut Vec<u32>) {
        let (col, mut memo) = (self.col, Memo::default());
        match self.op {
            Op::Null => rows.retain(|&r| col.is_null(r as usize)),
            Op::NotNull => rows.retain(|&r| !col.is_null(r as usize)),
            Op::Contains => self.by_text(rows, |s| s.is_some_and(|s| self.needle.is_in(s))),
            Op::NotContains => self.by_text(rows, |s| !s.is_some_and(|s| self.needle.is_in(s))),
            Op::Regex | Op::NotRegex => {
                let yes = *self.op == Op::Regex;
                self.by_text(rows, |s| s.zip(self.regex.as_ref()).is_some_and(|(s, re)| re.is_match(s, &mut memo)) == yes)
            }
            Op::OneOf { include_null, .. } => self.by_text(rows, |s| s.map_or(*include_null, |s| self.one_of.contains(s))),
            Op::Eq => self.by_order(rows, [false, true, false], false),
            // Rows with a null are kept: "not this value" should not hide them.
            Op::Ne => self.by_order(rows, [true, false, true], true),
            Op::Lt => self.by_order(rows, [true, false, false], false),
            Op::Le => self.by_order(rows, [true, true, false], false),
            Op::Gt => self.by_order(rows, [false, false, true], false),
            Op::Ge => self.by_order(rows, [false, true, true], false),
        }
    }

    /// `ok` sees the text of a cell, or `None` for a null.
    fn by_text(&self, rows: &mut Vec<u32>, mut ok: impl FnMut(Option<&str>) -> bool) {
        let (col, mut buf) = (self.col, String::new());
        rows.retain(|&r| {
            let r = r as usize;
            if col.is_null(r) || matches!(col.data, Data::Text(_)) {
                return ok(col.str(r));
            }
            buf.clear();
            col.write(r, &mut buf);
            ok(Some(&buf))
        });
    }

    /// `pass` says whether values below, equal to and above the filter's stay,
    /// `other` whether nulls and all that cannot be compared do.
    fn by_order(&self, rows: &mut Vec<u32>, pass: [bool; 3], other: bool) {
        let col = self.col;
        // A loop for each type: this is what most filters on many rows are.
        macro_rules! each {
            ($r:ident => $cmp:expr) => {
                rows.retain(|&r| {
                    let $r = r as usize;
                    let o: Option<Ordering> = if col.is_null($r) { None } else { $cmp };
                    o.map_or(other, |o| pass[(o as i8 + 1) as usize])
                })
            };
        }
        let mut buf = String::new();
        match (&col.data, self.int, self.num, self.times) {
            (Data::Int(v), Some(n), ..) => each!(r => Some(v[r].cmp(&n))),
            (Data::Int(v), _, Some(n), _) => each!(r => (v[r] as f64).partial_cmp(&n)),
            (Data::Float(v), _, Some(n), _) => each!(r => v[r].partial_cmp(&n)),
            (_, _, Some(n), _) => each!(r => col.num(r).and_then(|x| x.partial_cmp(&n))),
            (Data::Text(t), ..) => each!(r => Some(t.bytes_at(r).cmp(self.val.as_bytes()))),
            (Data::Ts(v), .., Some((from, to))) => each!(r => Some(match v[r] {
                t if !TIMES.contains(&t) => {
                    buf.clear();
                    write_ts(t, &mut buf);
                    buf.as_str().cmp(self.val)
                }
                t if t < from => Ordering::Less,
                t if t < to => Ordering::Equal,
                _ => Ordering::Greater,
            })),
            _ => each!(r => {
                buf.clear();
                col.write(r, &mut buf);
                Some(buf.as_str().cmp(self.val))
            }),
        }
    }
}

/// The rows that pass all filters, in their order. `rows` gives a part of them.
fn passing(f: &Frame, filters: &[Filter], n: usize, rows: impl Fn(Range<usize>) -> Vec<u32> + Sync) -> Vec<u32> {
    let tests: Vec<_> = filters.iter().map(|x| x.ready(f)).collect();
    let mut kept = par_map(parts(n), |p| {
        let mut rows = rows(p);
        tests.iter().for_each(|t| t.keep(&mut rows));
        rows
    });
    if kept.len() == 1 { kept.remove(0) } else { kept.concat() }
}

#[derive(Clone, Debug)]
pub struct ColView {
    pub src: usize,
    pub width: u16,
    pub hidden: bool,
    pub pinned: bool,
    /// Width before the user expanded the column to fit.
    pub base: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Data,
    /// Enter filters the parent by this parent column's value.
    Freq(usize),
    Group(Vec<usize>),
    Describe,
    Record,
}

/// How two rows compare under a list of sorts.
fn order<'a>(f: &'a Frame, sorts: &[(usize, bool)]) -> impl Fn(&u32, &u32) -> Ordering + Sync + use<'a> {
    let keys: Vec<_> = sorts.iter().map(|&(c, desc)| (&f.cols[c], desc, f.numeric_text(c))).collect();
    move |&a, &b| {
        let each = keys.iter().map(|(c, desc, numeric)| {
            let o = c.cmp(a as usize, b as usize, *numeric);
            if *desc { o.reverse() } else { o }
        });
        each.into_iter().find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    }
}

/// Sorts rows that are in the order of the frame. Each sort keeps the order of
/// equal rows, so the most important one goes last.
fn arrange(rows: &mut Vec<u32>, f: &Frame, sorts: &[(usize, bool)]) {
    sorts.iter().rev().for_each(|&(c, desc)| super::sort_by_col(rows, f, c, desc));
}

#[derive(Clone, Debug)]
struct View {
    /// The rows as they were, when sorting them again would take a while, and
    /// how many the frame had then.
    rows: Option<(Arc<Vec<u32>>, usize)>,
    filters: Vec<Filter>,
    sorts: Vec<(usize, bool)>,
    row: usize,
    top: usize,
    sort: bool,
}

/// Cached per-column numeric distribution for Results heatmap shading and
/// 1-row header distribution sparklines.
#[derive(Clone, Debug)]
pub struct ColHeat {
    pub min: f64,
    pub max: f64,
    pub bins: [u32; 8],
}

#[derive(Clone, Debug)]
pub struct Sheet {
    pub title: String,
    pub kind: Kind,
    pub frame: Arc<Frame>,
    pub rows: Vec<u32>,
    pub cols: Vec<ColView>,
    pub sorts: Vec<(usize, bool)>,
    pub filters: Vec<Filter>,
    pub selected: super::FxHashSet<u32>,
    /// Row where `V` started; moving selects everything in between.
    pub visual: Option<usize>,
    pub row: usize,
    /// Index into the visible columns.
    pub col: usize,
    pub top: usize,
    pub left: usize,
    pub search: String,
    /// Bumped whenever rows or data change; caches key off it.
    pub version: u64,
    /// Rows on screen at the last draw; used for page movement.
    pub page: usize,
    /// Filters, sorts, row and scroll before each step, and whether the step
    /// was a sort.
    back: Vec<View>,
    /// Struct columns split into fields: `(parent, first child, count)`.
    expanded: Vec<(usize, usize, usize)>,
    /// Two results lined up, with one of them on screen.
    pub diff: Option<super::diff::Diff>,
    /// Drawn as a chart, one row for each point.
    pub chart: Option<Box<super::chart::Chart>>,
    /// Subtle numeric heatmap cell shading + 1-row header distribution sparklines.
    pub heatmap: bool,
    /// The heat of the columns that were on screen, and the version it is of.
    heats: (u64, FxHashMap<usize, Option<ColHeat>>),
    /// The rows `extend_visual` selected last, and the version it was in.
    swept: Option<(u64, usize, usize)>,
}

/// The range of a column's finite numbers and how they spread over it.
fn heat(col: &Col, rows: &[u32]) -> Option<ColHeat> {
    let each = |p: Range<usize>, f: &mut dyn FnMut(f64)| rows[p].iter().filter_map(|&r| col.num(r as usize)).filter(|v| v.is_finite()).for_each(f);
    let none = (f64::INFINITY, f64::NEG_INFINITY, 0u32);
    let ranges = par_map(parts(rows.len()), |p| {
        let mut x = none;
        each(p, &mut |v| x = (x.0.min(v), x.1.max(v), x.2 + 1));
        x
    });
    let (min, max, count) = ranges.into_iter().fold(none, |a, b| (a.0.min(b.0), a.1.max(b.1), a.2 + b.2));
    if count < 2 {
        return None;
    }
    let (mut bins, span) = ([0u32; 8], max - min);
    if span > 0.0 {
        let counts = par_map(parts(rows.len()), |p| {
            let mut bins = [0u32; 8];
            each(p, &mut |v| bins[(((v - min) / span) * 7.999).floor().clamp(0.0, 7.0) as usize] += 1);
            bins
        });
        counts.iter().for_each(|c| bins.iter_mut().zip(c).for_each(|(a, b)| *a += b));
    } else {
        bins[4] = count;
    }
    Some(ColHeat { min, max, bins })
}

const MAX_W: u16 = 40;

impl Sheet {
    pub fn new(title: impl Into<String>, kind: Kind, frame: Arc<Frame>) -> Self {
        let mut s = Self {
            title: title.into(),
            kind,
            rows: (0..frame.len as u32).collect(),
            cols: (0..frame.cols.len()).map(|src| ColView { src, width: 8, hidden: false, pinned: false, base: 8 }).collect(),
            frame,
            sorts: vec![],
            filters: vec![],
            selected: Default::default(),
            visual: None,
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            search: String::new(),
            back: vec![],
            version: 0,
            page: 20,
            expanded: vec![],
            diff: None,
            chart: None,
            heatmap: false,
            heats: Default::default(),
            swept: None,
        };
        s.autosize();
        s
    }

    /// The spread of the numbers in a column, worked out when it is first drawn.
    pub fn heat(&mut self, src: usize) -> Option<ColHeat> {
        if self.heats.0 != self.version {
            self.heats = (self.version, FxHashMap::default());
        }
        let f = &self.frame.fields[src];
        let (col, rows) = (&self.frame.cols[src], &self.rows);
        self.heats.1.entry(src).or_insert_with(|| if f.ty.numeric() && !f.repeated { heat(col, rows) } else { None }).clone()
    }

    /// Notes a change to the order of the rows, which leaves the heat as it is.
    fn reordered(&mut self) {
        self.version += 1;
        if self.heats.0 == self.version - 1 {
            self.heats.0 = self.version;
        }
    }

    /// Number of interactive transformations (filters, sorts, hidden columns)
    /// active on this sheet for the "Actions -> SQL" recipe badge.
    pub fn recipe_steps(&self) -> usize {
        let hidden = self.cols.iter().filter(|c| c.hidden).count();
        self.filters.len() + self.sorts.len() + usize::from(hidden > 0)
    }

    /// Compiles active Results filters, sorts, and column visibility into clean,
    /// runnable BigQuery GoogleSQL (wrapping `base_sql` in a `WITH base AS (...)` CTE).
    pub fn recipe_sql(&self, base_sql: Option<&str>) -> Option<String> {
        if self.recipe_steps() == 0 {
            return None;
        }
        let vis = self.visible();
        let all_shown = vis.len() == self.cols.len();
        let select_cols = if all_shown {
            "*".to_string()
        } else {
            vis.iter()
                .map(|&i| {
                    let f = &self.frame.fields[self.cols[i].src];
                    f.name.split('.').map(|p| format!("`{p}`")).collect::<Vec<_>>().join(".")
                })
                .collect::<Vec<_>>()
                .join(",\n  ")
        };

        let mut sql = String::new();
        let from = match base_sql.map(str::trim).filter(|s| !s.is_empty()) {
            Some(base) => {
                let clean = base.trim_end_matches(';').trim_end();
                let indented = clean.lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n");
                sql.push_str(&format!("WITH base AS (\n{indented}\n)\n"));
                "base"
            }
            None => "`your_project.your_dataset.your_table`",
        };
        sql.push_str(&format!("SELECT\n  {select_cols}\nFROM {from}"));
        if !self.filters.is_empty() {
            for (i, flt) in self.filters.iter().enumerate() {
                let cond = super::remote::condition(&self.frame.fields[flt.col], &flt.op, &flt.val);
                sql.push_str(&format!("\n{} {cond}", if i == 0 { "WHERE" } else { "  AND" }));
            }
        }
        if !self.sorts.is_empty() {
            let ord: Vec<String> = self
                .sorts
                .iter()
                .map(|&(c, desc)| super::remote::order(&self.frame.fields[c], desc))
                .collect();
            sql.push_str(&format!("\nORDER BY {}", ord.join(", ")));
        }
        Some(sql)
    }

    fn natural(&self, src: usize, sample: usize) -> u16 {
        // Columns keep their width when the other side comes on screen.
        let twin = self.diff.as_ref().and_then(|d| d.twin(src));
        self.fit(src, sample).max(twin.map_or(0, |t| self.fit(t, sample)))
    }

    fn fit(&self, src: usize, sample: usize) -> u16 {
        let f = &self.frame;
        let head = width(&f.fields[src].name) + 2;
        let mut buf = String::new();
        let body = self.rows.iter().take(sample).map(|&r| {
            buf.clear();
            if let Some(t) = f.with_unit(src, r as usize) {
                return crate::util::width(&t);
            }
            f.cols[src].write(r as usize, &mut buf);
            width(buf.lines().next().unwrap_or(""))
        });
        body.max().unwrap_or(0).max(head).max(4).min(u16::MAX as usize) as u16
    }

    /// Widens columns for new content, keeping widths the user chose.
    pub fn refit(&mut self) {
        for i in 0..self.cols.len() {
            if self.cols[i].width == self.cols[i].base {
                let w = self.natural(self.cols[i].src, 200).min(MAX_W).max(self.cols[i].base);
                (self.cols[i].width, self.cols[i].base) = (w, w);
            }
        }
    }

    pub(super) fn autosize(&mut self) {
        for i in 0..self.cols.len() {
            let w = self.natural(self.cols[i].src, 200).min(MAX_W);
            self.cols[i].width = w;
            self.cols[i].base = w;
        }
    }

    /// Visible columns in display order: pinned first.
    pub fn visible(&self) -> Vec<usize> {
        let vis = |p: bool| (0..self.cols.len()).filter(move |&i| !self.cols[i].hidden && self.cols[i].pinned == p);
        vis(true).chain(vis(false)).collect()
    }

    /// Source column under the cursor.
    pub fn src(&self) -> Option<usize> {
        self.visible().get(self.col).map(|&i| self.cols[i].src)
    }

    /// Frame row under the cursor.
    pub fn cur(&self) -> Option<usize> {
        self.rows.get(self.row).map(|&r| r as usize)
    }

    /// The name to show for a column. In a comparison made by BigQuery the
    /// names carry their side.
    pub fn name(&self, src: usize) -> &str {
        let n = self.frame.fields[src].name.as_str();
        match &self.diff {
            Some(d) if d.sql && d.twin(src).is_some() => &n[..n.len() - 2],
            _ => n,
        }
    }

    pub fn cell(&self) -> Option<String> {
        let (c, r) = (self.src()?, self.cur()?);
        Some(if self.frame.cols[c].is_null(r) { "NULL".into() } else { self.frame.text(c, r) })
    }

    pub fn append(&mut self, page: Frame) {
        let start = self.frame.len;
        let first = start == 0;
        let frame = Arc::make_mut(&mut self.frame);
        frame.append(page);
        for &(parent, base, n) in &self.expanded {
            fill_struct(frame, parent, base, n, start);
        }
        self.version += 1;
        super::join::scan(self, start);
        let new = self.matching(start);
        if self.sorts.is_empty() || new.is_empty() {
            self.rows.extend(new);
        } else {
            self.insert(new);
        }
        if first {
            self.autosize();
        }
    }

    fn matching(&self, from: usize) -> Vec<u32> {
        let row = |i: usize| (from + i) as u32;
        passing(&self.frame, &self.filters, self.frame.len - from.min(self.frame.len), |p| (row(p.start)..row(p.end)).collect())
    }

    /// Puts new rows where the sort wants them, keeping the cursor on its row.
    fn insert(&mut self, mut new: Vec<u32>) {
        let f = self.frame.clone();
        let cmp = order(&f, &self.sorts);
        arrange(&mut new, &f, &self.sorts);
        let old = std::mem::take(&mut self.rows);
        let mut out = Vec::with_capacity(old.len() + new.len());
        let (mut from, mut shift) = (0, 0);
        for r in new {
            let at = from + old[from..].partition_point(|o| cmp(o, &r).is_le());
            out.extend_from_slice(&old[from..at]);
            out.push(r);
            shift += usize::from(at <= self.row && !old.is_empty());
            from = at;
        }
        out.extend_from_slice(&old[from..]);
        self.rows = out;
        self.row += shift;
        self.visual = None;
    }

    /// Takes over the filters, sorts and rows of a copy that was rearranged.
    pub fn adopt(&mut self, s: Self) {
        self.version += 1;
        self.heats = (if s.heats.0 == s.version { self.version } else { s.heats.0 }, s.heats.1);
        (self.filters, self.sorts, self.back) = (s.filters, s.sorts, s.back);
        (self.rows, self.row, self.top, self.visual) = (s.rows, s.row, s.top, None);
    }

    /// Recomputes rows from filters and sorts, keeping the cursor on its row.
    pub fn rebuild(&mut self) {
        let keep = self.cur();
        self.rows = self.matching(0);
        arrange(&mut self.rows, &self.frame, &self.sorts);
        self.settle(keep);
    }

    fn settle(&mut self, keep: Option<usize>) {
        self.visual = None;
        self.row = keep.and_then(|k| self.rows.iter().position(|&r| r as usize == k)).unwrap_or(0);
        self.version += 1;
    }

    /// The sort keys after `by` on the column under the cursor.
    pub fn keys_after(&self, by: Sort) -> Vec<(usize, bool)> {
        let mut keys = self.sorts.clone();
        let Some(c) = self.src() else { return keys };
        // In a comparison both copies of a column share its mark.
        let twin = self.diff.as_ref().and_then(|d| d.twin(c));
        let at = keys.iter().position(|k| k.0 == c || Some(k.0) == twin);
        match (by, at) {
            (Sort::Only(desc), _) => keys = if keys == [(c, desc)] { vec![] } else { vec![(c, desc)] },
            (Sort::Toggle(desc), None) => keys.push((c, desc)),
            (Sort::Toggle(desc), Some(i)) if keys[i].1 == desc => _ = keys.remove(i),
            (Sort::Toggle(desc), Some(i)) => keys[i].1 = desc,
        }
        keys
    }

    pub fn sort(&mut self, by: Sort) {
        self.sorts = self.keys_after(by);
        // The same rows pass the filters. Equal ones go in the order of the frame.
        if !self.rows.is_sorted() {
            let mut here = vec![false; self.frame.len];
            self.rows.iter().for_each(|&r| here[r as usize] = true);
            self.rows.clear();
            self.rows.extend((0..self.frame.len as u32).filter(|&r| here[r as usize]));
        }
        arrange(&mut self.rows, &self.frame, &self.sorts);
        (self.visual, self.row, self.top) = (None, 0, 0);
        self.reordered();
    }

    /// Remembers the view before a step. Sorts in a row count as one.
    pub fn mark(&mut self, sort: bool) {
        const MAX_UNDO: usize = 32;
        if !(sort && self.back.last().is_some_and(|v| v.sort)) {
            let rows = (!self.sorts.is_empty() && self.frame.len >= super::BIG).then(|| (Arc::new(self.rows.clone()), self.frame.len));
            self.back.push(View { rows, filters: self.filters.clone(), sorts: self.sorts.clone(), row: self.row, top: self.top, sort });
            if self.back.len() > MAX_UNDO {
                self.back.remove(0);
            }
        }
    }

    /// How many steps can be undone.
    pub fn steps(&self) -> usize {
        self.back.len()
    }

    /// Takes back every step after the first `n`.
    pub fn undo_to(&mut self, n: usize) {
        if self.back.len() > n {
            self.back.truncate(n + 1);
            self.undo();
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(v) = self.back.pop() else { return false };
        (self.filters, self.sorts) = (v.filters, v.sorts);
        match v.rows.filter(|r| r.1 == self.frame.len) {
            Some((rows, _)) => {
                self.rows = Arc::unwrap_or_clone(rows);
                self.visual = None;
                self.version += 1;
            }
            None => self.rebuild(),
        }
        self.row = v.row.min(self.rows.len().saturating_sub(1));
        self.top = v.top;
        true
    }

    pub fn add_filter(&mut self, f: Filter) {
        if !self.filters.contains(&f) {
            let keep = self.cur();
            // What an earlier filter hid stays hidden, and the order stays too.
            self.rows = passing(&self.frame, std::slice::from_ref(&f), self.rows.len(), |p| self.rows[p].to_vec());
            self.filters.push(f);
            self.settle(keep);
        }
    }

    /// The name of a filter on its chip, in at most `w` columns.
    pub fn filter_label(&self, i: usize, w: usize) -> String {
        let f = &self.filters[i];
        let l = f.short_label(&self.frame, w);
        match &self.diff {
            Some(_) if *f == super::diff::only() => "changes only".into(),
            Some(d) if d.is_old(f.col) && !d.sql => format!("{}: {l}", crate::util::fit(&d.names[0], 10)),
            _ => l,
        }
    }

    /// A filter from the current cell: keep equal rows, or drop them.
    pub fn cell_filter(&self, keep: bool) -> Option<Filter> {
        let (c, r) = (self.src()?, self.cur()?);
        let null = self.frame.cols[c].is_null(r);
        let op = match (null, keep) {
            (true, true) => Op::Null,
            (true, false) => Op::NotNull,
            (false, true) => Op::Eq,
            (false, false) => Op::Ne,
        };
        Some(Filter { col: c, op, val: self.frame.text(c, r) })
    }

    pub fn move_row(&mut self, d: isize) {
        self.row = self.row.saturating_add_signed(d).min(self.rows.len().saturating_sub(1));
    }

    pub fn move_col(&mut self, d: isize) {
        self.col = self.col.saturating_add_signed(d).min(self.visible().len().saturating_sub(1));
    }

    pub fn goto_src(&mut self, src: usize) {
        for c in &mut self.cols {
            if c.src == src {
                c.hidden = false;
            }
        }
        if let Some(i) = self.visible().iter().position(|&i| self.cols[i].src == src) {
            self.col = i;
        }
    }

    pub fn hide(&mut self) {
        let v = self.visible();
        if v.len() > 1 {
            self.cols[v[self.col]].hidden = true;
            self.move_col(0);
        }
    }

    pub fn unhide(&mut self) {
        self.cols.iter_mut().for_each(|c| c.hidden = false);
    }

    pub fn pin(&mut self) {
        let Some(&i) = self.visible().get(self.col) else { return };
        self.cols[i].pinned = !self.cols[i].pinned;
        self.col = self.visible().iter().position(|&x| x == i).unwrap_or(0);
    }

    pub fn toggle_width(&mut self) {
        let Some(&i) = self.visible().get(self.col) else { return };
        let full = self.natural(self.cols[i].src, 5000).min(200);
        self.cols[i].width = if self.cols[i].width == full { self.cols[i].base } else { full };
    }

    pub fn resize(&mut self, d: i16) {
        let Some(&i) = self.visible().get(self.col) else { return };
        self.cols[i].width = self.cols[i].width.saturating_add_signed(d).clamp(3, 200);
        self.cols[i].base = self.cols[i].width;
    }

    /// Moves the current column left or right in the display order.
    pub fn shift_col(&mut self, d: isize) {
        let v = self.visible();
        let (Some(&a), Some(&b)) = (v.get(self.col), v.get(self.col.wrapping_add_signed(d))) else { return };
        if self.cols[a].pinned == self.cols[b].pinned {
            self.cols.swap(a, b);
            self.col = self.col.wrapping_add_signed(d);
        }
    }

    /// Jumps to the next cell containing the search text, wrapping around.
    pub fn find(&mut self, back: bool, include_current: bool) -> bool {
        let n = self.rows.len();
        if self.search.is_empty() || n == 0 {
            return false;
        }
        let needle = Needle::new(&self.search);
        let vis = self.visible();
        // Prefer the current column, then look across the row.
        let cols: Vec<_> = (0..vis.len())
            .map(|k| (self.col + k) % vis.len())
            .map(|ci| (ci, &self.frame.cols[self.cols[vis[ci]].src]))
            .filter(|(_, c)| c.may_contain(needle.lower()))
            .collect();
        let row_at = |step: usize| if back { (self.row + n - step % n) % n } else { (self.row + step) % n };
        let scan = |steps: std::ops::Range<usize>| {
            let mut buf = String::new();
            steps.into_iter().find_map(|step| {
                let r = self.rows[row_at(step)] as usize;
                let hit = cols.iter().find(|(_, c)| match c.str(r) {
                    Some(s) => needle.is_in(s),
                    None if c.is_null(r) => false,
                    None => {
                        buf.clear();
                        c.write(r, &mut buf);
                        needle.is_in(&buf)
                    }
                });
                hit.map(|h| (step, h.0))
            })
        };
        let block = (32_768 / cols.len().max(1)).max(1);
        let found = super::par_first(usize::from(!include_current)..n + 1, block, scan);
        if let Some((step, ci)) = found {
            (self.row, self.col) = (row_at(step), ci);
        }
        found.is_some()
    }

    pub fn toggle_select(&mut self) {
        if let Some(r) = self.cur() {
            let r = r as u32;
            if !self.selected.remove(&r) {
                self.selected.insert(r);
            }
            self.move_row(1);
        }
    }

    pub fn toggle_visual(&mut self) {
        self.visual = if self.visual.is_some() { None } else { Some(self.row) };
    }

    pub fn extend_visual(&mut self) {
        let Some(v) = self.visual.filter(|_| !self.rows.is_empty()) else { return };
        let last = self.rows.len() - 1;
        let (a, z) = (v.min(self.row).min(last), v.max(self.row).min(last));
        // Holding a key down moves one end by one row, however many are selected.
        match self.swept {
            Some((version, from, to)) if version == self.version && self.selected.len() == to + 1 - from && a.max(from) <= z.min(to) => {
                self.rows[from..a.max(from)].iter().chain(&self.rows[z.min(to) + 1..=to]).for_each(|r| _ = self.selected.remove(r));
                self.selected.extend(self.rows[a..from.max(a)].iter().chain(&self.rows[to.min(z) + 1..=z]));
            }
            _ => self.selected = self.rows[a..=z].iter().copied().collect(),
        }
        self.swept = Some((self.version, a, z));
    }

    /// Selects every visible row, or clears the selection if there is one.
    pub fn select_all(&mut self) {
        if self.selected.is_empty() {
            self.selected = self.rows.iter().copied().collect();
        } else {
            self.selected.clear();
        }
    }

    /// Rows an action applies to: the selection in display order, else all.
    pub fn targets(&self) -> Vec<u32> {
        self.target_rows().into_owned()
    }

    /// Borrows `&self.rows` with zero copy when nothing is selected.
    pub fn target_rows(&self) -> std::borrow::Cow<'_, [u32]> {
        if self.selected.is_empty() {
            std::borrow::Cow::Borrowed(&self.rows)
        } else {
            std::borrow::Cow::Owned(self.rows.iter().copied().filter(|r| self.selected.contains(r)).collect())
        }
    }

    pub fn visible_src(&self) -> Vec<usize> {
        self.visible().iter().map(|&i| self.cols[i].src).collect()
    }

    /// Evaluates a computed formula (`margin = rev - cost`) directly on the
    /// sheet's frame and appends it as a new column right after the cursor.
    pub fn add_computed_column(&mut self, spec: &str) -> anyhow::Result<String> {
        let (field, col) = super::expr::eval_column(&self.frame, spec)?;
        let name = field.name.clone();
        let frame = Arc::make_mut(&mut self.frame);
        let src = frame.cols.len();
        frame.fields.push(field);
        frame.cols.push(col);
        let w = self.natural(src, 200).min(MAX_W);
        let vis = self.visible();
        let insert_at = vis.get(self.col).map_or(self.cols.len(), |&i| i + 1);
        let pinned = vis.get(self.col).is_some_and(|&i| self.cols[i].pinned);
        self.cols.insert(insert_at, ColView { src, width: w, hidden: false, pinned, base: w });
        self.goto_src(src);
        self.version += 1;
        Ok(name)
    }

    /// Replaces a STRUCT column with one column per field.
    pub fn expand_struct(&mut self) -> bool {
        let Some(c) = self.src() else { return false };
        let f = self.frame.fields[c].clone();
        if f.repeated || f.ty != Ty::Record || f.fields.is_empty() {
            return false;
        }
        let frame = Arc::make_mut(&mut self.frame);
        let base = frame.cols.len();
        for sub in &f.fields {
            frame.cols.push(super::frame::Col::new(sub.ty, sub.repeated));
            frame.fields.push(Field { name: format!("{}.{}", f.name, sub.name), ..sub.clone() });
        }
        fill_struct(frame, c, base, f.fields.len(), 0);
        self.expanded.push((c, base, f.fields.len()));
        let at = self.cols.iter().position(|v| v.src == c).unwrap();
        self.cols[at].hidden = true;
        for i in 0..f.fields.len() {
            let w = self.natural(base + i, 200).min(MAX_W);
            self.cols.insert(at + 1 + i, ColView { src: base + i, width: w, hidden: false, pinned: self.cols[at].pinned, base: w });
        }
        self.version += 1;
        true
    }

    /// Keeps the cursor inside a viewport of `h` rows and `w` columns.
    pub fn scroll(&mut self, h: usize, w: usize) {
        self.page = h.max(1);
        if self.row < self.top {
            self.top = self.row;
        } else if h > 0 && self.row >= self.top + h {
            self.top = self.row + 1 - h;
        }
        self.top = self.top.min(self.rows.len().saturating_sub(h.min(self.rows.len())));
        let v = self.visible();
        let pinned = v.iter().filter(|&&i| self.cols[i].pinned).count();
        let cw = |i: usize| self.cols[v[i]].width as usize + 2;
        let pin_w: usize = (0..pinned).map(cw).sum();
        self.left = self.left.max(pinned);
        // A file still being read has no columns yet.
        if self.col < pinned || v.is_empty() {
            return;
        }
        if self.col < self.left {
            self.left = self.col;
        }
        let mut need = pin_w + (self.left..=self.col).map(cw).sum::<usize>();
        while self.left < self.col && need > w {
            need -= cw(self.left);
            self.left += 1;
        }
    }
}

/// Fills child columns `base..base+n` from the JSON in `parent`, from row `from`.
fn fill_struct(frame: &mut Frame, parent: usize, base: usize, n: usize, from: usize) {
    let subs = frame.fields[parent].fields.clone();
    let mut new: Vec<_> = frame.cols.drain(base..base + n).collect();
    for r in from..frame.len {
        let v: serde_json::Value = frame.cols[parent].str(r).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        for (sub, col) in subs.iter().zip(&mut new) {
            match &v[&sub.name] {
                serde_json::Value::Null => col.push_null(),
                serde_json::Value::String(s) if sub.ty == Ty::Timestamp && !sub.repeated => match parse_ts(s) {
                    Some(t) => col.push_int(t),
                    None => col.push_null(),
                },
                serde_json::Value::String(s) => col.push_api(s),
                other => col.push_api(&other.to_string()),
            }
        }
    }
    frame.cols.splice(base..base, new);
}

pub fn parse_ts(s: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").ok().map(|t| t.and_utc().timestamp_micros())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample() -> Sheet {
        let mut f = Frame::new(vec![Field::new("city", Ty::String), Field::new("n", Ty::Int), Field::new("amt", Ty::Numeric)]);
        for (c, n, a) in [(Some("Oslo"), 3, "10.5"), (Some("Rome"), 1, "9"), (None, 2, "100"), (Some("Oslo"), 5, "2")] {
            match c {
                Some(c) => f.cols[0].push_str(c),
                None => f.cols[0].push_null(),
            }
            f.cols[1].push_int(n);
            f.cols[2].push_str(a);
            f.len += 1;
        }
        Sheet::new("t", Kind::Data, Arc::new(f))
    }

    #[test]
    fn sorts_numeric_text_by_value_and_toggles_off() {
        let mut s = sample();
        s.col = 2;
        s.sort(Sort::Only(false));
        assert_eq!(s.rows, [3, 1, 0, 2]);
        s.sort(Sort::Only(false));
        assert_eq!(s.rows, [0, 1, 2, 3]);
    }

    #[test]
    fn filters_compose_and_pop() {
        let mut s = sample();
        s.mark(false);
        s.add_filter(Filter::parse(0, "=Oslo").unwrap());
        s.mark(false);
        s.add_filter(Filter::parse(1, ">3").unwrap());
        assert_eq!(s.rows, [3]);
        s.undo();
        assert_eq!(s.rows, [0, 3]);
        s.undo();
        s.mark(false);
        s.add_filter(Filter::parse(0, "!=Oslo").unwrap());
        assert_eq!(s.rows, [1, 2], "nulls survive a not-equal filter");
    }

    #[test]
    fn appending_respects_filter_and_sort() {
        let mut s = sample();
        s.add_filter(Filter::parse(0, "oslo").unwrap());
        let page = (*sample().frame).clone();
        s.append(page.clone());
        assert_eq!(s.rows, [0, 3, 4, 7]);
        s.col = 1;
        s.sort(Sort::Only(true));
        s.append(page);
        assert_eq!(s.rows, [3, 7, 11, 0, 4, 8]);
    }

    #[test]
    fn find_wraps() {
        let mut s = sample();
        s.search = "rome".into();
        assert!(s.find(false, true));
        assert_eq!(s.row, 1);
        assert!(s.find(false, false));
        assert_eq!(s.row, 1);
    }

    #[test]
    fn a_search_on_threads_stops_where_a_plain_one_does() {
        let tys = [Ty::Int, Ty::String, Ty::Float, Ty::Timestamp, Ty::Bool];
        let mut f = Frame::new(tys.iter().enumerate().map(|(i, t)| Field::new(&format!("c{i}"), *t)).collect());
        for i in 0..60_000i64 {
            f.cols[0].push_int(i * 7919 % 60_000);
            if i % 5 == 0 { f.cols[1].push_null() } else { f.cols[1].push_str(["Oslo", "Rome", "Nice"][i as usize % 3]) }
            f.cols[2].push_float(if i == 41_000 { f64::NAN } else { i as f64 / 8.0 });
            f.cols[3].push_int(i * 86_400_000_000 + i % 2 * 1000);
            f.cols[4].push_str(if i == 59_000 { "true" } else { "false" });
            f.len += 1;
        }
        let mut s = Sheet::new("t", Kind::Data, Arc::new(f));
        s.sort(Sort::Only(true));
        for text in ["41999", "OSLO", "nan", "true", "2134-05", "4999.875", "-", "e", "rome x", "59999", ".001"] {
            for (back, include, row, col) in [(false, true, 0, 0), (false, false, 30_000, 2), (true, false, 100, 1), (true, true, 59_999, 4)] {
                let vis = s.visible_src();
                let n = s.rows.len();
                let want = (usize::from(!include)..=n).find_map(|step| {
                    let i = if back { (row + n - step % n) % n } else { (row + step) % n };
                    let c = (0..5).map(|k| (col + k) % 5).find(|c| crate::util::contains_ci(&s.frame.text(vis[*c], s.rows[i] as usize), &text.to_lowercase()))?;
                    Some((i, c))
                });
                (s.row, s.col, s.search) = (row, col, text.into());
                assert_eq!(s.find(back, include), want.is_some(), "{text}");
                assert_eq!((s.row, s.col), want.unwrap_or((row, col)), "{text} back {back} from {row}");
            }
        }
    }

    /// Values of every type with nulls, ties and all that sorts oddly.
    pub fn odd_frame(n: usize) -> Frame {
        let tys = [Ty::Int, Ty::Float, Ty::Numeric, Ty::Timestamp, Ty::Bool, Ty::String, Ty::String, Ty::Date];
        let mut f = Frame::new(tys.iter().enumerate().map(|(i, t)| Field::new(&format!("c{i}"), *t)).collect());
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        let texts = ["", "a", "a\0", "a\0b", "abcdefgh", "abcdefgh\0", "abcdefghi", "ABCDEFGHij", "é", "zebra", "abcdefg"];
        for _ in 0..n {
            f.cols[0].push_int([i64::MIN, -5, 0, 7, 300, i64::MAX][rnd(6)] / (1 + rnd(3) as i64));
            f.cols[1].push_float([f64::NAN, -f64::NAN, 0.0, -0.0, 1.5, -2.25, f64::INFINITY, f64::NEG_INFINITY][rnd(8)]);
            f.cols[2].push_str(["10", "9", "-3.5", "1e3", "oops", "100000"][rnd(6)]);
            f.cols[3].push_int([0, 1_000_000, 1_500_000, 1_500_001, -1, 86_400_000_000 * 20_000, i64::MIN, i64::MAX, 253_402_300_800_000_000][rnd(9)]);
            f.cols[4].push_str(["true", "false"][rnd(2)]);
            f.cols[5].push_str(texts[rnd(texts.len())]);
            if rnd(4) == 0 { f.cols[6].push_null() } else { f.cols[6].push_str(&format!("customer_{:06}", rnd(500))) }
            if rnd(9) == 0 { f.cols[7].push_null() } else { f.cols[7].push_str(&format!("2026-0{}-1{}", 1 + rnd(9), rnd(10))) }
            f.len += 1;
        }
        f
    }

    #[test]
    fn sorting_by_keys_agrees_with_comparing_cells() {
        for n in [300, 70_001] {
            let f = Arc::new(odd_frame(n));
            let mut sorts: Vec<Vec<(usize, bool)>> = (0..8).flat_map(|c| [vec![(c, false)], vec![(c, true)]]).collect();
            sorts.extend([vec![(4, true), (6, false), (0, true)], vec![(5, false), (5, true)], vec![(7, true), (2, false)]]);
            for keys in sorts {
                let mut s = Sheet::new("t", Kind::Data, f.clone());
                s.add_filter(Filter::parse(0, "!=0").unwrap());
                let mut want = s.rows.clone();
                want.sort_by(order(&f, &keys));
                for &(c, desc) in &keys {
                    s.goto_src(c);
                    s.sort(Sort::Toggle(desc));
                }
                if keys[0].0 != keys.last().unwrap().0 || keys.len() == 1 {
                    assert_eq!(s.rows, want, "{keys:?} on {n}");
                }
                let (sorted, sorts) = (s.rows.clone(), s.sorts.clone());
                s.rebuild();
                assert_eq!(s.rows, sorted, "{keys:?} again");
                // Clearing the sort brings back the order of the frame.
                (s.sorts, s.col) = (vec![sorts[0]], sorts[0].0);
                s.sort(Sort::Only(sorts[0].1));
                assert!(s.sorts.is_empty() && s.rows.is_sorted());
            }
        }
    }

    /// A filter as it is defined, one cell at a time.
    fn passes(f: &Frame, x: &Filter, r: usize) -> bool {
        let (col, numeric) = (&f.cols[x.col], f.fields[x.col].ty.numeric());
        let (null, text) = (col.is_null(r), f.text(x.col, r));
        let has = || !null && crate::util::contains_ci(&text, &x.val.to_lowercase());
        let hit = || !null && MiniRegex::compile(&x.val).is_ok_and(|re| re.is_match(&text, &mut Memo::default()));
        let num = numeric.then(|| x.val.replace(',', "").parse::<f64>().ok()).flatten();
        let ord = match (null, num) {
            (true, _) => None,
            (_, Some(n)) => col.num(r).and_then(|v| v.partial_cmp(&n)),
            _ => Some(text.as_str().cmp(&x.val)),
        };
        match &x.op {
            Op::Contains => has(),
            Op::NotContains => !has(),
            Op::Regex => hit(),
            Op::NotRegex => !hit(),
            Op::Null => null,
            Op::NotNull => !null,
            Op::OneOf { vals, include_null } => if null { *include_null } else { vals.contains(&text) },
            Op::Eq => ord == Some(Ordering::Equal),
            Op::Ne => ord != Some(Ordering::Equal),
            Op::Lt => ord == Some(Ordering::Less),
            Op::Le => ord.is_some_and(Ordering::is_le),
            Op::Gt => ord == Some(Ordering::Greater),
            Op::Ge => ord.is_some_and(Ordering::is_ge),
        }
    }

    #[test]
    fn filters_keep_what_their_definition_says() {
        let f = Arc::new(odd_frame(3_000));
        let mut filters = vec![];
        for (col, vals) in [
            (0, &["7", "2.5", "-5", "x", "1,000"][..]),
            (1, &["1.5", "0", "nan", "inf"]),
            (2, &["9", "1000", "-3.5", "oops"]),
            (3, &["1970", "1970-01-01 00:00:01", "1970-01-01 00:00:01.5", "1970-01-01 00:00:01.500", "2024-10-04", "", "zzz", "-292"]),
            (4, &["true", "t"]),
            (5, &["a", "abcdefgh", "É", ""]),
            (6, &["customer_000123", "customer_0003"]),
            (7, &["2026-05", "2026-05-12"]),
        ] {
            for val in vals {
                for op in [Op::Contains, Op::NotContains, Op::Regex, Op::NotRegex, Op::Null, Op::NotNull, Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge] {
                    filters.push(Filter { col, op, val: val.to_string() });
                }
                filters.push(Filter { col, op: Op::OneOf { vals: vec![val.to_string(), "300".into()], include_null: val.len() % 2 == 0 }, val: String::new() });
            }
        }
        for (i, x) in filters.iter().enumerate() {
            let want: Vec<u32> = (0..f.len).filter(|&r| passes(&f, x, r)).map(|r| r as u32).collect();
            let mut s = Sheet::new("t", Kind::Data, f.clone());
            s.add_filter(x.clone());
            assert_eq!(s.rows, want, "{x:?}");
            // One more filter on a sorted sheet, and the same from scratch.
            let y = &filters[(i * 7 + 3) % filters.len()];
            s.goto_src(5);
            s.sort(Sort::Only(true));
            s.add_filter(y.clone());
            let mut want: Vec<u32> = want.into_iter().filter(|&r| passes(&f, y, r as usize)).collect();
            want.sort_by(order(&f, &[(5, true)]));
            assert_eq!(s.rows, want, "{x:?} and {y:?}");
            s.rebuild();
            assert_eq!(s.rows, want, "{x:?} and {y:?} again");
        }
    }

    #[test]
    fn a_list_of_numbers_can_be_sorted() {
        let mut f = Frame::new(vec![Field { repeated: true, ..Field::new("l", Ty::Int) }]);
        ["[2,1]", "[1,9]", "[3]"].iter().for_each(|v| f.cols[0].push_str(v));
        f.len = 3;
        let mut s = Sheet::new("t", Kind::Data, Arc::new(f));
        s.sort(Sort::Only(false));
        assert_eq!(s.rows, [1, 0, 2]);
    }

    #[test]
    fn sweeping_a_selection_selects_what_lies_between() {
        let mut s = Sheet::new("t", Kind::Data, Arc::new(odd_frame(60)));
        s.row = 30;
        s.toggle_visual();
        for row in [30, 31, 35, 29, 10, 12, 45, 59, 0, 30] {
            s.row = row;
            s.extend_visual();
            let mut got: Vec<u32> = s.selected.iter().copied().collect();
            got.sort();
            assert_eq!(got, (row.min(30) as u32..=row.max(30) as u32).collect::<Vec<_>>());
        }
        // Something else was selected in between, and the rows moved.
        s.toggle_select();
        s.toggle_select();
        s.sort(Sort::Only(true));
        s.visual = Some(3);
        s.row = 5;
        s.extend_visual();
        let mut want = s.rows[3..=5].to_vec();
        let mut got: Vec<u32> = s.selected.iter().copied().collect();
        want.sort();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn the_heatmap_of_many_rows_counts_each_value_once() {
        let mut f = Frame::new(vec![Field::new("n", Ty::Int), Field::new("x", Ty::Numeric), Field::new("same", Ty::Float)]);
        for i in 0..80_000i64 {
            f.cols[0].push_int(i % 800);
            if i % 10 == 0 { f.cols[1].push_null() } else { f.cols[1].push_str(&format!("{}.5", i % 8)) }
            f.cols[2].push_float(1.0);
        }
        f.len = 80_000;
        let mut s = Sheet::new("t", Kind::Data, Arc::new(f));
        let h = s.heat(0).unwrap();
        assert_eq!((h.min, h.max, h.bins.iter().sum::<u32>()), (0.0, 799.0, 80_000));
        assert!(h.bins.iter().all(|b| (9_900..=10_100).contains(b)), "{:?}", h.bins);
        let h = s.heat(1).unwrap();
        assert_eq!((h.min, h.max, h.bins.iter().sum::<u32>()), (0.5, 7.5, 72_000));
        assert_eq!(s.heat(2).unwrap().bins, [0, 0, 0, 0, 80_000, 0, 0, 0]);
    }

    #[test]
    fn pinned_columns_come_first() {
        let mut s = sample();
        s.col = 2;
        s.pin();
        assert_eq!(s.visible_src(), [2, 0, 1]);
        assert_eq!(s.col, 0);
    }

    #[test]
    fn expands_structs() {
        let mut rec = Field::new("r", Ty::Record);
        rec.fields = vec![Field::new("x", Ty::Int), Field::new("y", Ty::String)];
        let mut f = Frame::new(vec![rec]);
        f.cols[0].push_str(r#"{"x":4,"y":"hi"}"#);
        f.cols[0].push_null();
        f.len = 2;
        let page = f.clone();
        let mut s = Sheet::new("t", Kind::Data, Arc::new(f));
        assert!(s.expand_struct());
        s.append(page);
        assert_eq!(s.frame.text(1, 2), "4", "later pages expand too");
        assert_eq!(s.visible_src(), [1, 2]);
        assert_eq!(s.frame.text(1, 0), "4");
        assert!(s.frame.cols[2].is_null(1));
        // Nobody knows what is in this one, so it stays as it is.
        let mut s = Sheet::new("t", Kind::Data, Arc::new(Frame::new(vec![Field::new("r", Ty::Record)])));
        assert!(!s.expand_struct());
        assert_eq!(s.visible_src(), [0]);
    }

    #[test]
    fn short_labels_keep_the_value() {
        let f = Frame::new(vec![Field::new("channel_name_long", Ty::String)]);
        let l = Filter { col: 0, op: Op::Eq, val: "store".into() };
        assert_eq!(l.short_label(&f, 40), "channel_name_long = store");
        assert!(l.short_label(&f, 16).ends_with("= store") && l.short_label(&f, 16).starts_with("ch"));
    }
}
