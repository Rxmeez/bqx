//! Derived sheets and column profiles.
use super::frame::{Data, Frame, fmt_ts};
use super::sheet::{Kind, Sheet};
use super::{FxHashMap, FxHashSet};
use crate::bq::types::{Field, Ty};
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

/// Counts occurrences per distinct key in parallel without allocating member row lists.
fn par_counts<K>(rows: &[u32], key: impl Fn(usize) -> K + Sync) -> Vec<(u32, usize)>
where
    K: std::hash::Hash + Eq + Send,
{
    let nt = super::threads(rows.len());
    if nt == 1 {
        let mut idx: FxHashMap<K, usize> = FxHashMap::default();
        let mut out: Vec<(u32, usize)> = vec![];
        for &r in rows {
            let k = key(r as usize);
            match idx.get(&k) {
                Some(&i) => out[i].1 += 1,
                None => {
                    idx.insert(k, out.len());
                    out.push((r, 1));
                }
            }
        }
        out.sort_by_key(|g| std::cmp::Reverse(g.1));
        return out;
    }
    let chunk = rows.len().div_ceil(nt);
    let locals: Vec<FxHashMap<K, (u32, usize)>> = std::thread::scope(|sc| {
        let key_ref = &key;
        let jobs: Vec<_> = rows
            .chunks(chunk)
            .map(|ch| {
                sc.spawn(move || {
                    let mut map: FxHashMap<K, (u32, usize)> = FxHashMap::default();
                    for &r in ch {
                        map.entry(key_ref(r as usize))
                            .and_modify(|e| e.1 += 1)
                            .or_insert((r, 1));
                    }
                    map
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().expect("freq worker does not panic")).collect()
    });
    let mut merged: FxHashMap<K, (u32, usize)> = FxHashMap::default();
    for map in locals {
        for (k, (first, cnt)) in map {
            merged.entry(k).and_modify(|e| e.1 += cnt).or_insert((first, cnt));
        }
    }
    let mut out: Vec<(u32, usize)> = merged.into_values().collect();
    out.sort_by_key(|g| std::cmp::Reverse(g.1));
    out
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
    out.sort_by_key(|g| std::cmp::Reverse(g.count));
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
    out.sort_by_key(|g| std::cmp::Reverse(g.count));
    out
}

/// VisiData's `F`: value, count and share, most common first.
pub fn freq(s: &Sheet) -> Option<Sheet> {
    let c = s.src()?;
    let rows = s.target_rows();
    let col = &s.frame.cols[c];
    let g = match &col.data {
        Data::Int(v) | Data::Ts(v) => par_counts(&rows, |r| (!col.is_null(r)).then(|| v[r])),
        Data::Float(v) => par_counts(&rows, |r| (!col.is_null(r)).then(|| v[r].to_bits())),
        Data::Bool(v) => par_counts(&rows, |r| (!col.is_null(r)).then(|| v[r])),
        Data::Text(_) => par_counts(&rows, |r| col.str(r)),
    };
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
    let profiles: Vec<Profile> = if rows.len() >= 10_000 && cols.len() > 1 {
        let frame = &s.frame;
        let rows: &[u32] = &rows;
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8).min(cols.len());
        let chunk_len = cols.len().div_ceil(workers);
        std::thread::scope(|sc| {
            let jobs: Vec<_> = cols
                .chunks(chunk_len)
                .map(|chunk| sc.spawn(move || chunk.iter().map(|&c| profile(frame, c, rows)).collect::<Vec<_>>()))
                .collect();
            jobs.into_iter().flat_map(|j| j.join().expect("profile does not panic")).collect()
        })
    } else {
        cols.iter().map(|&c| profile(&s.frame, c, &rows)).collect()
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

pub fn profile(f: &Frame, c: usize, rows: &[u32]) -> Profile {
    let col = &f.cols[c];
    let field = &f.fields[c];
    let mut p = Profile { rows: rows.len(), ..Default::default() };
    let is_ts = matches!(col.data, Data::Ts(_));
    if !field.repeated && (field.ty.numeric() || is_ts) {
        let mut v: Vec<f64> = Vec::with_capacity(rows.len());
        let mut seen: FxHashSet<u64> = FxHashSet::default();
        let mut lo_row: Option<(usize, f64)> = None;
        let mut hi_row: Option<(usize, f64)> = None;
        let mut sum = 0.0f64;
        let mut live = 0usize;
        for &r in rows {
            let r = r as usize;
            if col.is_null(r) {
                continue;
            }
            live += 1;
            if let Some(x) = col.num(r)
                && x.is_finite()
            {
                let bits = if x == 0.0 { 0u64 } else { x.to_bits() };
                seen.insert(bits);
                if lo_row.is_none_or(|(_, m)| x < m) {
                    lo_row = Some((r, x));
                }
                if hi_row.is_none_or(|(_, m)| x > m) {
                    hi_row = Some((r, x));
                }
                sum += x;
                v.push(x);
            }
        }
        p.nulls = rows.len() - live;
        if live == 0 {
            return p;
        }
        if let (Some((lo, a)), Some((hi, b))) = (lo_row, hi_row) {
            p.min = f.text(c, lo);
            p.max = f.text(c, hi);
            p.distinct = seen.len();
            if v.is_empty() {
                return p;
            }
            let n = v.len() as f64;
            if !is_ts {
                p.min_num = Some(a);
                p.max_num = Some(b);
                let mean = sum / n;
                p.sum = Some(sum);
                p.mean = Some(mean);
                p.stddev = Some((v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt());
                // O(N) median and p95 via quickselect instead of O(N log N) full sort.
                let vlen = v.len();
                let (left, &mut m2, _) = v.select_nth_unstable_by(vlen / 2, f64::total_cmp);
                let m1 = if vlen % 2 == 1 {
                    m2
                } else {
                    left.iter().copied().max_by(f64::total_cmp).unwrap_or(m2)
                };
                p.median = Some((m1 + m2) / 2.0);
                let p95_idx = ((vlen.saturating_sub(1)) as f64 * 0.95).round() as usize;
                let (_, &mut q95, _) = v.select_nth_unstable_by(p95_idx.min(vlen - 1), f64::total_cmp);
                p.p95 = Some(q95);
            }
            // High-cardinality / continuous numbers (e.g. >12 distinct, or >=5 values
            // where >=80% are unique) read much better as a binned histogram than flat
            // count=1 rows.
            let high_card_continuous = !is_ts && p.distinct >= 5 && p.distinct * 5 >= live * 4;
            if (p.distinct > 12 || high_card_continuous) && (b - a) > f64::EPSILON {
                let nb = if p.distinct > 12 { 12 } else { 6 };
                let step = (b - a) / nb as f64;
                let mut bins = vec![0usize; nb];
                for x in &v {
                    bins[(((x - a) / step) as usize).min(nb - 1)] += 1;
                }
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
        // Few distinct numeric values: fall through to top-values count using typed map.
        let mut counts: FxHashMap<u64, (usize, usize)> = FxHashMap::default();
        for &r in rows {
            let r = r as usize;
            if let Some(x) = col.num(r) {
                let bits = if x == 0.0 { 0u64 } else { x.to_bits() };
                counts.entry(bits).and_modify(|e| e.1 += 1).or_insert((r, 1));
            }
        }
        let mut top: Vec<(String, usize)> = counts.into_values().map(|(r, n)| (f.text(c, r), n)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(12);
        p.bin_filters = top.iter().map(|(val, _)| Some(ProfileBinFilter::Equals(val.clone()))).collect();
        p.bins = top;
        return p;
    }

    // Text / Bool fast path: borrow `&str` with zero per-row String allocations.
    if let Data::Text(_) = &col.data {
        let mut m: FxHashMap<&str, usize> = FxHashMap::default();
        let mut lo: Option<&str> = None;
        let mut hi: Option<&str> = None;
        let mut live = 0usize;
        for &r in rows {
            let Some(s) = col.str(r as usize) else { continue };
            live += 1;
            if lo.is_none_or(|cur| s < cur) {
                lo = Some(s);
            }
            if hi.is_none_or(|cur| s > cur) {
                hi = Some(s);
            }
            *m.entry(s).or_insert(0) += 1;
        }
        p.nulls = rows.len() - live;
        if live == 0 {
            return p;
        }
        p.min = lo.unwrap_or("").to_string();
        p.max = hi.unwrap_or("").to_string();
        p.distinct = m.len();
        let mut top: Vec<(String, usize)> = m.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(12);
        p.bin_filters = top.iter().map(|(val, _)| Some(ProfileBinFilter::Equals(val.clone()))).collect();
        p.bins = top;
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
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    p.bin_filters = top.iter().map(|(val, _)| Some(ProfileBinFilter::Equals(val.clone()))).collect();
    p.bins = top;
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
    fn bars_scale() {
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(0.0, 4), "");
        assert_eq!(bar(0.0001, 4), "▏");
    }
}
