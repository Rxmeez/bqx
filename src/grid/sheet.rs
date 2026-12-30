//! A sheet is a view over a shared frame: row order, filters, column layout and
//! a cursor. Derived sheets (frequency, group, describe) own a new frame.
use super::frame::Frame;
use crate::bq::types::{Field, Ty};
use crate::util::{contains_ci, width};
use std::collections::HashSet;
use std::sync::Arc;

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

    /// Compiles the filter into a `Sync`, allocation-free per-row matcher.
    fn compile<'a>(&'a self, f: &'a Frame) -> CompiledFilter<'a> {
        let col = &f.cols[self.col];
        let numeric = f.fields[self.col].ty.numeric() && !f.fields[self.col].repeated;
        let clean_num = numeric.then(|| self.val.replace(',', ""));
        let num_i64 = clean_num.as_deref().and_then(|s| s.parse::<i64>().ok());
        let num_f64 = clean_num.as_deref().and_then(|s| s.parse::<f64>().ok());
        let regex = matches!(self.op, Op::Regex | Op::NotRegex)
            .then(|| super::expr::MiniRegex::compile(&self.val).ok())
            .flatten();
        let (one_of, include_null) = match &self.op {
            Op::OneOf { vals, include_null } => (vals.iter().cloned().collect::<HashSet<String>>(), *include_null),
            _ => (HashSet::new(), false),
        };
        CompiledFilter {
            col,
            op: self.op.clone(),
            val: &self.val,
            lower: self.val.to_lowercase(),
            num_i64,
            num_f64,
            regex,
            one_of,
            include_null,
        }
    }
}

struct CompiledFilter<'a> {
    col: &'a super::frame::Col,
    op: Op,
    val: &'a str,
    lower: String,
    num_i64: Option<i64>,
    num_f64: Option<f64>,
    regex: Option<super::expr::MiniRegex>,
    one_of: HashSet<String>,
    include_null: bool,
}

impl CompiledFilter<'_> {
    #[inline]
    fn ord(&self, r: usize, buf: &mut String) -> Option<std::cmp::Ordering> {
        use super::frame::Data;
        if self.col.is_null(r) {
            return None;
        }
        match (&self.col.data, self.num_i64, self.num_f64) {
            (Data::Int(v), Some(n), _) => Some(v[r].cmp(&n)),
            (Data::Int(v), None, Some(n)) => (v[r] as f64).partial_cmp(&n),
            (Data::Float(v), _, Some(n)) => v[r].partial_cmp(&n),
            (_, _, Some(n)) => self.col.num(r).and_then(|x| x.partial_cmp(&n)),
            (Data::Text(t), _, None) => Some(t.get(r).cmp(self.val)),
            _ => {
                buf.clear();
                self.col.write(r, buf);
                Some(buf.as_str().cmp(self.val))
            }
        }
    }

    #[inline]
    fn has(&self, r: usize, buf: &mut String) -> bool {
        match self.col.str(r) {
            Some(s) => contains_ci(s, &self.lower),
            None => {
                if self.col.is_null(r) {
                    return false;
                }
                buf.clear();
                self.col.write(r, buf);
                contains_ci(buf, &self.lower)
            }
        }
    }

    #[inline]
    fn has_re(&self, r: usize, buf: &mut String) -> bool {
        let Some(re) = &self.regex else { return false };
        match self.col.str(r) {
            Some(s) => re.is_match(s),
            None => {
                if self.col.is_null(r) {
                    return false;
                }
                buf.clear();
                self.col.write(r, buf);
                re.is_match(buf)
            }
        }
    }

    #[inline]
    fn matches(&self, r: usize, buf: &mut String) -> bool {
        match self.op {
            Op::Contains => self.has(r, buf),
            Op::NotContains => !self.has(r, buf),
            Op::Regex => self.has_re(r, buf),
            Op::NotRegex => !self.has_re(r, buf),
            Op::Null => self.col.is_null(r),
            Op::NotNull => !self.col.is_null(r),
            Op::OneOf { .. } => {
                if self.col.is_null(r) {
                    return self.include_null;
                }
                if let Some(s) = self.col.str(r) {
                    self.one_of.contains(s)
                } else {
                    buf.clear();
                    self.col.write(r, buf);
                    self.one_of.contains(buf.as_str())
                }
            }
            Op::Eq => self.ord(r, buf).is_some_and(|o| o.is_eq()),
            // Rows with a null are kept: "not this value" should not hide them.
            Op::Ne => !self.ord(r, buf).is_some_and(|o| o.is_eq()),
            Op::Lt => self.ord(r, buf).is_some_and(|o| o.is_lt()),
            Op::Le => self.ord(r, buf).is_some_and(|o| o.is_le()),
            Op::Gt => self.ord(r, buf).is_some_and(|o| o.is_gt()),
            Op::Ge => self.ord(r, buf).is_some_and(|o| o.is_ge()),
        }
    }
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

