//! Derived sheets and column profiles.
use super::frame::{Col, Data, Frame, fmt_ts};
use super::sheet::{Kind, Sheet};
use super::{FxBuild, FxHashMap, FxHashSet};
use crate::bq::types::{Field, Ty};
use std::collections::hash_map::Entry;
use std::hash::{BuildHasher, Hash};
use std::sync::Arc;

fn key(f: &Frame, cols: &[usize], r: usize, buf: &mut String) {
    buf.clear();
    for &c in cols {
        if f.cols[c].is_null(r) {
            buf.push('\u{1}');
        } else {
            f.cols[c].write(r, buf);
        }
        buf.push('\0');
    }
}

/// The first row and the number of rows for each distinct key, in no order.
fn tally<K: Hash + Eq + Send>(rows: &[u32], key: impl Fn(usize) -> K + Sync) -> Vec<(u32, usize)> {
    let parts = super::parts(rows.len());
    let add = |all: &mut FxHashMap<K, (u32, usize)>, r: u32, n: usize| _ = all.entry(key(r as usize)).and_modify(|e| e.1 += n).or_insert((r, n));
    // A look at some rows tells whether there are many different keys.
    let sample: FxHashSet<K> = rows.iter().step_by(rows.len() / 4096 + 1).map(|&r| key(r as usize)).collect();
    if parts.len() == 1 || sample.len() < 1000 {
        let counted = super::par_map(parts, |p| {
            let mut all = FxHashMap::default();
            rows[p].iter().for_each(|&r| add(&mut all, r, 1));
            all.into_values().collect::<Vec<_>>()
        });
        // Parts come in order, so the first row met is the first there is.
        let mut all = FxHashMap::default();
        counted.into_iter().flatten().for_each(|(r, n)| add(&mut all, r, n));
        return all.into_values().collect();
    }
    // Many keys are dealt out by their hash, so that each thread counts some
    // of them for all rows and there is no large table to put together.
    const SHARES: usize = 64;
    let dealt = super::par_map(parts, |p| {
        let mut out: Vec<Vec<(u64, u32)>> = (0..SHARES).map(|_| Vec::with_capacity(p.len() / SHARES * 5 / 4)).collect();
        for &r in &rows[p] {
            let h = FxBuild::default().hash_one(key(r as usize));
            out[(h >> 58) as usize].push((h, r));
        }
        out
    });
    let counted = super::par_map((0..SHARES).collect(), |i| {
        let mut all: FxHashMap<u64, (u32, usize)> = FxHashMap::default();
        all.reserve(dealt.iter().map(|d| d[i].len()).sum::<usize>() / 2);
        // Different keys with the same hash, if that ever happens.
        let mut odd: FxHashMap<K, (u32, usize)> = FxHashMap::default();
        for &(h, r) in dealt.iter().flat_map(|d| &d[i]) {
            match all.entry(h) {
                Entry::Vacant(e) => _ = e.insert((r, 1)),
                Entry::Occupied(mut e) if key(e.get().0 as usize) == key(r as usize) => e.get_mut().1 += 1,
                Entry::Occupied(_) => add(&mut odd, r, 1),
            }
        }
        all.into_values().chain(odd.into_values()).collect::<Vec<_>>()
    });
    counted.concat()
}

/// The first row and the number of rows for each distinct value of a column.
pub fn counts(col: &Col, rows: &[u32]) -> Vec<(u32, usize)> {
    let some = |r: usize| !col.is_null(r);
    match &col.data {
        Data::Int(v) | Data::Ts(v) => tally(rows, |r| some(r).then(|| v[r])),
        Data::Float(v) => tally(rows, |r| some(r).then(|| if v[r].is_nan() { f64::NAN.to_bits() } else { v[r].to_bits() })),
        Data::Bool(v) => tally(rows, |r| some(r).then(|| v[r])),
        Data::Text(t) => tally(rows, |r| some(r).then(|| t.bytes_at(r))),
    }
}