/// How two rows compare under a list of sorts. Pre-parses NUMERIC text columns
/// once in O(N) instead of parsing floats twice per O(N log N) comparison.
fn order<'a>(f: &'a Frame, sorts: &[(usize, bool)]) -> impl Fn(&u32, &u32) -> std::cmp::Ordering + Sync + use<'a> {
    let keys: Vec<_> = sorts
        .iter()
        .map(|&(c, d)| {
            let col = &f.cols[c];
            let parsed = f
                .numeric_text(c)
                .then(|| (0..f.len).map(|r| col.num(r).unwrap_or(f64::NAN)).collect::<Vec<f64>>());
            (col, d, parsed)
        })
        .collect();
    move |&a, &b| {
        let (ai, bi) = (a as usize, b as usize);
        for (c, desc, parsed) in &keys {
            let o = match parsed {
                Some(nums) => match (c.is_null(ai), c.is_null(bi)) {
                    (true, true) => std::cmp::Ordering::Equal,
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    (false, false) => nums[ai].total_cmp(&nums[bi]),
                },
                None => c.cmp(ai, bi, false),
            };
            let o = if *desc { o.reverse() } else { o };
            if o.is_ne() {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    }
}

#[derive(Clone, Debug)]
struct View {
    /// The rows as they were, when sorting them again would take a while, and
    /// how many the frame had then.
    rows: Option<(Vec<u32>, usize)>,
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
    /// Cached `(sheet.version, per-column stats)` so 60 FPS heatmap draws are O(1).
    heat_cache: Option<(u64, Vec<Option<ColHeat>>)>,
}

/// The range of a column's finite numbers and how they spread over it.
fn heat(col: &super::frame::Col, rows: &[u32], threads: usize) -> Option<ColHeat> {
    let parts = || rows.chunks(rows.len().div_ceil(threads).max(1)).collect::<Vec<_>>();
    let each = |rows: &[u32], f: &mut dyn FnMut(f64)| rows.iter().filter_map(|&r| col.num(r as usize)).filter(|v| v.is_finite()).for_each(f);
    let none = (f64::INFINITY, f64::NEG_INFINITY, 0u32);
    let ranges = super::par_map(parts(), |rows| {
        let mut x = none;
        each(rows, &mut |v| x = (x.0.min(v), x.1.max(v), x.2 + 1));
        x
    });
    let (min, max, count) = ranges.into_iter().fold(none, |a, b| (a.0.min(b.0), a.1.max(b.1), a.2 + b.2));
    if count < 2 {
        return None;
    }
    let (mut bins, span) = ([0u32; 8], max - min);
    if span > 0.0 {
        let counts = super::par_map(parts(), |rows| {
            let mut bins = [0u32; 8];
            each(rows, &mut |v| bins[(((v - min) / span) * 7.999).floor().clamp(0.0, 7.0) as usize] += 1);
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
            heat_cache: None,
        };
        s.autosize();
        s
    }

    /// Recomputes per-numeric-column min/max and 8-bin sparkline histograms
    /// whenever `self.version` changes (O(1) on subsequent frames).
    pub fn ensure_heatmap(&mut self) {
        if self.heat_cache.as_ref().is_some_and(|(v, _)| *v == self.version) {
            return;
        }
        let f = &*self.frame;
        let cols: Vec<usize> = (0..f.fields.len()).filter(|&c| f.fields[c].ty.numeric() && !f.fields[c].repeated).collect();
        let mut stats = vec![None; f.fields.len()];
        // Many columns are shared out among the threads, else the rows of each.
        let heats = if cols.len() < super::cores() {
            cols.iter().map(|&c| heat(&f.cols[c], &self.rows, super::threads(self.rows.len()))).collect()
        } else {
            super::par_map(cols.clone(), |c| heat(&f.cols[c], &self.rows, 1))
        };
        cols.into_iter().zip(heats).for_each(|(c, h)| stats[c] = h);
        self.heat_cache = Some((self.version, stats));
    }

    pub fn col_heat(&self, src: usize) -> Option<&ColHeat> {
        self.heat_cache.as_ref().and_then(|(_, v)| v.get(src)).and_then(|o| o.as_ref())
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
            if let Some(t) = f.cols[src].num(r as usize).and_then(|n| f.fields[src].unit.write(n)) {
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
        let f = &*self.frame;
        if self.filters.is_empty() {
            return (from..f.len).map(|r| r as u32).collect();
        }
        let preds: Vec<_> = self.filters.iter().map(|x| x.compile(f)).collect();
        let total = f.len.saturating_sub(from);
        let nt = super::threads(total);
        if nt == 1 {
            let mut buf = String::new();
            return (from..f.len).filter(|&r| preds.iter().all(|p| p.matches(r, &mut buf))).map(|r| r as u32).collect();
        }
        let chunk = total.div_ceil(nt);
        // Fast path for a single numeric equality/range filter (the most common 1M-row filter).
        if let [p] = preds.as_slice()
            && !p.col.has_nulls()
            && let (super::frame::Data::Int(vals), Some(n)) = (&p.col.data, p.num_i64)
            && matches!(p.op, Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge)
        {
            let op = p.op.clone();
            let parts: Vec<Vec<u32>> = std::thread::scope(|s| {
                let jobs: Vec<_> = (0..nt)
                    .map(|t| {
                        let a = from + t * chunk;
                        let z = (a + chunk).min(f.len);
                        let op = op.clone();
                        s.spawn(move || {
                            let mut out = Vec::with_capacity((z - a) / 8);
                            let slice = &vals[a..z];
                            let base = a as u32;
                            match op {
                                Op::Eq => { for (i, &v) in slice.iter().enumerate() { if v == n { out.push(base + i as u32); } } }
                                Op::Ne => { for (i, &v) in slice.iter().enumerate() { if v != n { out.push(base + i as u32); } } }
                                Op::Lt => { for (i, &v) in slice.iter().enumerate() { if v < n { out.push(base + i as u32); } } }
                                Op::Le => { for (i, &v) in slice.iter().enumerate() { if v <= n { out.push(base + i as u32); } } }
                                Op::Gt => { for (i, &v) in slice.iter().enumerate() { if v > n { out.push(base + i as u32); } } }
                                Op::Ge => { for (i, &v) in slice.iter().enumerate() { if v >= n { out.push(base + i as u32); } } }
                                _ => {}
                            }
                            out
                        })
                    })
                    .collect();
                jobs.into_iter().map(|j| j.join().expect("filter scan does not panic")).collect()
            });
            let cap: usize = parts.iter().map(Vec::len).sum();
            let mut out = Vec::with_capacity(cap);
            for p in parts {
                out.extend(p);
            }
            return out;
        }
        let parts: Vec<Vec<u32>> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..nt)
                .map(|t| {
                    let a = from + t * chunk;
                    let z = (a + chunk).min(f.len);
                    let preds = &preds;
                    s.spawn(move || {
                        let mut buf = String::new();
                        let mut out = Vec::with_capacity((z - a) / 8);
                        if let [p] = preds.as_slice() {
                            for r in a..z {
                                if p.matches(r, &mut buf) {
                                    out.push(r as u32);
                                }
                            }
                        } else {
                            for r in a..z {
                                if preds.iter().all(|p| p.matches(r, &mut buf)) {
                                    out.push(r as u32);
                                }
                            }
                        }
                        out
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().expect("filter scan does not panic")).collect()
        });
        let cap: usize = parts.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(cap);
        for p in parts {
            out.extend(p);
        }
        out
    }

    /// Puts new rows where the sort wants them, keeping the cursor on its row.
    fn insert(&mut self, mut new: Vec<u32>) {
        let f = self.frame.clone();
        let cmp = order(&f, &self.sorts);
        super::par_sort(&mut new, &cmp);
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
        (self.filters, self.sorts, self.back) = (s.filters, s.sorts, s.back);
        (self.rows, self.row, self.top, self.visual) = (s.rows, s.row, s.top, None);
        self.version += 1;
    }

    /// Recomputes rows from filters and sorts, keeping the cursor on its row.
    pub fn rebuild(&mut self) {
        let keep = self.cur();
        self.rows = self.matching(0);
        self.visual = None;
        let f = self.frame.clone();
        if !self.sorts.is_empty() {
            super::par_sort(&mut self.rows, &order(&f, &self.sorts));
        }
        self.row = keep.and_then(|k| self.rows.iter().position(|&r| r as usize == k)).unwrap_or(0);
        self.version += 1;
    }

    /// Sorting the same column the same way again clears the sort.
    pub fn sort(&mut self, desc: bool, add: bool) {
        let Some(c) = self.src() else { return };
        if !add {
            let same = self.sorts == [(c, desc)];
            self.sorts = if same { vec![] } else { vec![(c, desc)] };
        } else if let Some(k) = self.sorts.iter_mut().find(|k| k.0 == c) {
            k.1 = desc;
        } else {
            self.sorts.push((c, desc));
        }
        self.rebuild();
        self.row = 0;
        self.top = 0;
    }

    /// Remembers the view before a step. Sorts in a row count as one.
    pub fn mark(&mut self, sort: bool) {
        const MAX_UNDO: usize = 32;
        if !(sort && self.back.last().is_some_and(|v| v.sort)) {
            let rows = (!self.sorts.is_empty() && self.frame.len >= super::BIG).then(|| (self.rows.clone(), self.frame.len));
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

    pub fn undo(&mut self) -> bool {
        let Some(v) = self.back.pop() else { return false };
        (self.filters, self.sorts) = (v.filters, v.sorts);
        match v.rows.filter(|r| r.1 == self.frame.len) {
            Some((rows, _)) => {
                self.rows = rows;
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
            self.filters.push(f);
            self.rebuild();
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
        let needle = self.search.to_lowercase();
        let vis = self.visible();
        // Prefer the current column, then look across the row.
        let cols: Vec<_> = (0..vis.len())
            .map(|k| (self.col + k) % vis.len())
            .map(|ci| (ci, &self.frame.cols[self.cols[vis[ci]].src]))
            .filter(|(_, c)| c.may_contain(&needle))
            .collect();
        let row_at = |step: usize| if back { (self.row + n - step % n) % n } else { (self.row + step) % n };
        let scan = |steps: std::ops::Range<usize>| {
            let mut buf = String::new();
            steps.into_iter().find_map(|step| {
                let r = self.rows[row_at(step)] as usize;
                let hit = cols.iter().find(|(_, c)| match c.str(r) {
                    Some(s) => contains_ci(s, &needle),
                    None => {
                        buf.clear();
                        c.write(r, &mut buf);
                        contains_ci(&buf, &needle)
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
        if let Some(a) = self.visual {
            let (a, z) = (a.min(self.row), a.max(self.row));
            self.selected = self.rows.iter().take(z + 1).skip(a).copied().collect();
        }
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
        if f.repeated || f.ty != Ty::Record {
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
        if self.col < pinned {
            return;
        }
        if self.col < self.left {
            self.left = self.col;
        }
        while self.left < self.col && pin_w + (self.left..=self.col).map(cw).sum::<usize>() > w {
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
        s.sort(false, false);
        assert_eq!(s.rows, [3, 1, 0, 2]);
        s.sort(false, false);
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
        s.sort(true, false);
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
        s.sort(true, false);
        for text in ["41999", "OSLO", "nan", "true", "2134-05", "4999.875", "-", "e", "rome x", "59999", ".001"] {
            for (back, include, row, col) in [(false, true, 0, 0), (false, false, 30_000, 2), (true, false, 100, 1), (true, true, 59_999, 4)] {
                let vis = s.visible_src();
                let n = s.rows.len();
                let want = (usize::from(!include)..=n).find_map(|step| {
                    let i = if back { (row + n - step % n) % n } else { (row + step) % n };
                    let c = (0..5).map(|k| (col + k) % 5).find(|c| contains_ci(&s.frame.text(vis[*c], s.rows[i] as usize), &text.to_lowercase()))?;
                    Some((i, c))
                });
                (s.row, s.col, s.search) = (row, col, text.into());
                assert_eq!(s.find(back, include), want.is_some(), "{text}");
                assert_eq!((s.row, s.col), want.unwrap_or((row, col)), "{text} back {back} from {row}");
            }
        }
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
        s.ensure_heatmap();
        let h = s.col_heat(0).unwrap();
        assert_eq!((h.min, h.max, h.bins.iter().sum::<u32>()), (0.0, 799.0, 80_000));
        assert!(h.bins.iter().all(|b| (9_900..=10_100).contains(b)), "{:?}", h.bins);
        let h = s.col_heat(1).unwrap();
        assert_eq!((h.min, h.max, h.bins.iter().sum::<u32>()), (0.5, 7.5, 72_000));
        assert_eq!(s.col_heat(2).unwrap().bins, [0, 0, 0, 0, 80_000, 0, 0, 0]);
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
    }

    #[test]
    fn short_labels_keep_the_value() {
        let f = Frame::new(vec![Field::new("channel_name_long", Ty::String)]);
        let l = Filter { col: 0, op: Op::Eq, val: "store".into() };
        assert_eq!(l.short_label(&f, 40), "channel_name_long = store");
        assert!(l.short_label(&f, 16).ends_with("= store") && l.short_label(&f, 16).starts_with("ch"));
    }
}