/// The `n` most common of `all`, equal counts by value with nulls first.
pub fn most_common(col: &Col, mut all: Vec<(u32, usize)>, n: usize) -> Vec<(u32, usize)> {
    let cmp = |a: &(u32, usize), b: &(u32, usize)| b.1.cmp(&a.1).then_with(|| col.cmp(a.0 as usize, b.0 as usize, false));
    let first = |mut some: Vec<(u32, usize)>| {
        if n > 0 && some.len() > n {
            some.select_nth_unstable_by(n - 1, cmp);
        }
        some.truncate(n);
        some
    };
    if super::threads(all.len()) > 1 {
        all = super::par_map(super::parts(all.len()), |p| first(all[p].to_vec())).concat();
    }
    all = first(all);
    all.sort_unstable_by(cmp);
    all
}

/// Single-pass parallel group-by aggregation: computes `(first_row, count, [(sum, non_null_cnt); nums.len()])`
/// without storing per-group row lists.
struct GroupAgg {
    first: u32,
    count: usize,
    /// Stride = `nums.len()`; entry `j` is `(sum, non_null_count)`.
    sums: Vec<(f64, u32)>,
}

fn par_group_by_key<K>(
    frame: &Frame,
    rows: &[u32],
    nums: &[usize],
    key: impl Fn(usize) -> K + Sync,
) -> Vec<GroupAgg>
where
    K: std::hash::Hash + Eq + Send,
{
    let m = nums.len();
    let nt = super::threads(rows.len());
    let run_chunk = |ch: &[u32]| {
        let mut idx: FxHashMap<K, usize> = FxHashMap::default();
        let mut firsts: Vec<(u32, usize)> = vec![];
        let mut sums: Vec<(f64, u32)> = vec![];
        for &r in ch {
            let ri = r as usize;
            let k = key(ri);
            let gi = match idx.get(&k) {
                Some(&i) => {
                    firsts[i].1 += 1;
                    i
                }
                None => {
                    let i = firsts.len();
                    idx.insert(k, i);
                    firsts.push((r, 1));
                    sums.resize(sums.len() + m, (0.0, 0));
                    i
                }
            };
            let base = gi * m;
            for (j, &c) in nums.iter().enumerate() {
                if let Some(v) = frame.cols[c].num(ri) {
                    sums[base + j].0 += v;
                    sums[base + j].1 += 1;
                }
            }
        }
        (idx, firsts, sums)
    };

    if nt == 1 {
        let (_, firsts, sums) = run_chunk(rows);
        let mut out: Vec<GroupAgg> = firsts
            .into_iter()
            .enumerate()
            .map(|(i, (first, count))| GroupAgg {
                first,
                count,
                sums: if m == 0 { vec![] } else { sums[i * m..(i + 1) * m].to_vec() },
            })
            .collect();
        out.sort_by_key(|g| std::cmp::Reverse(g.count));
        return out;
    }

    let chunk = rows.len().div_ceil(nt);
    type LocalGroup<K> = (FxHashMap<K, usize>, Vec<(u32, usize)>, Vec<(f64, u32)>);
    let locals: Vec<LocalGroup<K>> = std::thread::scope(|sc| {
        let key_ref = &key;
        let jobs: Vec<_> = rows
            .chunks(chunk)
            .map(|ch| {
                sc.spawn(move || {
                    let mut idx: FxHashMap<K, usize> = FxHashMap::default();
                    let mut firsts: Vec<(u32, usize)> = vec![];
                    let mut sums: Vec<(f64, u32)> = vec![];
                    for &r in ch {
                        let ri = r as usize;
                        let k = key_ref(ri);
                        let gi = match idx.get(&k) {
                            Some(&i) => {
                                firsts[i].1 += 1;
                                i
                            }
                            None => {
                                let i = firsts.len();
                                idx.insert(k, i);
                                firsts.push((r, 1));
                                sums.resize(sums.len() + m, (0.0, 0));
                                i
                            }
                        };
                        let base = gi * m;
                        for (j, &c) in nums.iter().enumerate() {
                            if let Some(v) = frame.cols[c].num(ri) {
                                sums[base + j].0 += v;
                                sums[base + j].1 += 1;
                            }
                        }
                    }
                    (idx, firsts, sums)
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().expect("group worker does not panic")).collect()
    });

    let mut merged_idx: FxHashMap<K, usize> = FxHashMap::default();
    let mut out: Vec<GroupAgg> = vec![];
    for (idx, firsts, sums) in locals {
        for (k, li) in idx {
            let (first, count) = firsts[li];
            let lbase = li * m;
            match merged_idx.get(&k) {
                Some(&gi) => {
                    let g = &mut out[gi];
                    g.count += count;
                    for j in 0..m {
                        g.sums[j].0 += sums[lbase + j].0;
                        g.sums[j].1 += sums[lbase + j].1;
                    }
                }
                None => {
                    let gi = out.len();
                    merged_idx.insert(k, gi);
                    out.push(GroupAgg {
                        first,
                        count,
                        sums: if m == 0 { vec![] } else { sums[lbase..lbase + m].to_vec() },
                    });
                }
            }
        }
    }
    out.sort_unstable_by_key(|g| (std::cmp::Reverse(g.count), g.first));
    out
}

fn par_group_multi(frame: &Frame, rows: &[u32], by: &[usize], nums: &[usize]) -> Vec<GroupAgg> {
    let m = nums.len();
    let nt = super::threads(rows.len());
    let run_chunk = |ch: &[u32]| {
        let mut idx: FxHashMap<String, usize> = FxHashMap::default();
        let mut firsts: Vec<(u32, usize)> = vec![];
        let mut sums: Vec<(f64, u32)> = vec![];
        let mut k = String::new();
        for &r in ch {
            let ri = r as usize;
            key(frame, by, ri, &mut k);
            let gi = match idx.get(&k) {
                Some(&i) => {
                    firsts[i].1 += 1;
                    i
                }
                None => {
                    let i = firsts.len();
                    idx.insert(k.clone(), i);
                    firsts.push((r, 1));
                    sums.resize(sums.len() + m, (0.0, 0));
                    i
                }
            };
            let base = gi * m;
            for (j, &c) in nums.iter().enumerate() {
                if let Some(v) = frame.cols[c].num(ri) {
                    sums[base + j].0 += v;
                    sums[base + j].1 += 1;
                }
            }
        }
        (idx, firsts, sums)
    };
    if nt == 1 {
        let (_, firsts, sums) = run_chunk(rows);
        let mut out: Vec<GroupAgg> = firsts
            .into_iter()
            .enumerate()
            .map(|(i, (first, count))| GroupAgg {
                first,
                count,
                sums: if m == 0 { vec![] } else { sums[i * m..(i + 1) * m].to_vec() },
            })
            .collect();
        out.sort_by_key(|g| std::cmp::Reverse(g.count));
        return out;
    }
    let chunk = rows.len().div_ceil(nt);
    let locals: Vec<_> = std::thread::scope(|sc| {
        let jobs: Vec<_> = rows.chunks(chunk).map(|ch| sc.spawn(move || run_chunk(ch))).collect();
        jobs.into_iter().map(|j| j.join().expect("group worker does not panic")).collect()
    });
    let mut merged_idx: FxHashMap<String, usize> = FxHashMap::default();
    let mut out: Vec<GroupAgg> = vec![];
    for (idx, firsts, sums) in locals {
        for (k, li) in idx {
            let (first, count) = firsts[li];
            let lbase = li * m;
            match merged_idx.get(&k) {
                Some(&gi) => {
                    let g = &mut out[gi];
                    g.count += count;
                    for j in 0..m {
                        g.sums[j].0 += sums[lbase + j].0;
                        g.sums[j].1 += sums[lbase + j].1;
                    }
                }
                None => {
                    let gi = out.len();
                    merged_idx.insert(k, gi);
                    out.push(GroupAgg {
                        first,
                        count,
                        sums: if m == 0 { vec![] } else { sums[lbase..lbase + m].to_vec() },
                    });
                }
            }
        }
    }
    out.sort_unstable_by_key(|g| (std::cmp::Reverse(g.count), g.first));
    out
}

/// VisiData's `F`: value, count and share, most common first.
pub fn freq(s: &Sheet) -> Option<Sheet> {
    let c = s.src()?;
    let rows = s.target_rows();
    let mut g = counts(&s.frame.cols[c], &rows);
    super::par_sort(&mut g, |a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let total: usize = rows.len();
    let mut f = Frame::new(vec![s.frame.fields[c].clone(), Field::new("count", Ty::Int), Field::new("percent", Ty::Float), Field::new("share", Ty::String)]);
    let top = g.first().map_or(1, |x| x.1).max(1);
    for (first, cnt) in &g {
        f.cols[0].push_from(&s.frame.cols[c], *first as usize);
        f.cols[1].push_int(*cnt as i64);
        f.cols[2].push_float((*cnt as f64 / total.max(1) as f64 * 10_000.0).round() / 100.0);
        f.cols[3].push_str(&bar(*cnt as f64 / top as f64, 24));
        f.len += 1;
    }
    Some(Sheet::new(format!("freq {}", s.frame.fields[c].name), Kind::Freq(c), Arc::new(f)))
}

/// Groups by the pinned columns (or the cursor column) with a count, plus the
/// sum and average of every numeric column.
pub fn group(s: &Sheet) -> Option<Sheet> {
    let mut by: Vec<usize> = s.visible().iter().filter(|&&i| s.cols[i].pinned).map(|&i| s.cols[i].src).collect();
    if by.is_empty() {
        by.push(s.src()?);
    }
    let nums: Vec<usize> = s
        .visible_src()
        .into_iter()
        .filter(|c| !by.contains(c) && s.frame.fields[*c].ty.numeric() && !s.frame.fields[*c].repeated)
        .collect();
    let mut fields: Vec<Field> = by.iter().map(|&c| s.frame.fields[c].clone()).collect();
    fields.push(Field::new("count", Ty::Int));
    for &c in &nums {
        let n = &s.frame.fields[c].name;
        fields.push(Field::new(&format!("sum_{n}"), Ty::Float));
        fields.push(Field::new(&format!("avg_{n}"), Ty::Float));
        // Sizes stay readable as sizes.
        let unit = s.frame.fields[c].unit;
        fields.iter_mut().rev().take(2).for_each(|f| f.unit = unit);
    }
    let rows = s.target_rows();
    let aggs = if let [c] = by.as_slice() {
        let col = &s.frame.cols[*c];
        match &col.data {
            Data::Int(v) | Data::Ts(v) => par_group_by_key(&s.frame, &rows, &nums, |r| (!col.is_null(r)).then(|| v[r])),
            Data::Float(v) => par_group_by_key(&s.frame, &rows, &nums, |r| (!col.is_null(r)).then(|| v[r].to_bits())),
            Data::Bool(v) => par_group_by_key(&s.frame, &rows, &nums, |r| (!col.is_null(r)).then(|| v[r])),
            Data::Text(_) => par_group_by_key(&s.frame, &rows, &nums, |r| col.str(r)),
        }
    } else {
        par_group_multi(&s.frame, &rows, &by, &nums)
    };
    let mut f = Frame::new(fields);
    for g in aggs {
        for (i, &c) in by.iter().enumerate() {
            f.cols[i].push_from(&s.frame.cols[c], g.first as usize);
        }
        f.cols[by.len()].push_int(g.count as i64);
        for (j, &(sum, n)) in g.sums.iter().enumerate() {
            let at = by.len() + 1 + j * 2;
            if n == 0 {
                f.cols[at].push_null();
                f.cols[at + 1].push_null();
            } else {
                f.cols[at].push_float(round(sum));
                f.cols[at + 1].push_float(round(sum / n as f64));
            }
        }
        f.len += 1;
    }
    let names: Vec<_> = by.iter().map(|&c| s.frame.fields[c].name.as_str()).collect();
    Some(Sheet::new(format!("group {}", names.join(", ")), Kind::Group(by), Arc::new(f)))
}

fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// One row per column: type, nulls, distinct, min, max, mean, median.
pub fn describe(s: &Sheet) -> Sheet {
    let names = ["column", "type", "nulls", "null_pct", "distinct", "min", "max", "mean", "median"];
    let tys = [Ty::String, Ty::String, Ty::Int, Ty::Float, Ty::Int, Ty::String, Ty::String, Ty::Float, Ty::Float];
    let mut f = Frame::new(names.iter().zip(tys).map(|(n, t)| Field::new(n, t)).collect());
    let rows = s.target_rows();
    let cols = s.visible_src();
    let profiles = if rows.len() < 10_000 {
        cols.iter().map(|&c| profile(&s.frame, c, &rows)).collect()
    } else {
        super::par_map(cols.clone(), |c| profile(&s.frame, c, &rows))
    };
    for (c, p) in cols.into_iter().zip(profiles) {
        let field = &s.frame.fields[c];
        f.cols[0].push_str(&field.name);
        f.cols[1].push_str(&field.type_label());
        f.cols[2].push_int(p.nulls as i64);
        f.cols[3].push_float((p.nulls as f64 / rows.len().max(1) as f64 * 1000.0).round() / 10.0);
        f.cols[4].push_int(p.distinct as i64);
        f.cols[5].push_str(&p.min);
        f.cols[6].push_str(&p.max);
        for (i, v) in [(7, p.mean), (8, p.median)] {
            match v {
                Some(v) => f.cols[i].push_float(round(v)),
                None => f.cols[i].push_null(),
            }
        }
        f.len += 1;
    }
    Sheet::new("describe", Kind::Describe, Arc::new(f))
}

/// The current row turned on its side: one line per column.
pub fn record(s: &Sheet) -> Option<Sheet> {
    if s.diff.is_some() {
        return s.both_sides();
    }
    let r = s.cur()?;
    let mut f = Frame::new(vec![Field::new("column", Ty::String), Field::new("type", Ty::String), Field::new("value", Ty::String)]);
    for c in s.visible_src() {
        f.cols[0].push_str(&s.frame.fields[c].name);
        f.cols[1].push_str(&s.frame.fields[c].type_label());
        match s.frame.cols[c].is_null(r) {
            true => f.cols[2].push_null(),
            false => f.cols[2].push_str(&s.frame.text(c, r)),
        }
        f.len += 1;
    }
    let mut out = Sheet::new(format!("row {}", s.row + 1), Kind::Record, Arc::new(f));
    out.cols[2].width = 120;
    Some(out)
}

/// The selected rows as their own sheet.
pub fn only_selected(s: &Sheet) -> Option<Sheet> {
    if s.selected.is_empty() {
        return None;
    }
    let all: Vec<usize> = s.visible_src();
    let rows = s.targets();
    Some(Sheet::new(format!("{} selected", rows.len()), Kind::Data, Arc::new(s.frame.take(&all, &rows))))
}

/// Filter action attached to a clickable bar in the Results Profile sidebar.
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileBinFilter {
    /// Numeric bucket `[lo, hi]` (inclusive on the final bin, `[lo, hi)` otherwise).
    Range { lo: f64, hi: f64, inclusive_hi: bool },
    /// Exact match (`= val`) for categorical or low-cardinality top values.
    Equals(String),
}

#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub rows: usize,
    pub nulls: usize,
    pub distinct: usize,
    pub min: String,
    pub max: String,
    pub min_num: Option<f64>,
    pub max_num: Option<f64>,
    pub sum: Option<f64>,
    pub mean: Option<f64>,
    pub median: Option<f64>,
    pub p95: Option<f64>,
    pub stddev: Option<f64>,
    /// `(label, count)`: histogram bins for numbers and times, else top values.
    pub bins: Vec<(String, usize)>,
    /// Optional 1-click filter corresponding to each entry in `bins`.
    pub bin_filters: Vec<Option<ProfileBinFilter>>,
    pub histogram: bool,
}

/// How many of the most common values a profile lists.
const TOP: usize = 12;

impl Profile {
    /// Lists the most common values, each with its filter.
    fn top(&mut self, mut all: Vec<(String, usize)>) {
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.truncate(TOP);
        self.bin_filters = all.iter().map(|(val, _)| Some(ProfileBinFilter::Equals(val.clone()))).collect();
        self.bins = all;
    }
}

pub fn profile(f: &Frame, c: usize, rows: &[u32]) -> Profile {
    let col = &f.cols[c];
    let field = &f.fields[c];
    let mut p = Profile { rows: rows.len(), ..Default::default() };
    let is_ts = matches!(col.data, Data::Ts(_));
    if !field.repeated && (field.ty.numeric() || is_ts) {
        #[derive(Default)]
        struct Part {
            v: Vec<f64>,
            live: usize,
            lo: Option<(usize, f64)>,
            hi: Option<(usize, f64)>,
        }
        let read = |p: std::ops::Range<usize>| {
            let mut a = Part { v: Vec::with_capacity(p.len()), ..Default::default() };
            for &r in &rows[p] {
                let r = r as usize;
                a.live += usize::from(!col.is_null(r));
                if let Some(x) = col.num(r).filter(|x| x.is_finite()) {
                    a.lo = a.lo.filter(|m| m.1 <= x).or(Some((r, x)));
                    a.hi = a.hi.filter(|m| m.1 >= x).or(Some((r, x)));
                    a.v.push(x);
                }
            }
            a
        };
        let parts = super::par_map(super::parts(rows.len()), read);
        let live: usize = parts.iter().map(|a| a.live).sum();
        p.nulls = rows.len() - live;
        if live == 0 {
            return p;
        }
        let ends = |a: Option<(usize, f64)>, b: Option<(usize, f64)>, low: bool| match (a, b) {
            (Some(a), Some(b)) => Some(if low && b.1 < a.1 || !low && b.1 > a.1 { b } else { a }),
            (a, b) => a.or(b),
        };
        let (lo_row, hi_row) = parts.iter().fold((None, None), |(lo, hi), a| (ends(lo, a.lo, true), ends(hi, a.hi, false)));
        if let (Some((lo, a)), Some((hi, b))) = (lo_row, hi_row) {
            p.min = f.text(c, lo);
            p.max = f.text(c, hi);
            let mut v = parts.into_iter().map(|a| a.v).collect::<Vec<_>>().concat();
            let (sum, n) = (v.iter().sum::<f64>(), v.len() as f64);
            // In order, equal numbers stand together and the middle is known.
            super::par_sort(&mut v, f64::total_cmp);
            p.distinct = 1 + v.windows(2).filter(|w| w[0] != w[1]).count();
            if !is_ts {
                p.min_num = Some(a);
                p.max_num = Some(b);
                let mean = sum / n;
                p.sum = Some(sum);
                p.mean = Some(mean);
                p.stddev = Some((v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt());
                p.median = Some((v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0);
                p.p95 = Some(v[((v.len() - 1) as f64 * 0.95).round() as usize]);
            }
            // High-cardinality / continuous numbers (e.g. >12 distinct, or >=5 values
            // where >=80% are unique) read much better as a binned histogram than flat
            // count=1 rows.
            let high_card_continuous = !is_ts && p.distinct >= 5 && p.distinct * 5 >= live * 4;
            if (p.distinct > 12 || high_card_continuous) && (b - a) > f64::EPSILON {
                let nb = if p.distinct > 12 { 12 } else { 6 };
                let step = (b - a) / nb as f64;
                let upto = |i: usize| v.partition_point(|x| (((x - a) / step) as usize).min(nb - 1) < i);
                let bins: Vec<usize> = (0..nb).map(|i| upto(i + 1) - upto(i)).collect();
                p.histogram = true;
                for (i, &cnt) in bins.iter().enumerate() {
                    let x0 = a + step * i as f64;
                    let x1 = a + step * (i + 1) as f64;
                    let lbl = if is_ts {
                        fmt_ts(x0 as i64).chars().take(16).collect()
                    } else if nb <= 6 {
                        format!("{}–{}", compact(x0), compact(x1))
                    } else {
                        compact(x0)
                    };
                    p.bins.push((lbl, cnt));
                    p.bin_filters.push((!is_ts && cnt > 0).then_some(ProfileBinFilter::Range {
                        lo: x0,
                        hi: x1,
                        inclusive_hi: i + 1 == nb,
                    }));
                }
                return p;
            }
        }
        // Few distinct numbers read best as they are.
        let all = tally(rows, |r| col.num(r).map(|x| if x == 0.0 { 0 } else { x.to_bits() }));
        let all = all.into_iter().filter(|x| col.num(x.0 as usize).is_some()).map(|(r, n)| (f.text(c, r as usize), n)).collect();
        p.top(all);
        return p;
    }

    if let Data::Text(_) = &col.data {
        let all = counts(col, rows);
        let live = all.iter().filter(|x| !col.is_null(x.0 as usize));
        let seen = live.clone().map(|x| col.str(x.0 as usize).unwrap_or(""));
        let Some(min) = seen.clone().min() else {
            p.nulls = rows.len();
            return p;
        };
        p.min = min.to_string();
        p.max = seen.max().unwrap_or("").to_string();
        p.distinct = live.clone().count();
        p.nulls = rows.len() - live.map(|x| x.1).sum::<usize>();
        // One more than shown, because a null may be among them.
        let top = most_common(col, all, TOP + 1);
        p.top(top.into_iter().filter(|x| !col.is_null(x.0 as usize)).map(|(r, n)| (f.text(c, r as usize), n)).collect());
        return p;
    }

    // Bool fallback (at most 2 distinct values).
    let (mut t_cnt, mut f_cnt, mut nulls) = (0usize, 0usize, 0usize);
    if let Data::Bool(v) = &col.data {
        for &r in rows {
            let r = r as usize;
            if col.is_null(r) {
                nulls += 1;
            } else if v[r] {
                t_cnt += 1;
            } else {
                f_cnt += 1;
            }
        }
    }
    p.nulls = nulls;
    if t_cnt + f_cnt == 0 {
        return p;
    }
    p.min = if f_cnt > 0 { "false".into() } else { "true".into() };
    p.max = if t_cnt > 0 { "true".into() } else { "false".into() };
    p.distinct = usize::from(t_cnt > 0) + usize::from(f_cnt > 0);
    let mut top = vec![];
    if f_cnt > 0 {
        top.push(("false".to_string(), f_cnt));
    }
    if t_cnt > 0 {
        top.push(("true".to_string(), t_cnt));
    }
    p.top(top);
    p
}

pub fn compact(x: f64) -> String {
    let a = x.abs();
    match a {
        _ if a >= 1e9 => format!("{:.1}B", x / 1e9),
        _ if a >= 1e6 => format!("{:.1}M", x / 1e6),
        _ if a >= 1e4 => format!("{:.1}k", x / 1e3),
        _ if a >= 100.0 || x == x.trunc() => format!("{x:.0}"),
        _ => format!("{x:.2}"),
    }
}

/// A smooth horizontal bar using eighth blocks.
pub fn bar(frac: f64, w: usize) -> String {
    const E: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let n = (frac.clamp(0.0, 1.0) * w as f64 * 8.0).round() as usize;
    let mut s = "█".repeat(n / 8);
    if n % 8 > 0 {
        s.push(E[n % 8]);
    }
    if s.is_empty() && frac > 0.0 {
        s.push('▏');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::super::sheet::tests::sample;
    use super::*;

    #[test]
    fn freq_orders_by_count_and_keeps_nulls() {
        let f = freq(&sample()).unwrap();
        assert_eq!(f.frame.len, 3);
        assert_eq!((f.frame.text(0, 0).as_str(), f.frame.text(1, 0).as_str()), ("Oslo", "2"));
        assert!((0..3).any(|r| f.frame.cols[0].is_null(r)));
    }

    #[test]
    fn group_sums_numeric_columns() {
        let g = group(&sample()).unwrap();
        let names: Vec<_> = g.frame.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["city", "count", "sum_n", "avg_n", "sum_amt", "avg_amt"]);
        assert_eq!((g.frame.text(2, 0).as_str(), g.frame.text(4, 0).as_str()), ("8", "12.5"));
    }

    #[test]
    fn profiles_numbers() {
        let s = sample();
        let p = profile(&s.frame, 1, &s.rows);
        assert_eq!((p.min.as_str(), p.max.as_str(), p.median, p.distinct), ("1", "5", Some(2.5), 4));
        assert_eq!(describe(&s).frame.len, 3);
        assert_eq!(record(&s).unwrap().frame.len, 3);
    }

    #[test]
    fn profiles_and_counts_on_threads_match_a_plain_count() {
        use std::collections::BTreeMap;
        for n in [40, 3_000, 60_001] {
            let f = super::super::sheet::tests::odd_frame(n);
            let rows: Vec<u32> = (0..n as u32).rev().filter(|r| r % 7 != 3).collect();
            for c in 0..f.cols.len() {
                let (col, p) = (&f.cols[c], profile(&f, c, &rows));
                let mut seen: BTreeMap<Option<String>, (u32, usize)> = BTreeMap::new();
                for &r in &rows {
                    let v = (!col.is_null(r as usize)).then(|| f.text(c, r as usize));
                    seen.entry(v).or_insert((r, 0)).1 += 1;
                }
                let mut got = counts(col, &rows);
                let mut want: Vec<_> = seen.values().copied().collect();
                got.sort();
                want.sort();
                assert_eq!(got, want, "counts of column {c} of {n}");
                // Freq lists the same, most common first and ties as they come.
                let mut s = Sheet::new("t", Kind::Data, Arc::new(f.clone()));
                (s.rows, s.col) = (rows.clone(), c);
                let list = freq(&s).unwrap().frame;
                let of: Vec<usize> = (0..list.len).map(|i| list.cols[1].num(i).unwrap() as usize).collect();
                assert!(of.is_sorted_by(|a, b| a >= b) && of.iter().sum::<usize>() == rows.len() && list.len == want.len());

                assert_eq!(p.nulls, rows.iter().filter(|r| col.is_null(**r as usize)).count());
                let mut nums: Vec<f64> = rows.iter().filter_map(|&r| col.num(r as usize)).filter(|x| x.is_finite()).collect();
                if matches!(col.data, Data::Int(_) | Data::Float(_)) || f.numeric_text(c) {
                    let mean = nums.iter().sum::<f64>() / nums.len() as f64;
                    assert_eq!((p.min_num, p.max_num), (nums.iter().copied().reduce(f64::min), nums.iter().copied().reduce(f64::max)));
                    assert_eq!(p.mean, Some(mean));
                    nums.sort_by(f64::total_cmp);
                    assert_eq!(p.median, Some((nums[(nums.len() - 1) / 2] + nums[nums.len() / 2]) / 2.0));
                    nums.dedup();
                    assert_eq!(p.distinct, nums.len());
                    assert_eq!(p.bins.iter().map(|b| b.1).sum::<usize>(), if p.histogram { rows.iter().filter_map(|&r| col.num(r as usize)).filter(|x| x.is_finite()).count() } else { rows.iter().filter(|&&r| col.num(r as usize).is_some()).count() });
                } else if matches!(col.data, Data::Text(_)) {
                    seen.remove(&None);
                    assert_eq!(p.distinct, seen.len());
                    assert_eq!((Some(&Some(p.min.clone())), Some(&Some(p.max.clone()))), (seen.keys().next(), seen.keys().next_back()));
                    let mut top: Vec<(String, usize)> = seen.into_iter().map(|(k, v)| (k.unwrap(), v.1)).collect();
                    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    top.truncate(TOP);
                    assert_eq!(p.bins, top);
                }
            }
        }
    }

    #[test]
    fn bars_scale() {
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(0.0, 4), "");
        assert_eq!(bar(0.0001, 4), "▏");
    }
}
