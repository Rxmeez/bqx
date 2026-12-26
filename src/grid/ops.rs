//! Derived sheets and column profiles.
use super::frame::{Data, Frame, fmt_ts};
use super::sheet::{Kind, Sheet};
use crate::bq::types::{Field, Ty};
use std::collections::HashMap;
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

fn grouped<K: std::hash::Hash + Eq>(rows: &[u32], key: impl Fn(usize) -> K) -> Vec<(u32, Vec<u32>)> {
    let mut idx: HashMap<K, usize> = HashMap::new();
    let mut out: Vec<(u32, Vec<u32>)> = vec![];
    for &r in rows {
        let i = *idx.entry(key(r as usize)).or_insert(out.len());
        match out.get_mut(i) {
            Some(g) => g.1.push(r),
            None => out.push((r, vec![r])),
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.1.len()));
    out
}

/// Groups target rows by `cols`; returns `(first row, member rows)` per group.
fn groups(s: &Sheet, cols: &[usize]) -> Vec<(u32, Vec<u32>)> {
    // One column is the usual case, and needs no text key.
    if let [c] = cols {
        let col = &s.frame.cols[*c];
        let rows = s.targets();
        return match &col.data {
            Data::Int(v) | Data::Ts(v) => grouped(&rows, |r| (!col.is_null(r)).then(|| v[r])),
            Data::Float(v) => grouped(&rows, |r| (!col.is_null(r)).then(|| v[r].to_bits())),
            Data::Bool(v) => grouped(&rows, |r| (!col.is_null(r)).then(|| v[r])),
            Data::Text(_) => grouped(&rows, |r| col.str(r)),
        };
    }
    let mut idx: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(u32, Vec<u32>)> = vec![];
    let mut k = String::new();
    for r in s.targets() {
        key(&s.frame, cols, r as usize, &mut k);
        match idx.get(&k) {
            Some(&i) => out[i].1.push(r),
            None => {
                idx.insert(k.clone(), out.len());
                out.push((r, vec![r]));
            }
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.1.len()));
    out
}

/// VisiData's `F`: value, count and share, most common first.
pub fn freq(s: &Sheet) -> Option<Sheet> {
    let c = s.src()?;
    let g = groups(s, &[c]);
    let total: usize = g.iter().map(|x| x.1.len()).sum();
    let mut f = Frame::new(vec![s.frame.fields[c].clone(), Field::new("count", Ty::Int), Field::new("percent", Ty::Float), Field::new("share", Ty::String)]);
    let top = g.first().map_or(1, |x| x.1.len()).max(1);
    for (first, rows) in &g {
        f.cols[0].push_from(&s.frame.cols[c], *first as usize);
        f.cols[1].push_int(rows.len() as i64);
        f.cols[2].push_float((rows.len() as f64 / total as f64 * 10_000.0).round() / 100.0);
        f.cols[3].push_str(&bar(rows.len() as f64 / top as f64, 24));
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
    let mut f = Frame::new(fields);
    for (first, rows) in groups(s, &by) {
        for (i, &c) in by.iter().enumerate() {
            f.cols[i].push_from(&s.frame.cols[c], first as usize);
        }
        f.cols[by.len()].push_int(rows.len() as i64);
        for (j, &c) in nums.iter().enumerate() {
            let (mut sum, mut n) = (0.0, 0u32);
            for v in rows.iter().filter_map(|&r| s.frame.cols[c].num(r as usize)) {
                sum += v;
                n += 1;
            }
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
    let rows = s.targets();
    for c in s.visible_src() {
        let p = profile(&s.frame, c, &rows);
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

#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub rows: usize,
    pub nulls: usize,
    pub distinct: usize,
    pub min: String,
    pub max: String,
    pub sum: Option<f64>,
    pub mean: Option<f64>,
    pub median: Option<f64>,
    pub stddev: Option<f64>,
    /// `(label, count)`: histogram bins for numbers and times, else top values.
    pub bins: Vec<(String, usize)>,
    pub histogram: bool,
}

pub fn profile(f: &Frame, c: usize, rows: &[u32]) -> Profile {
    let col = &f.cols[c];
    let field = &f.fields[c];
    let mut p = Profile { rows: rows.len(), ..Default::default() };
    let live: Vec<usize> = rows.iter().map(|&r| r as usize).filter(|&r| !col.is_null(r)).collect();
    p.nulls = rows.len() - live.len();
    if live.is_empty() {
        return p;
    }
    let nt = f.numeric_text(c);
    let lo = *live.iter().min_by(|&&a, &&b| col.cmp(a, b, nt)).unwrap();
    let hi = *live.iter().max_by(|&&a, &&b| col.cmp(a, b, nt)).unwrap();
    p.min = f.text(c, lo);
    p.max = f.text(c, hi);
    let is_ts = matches!(col.data, Data::Ts(_));
    if !field.repeated && (field.ty.numeric() || is_ts) {
        let mut v: Vec<f64> = live.iter().filter_map(|&r| col.num(r)).filter(|x| x.is_finite()).collect();
        v.sort_unstable_by(f64::total_cmp);
        p.distinct = 1 + v.windows(2).filter(|w| w[0] != w[1]).count();
        if v.is_empty() {
            return p;
        }
        let n = v.len() as f64;
        if !is_ts {
            let sum: f64 = v.iter().sum();
            let mean = sum / n;
            p.sum = Some(sum);
            p.mean = Some(mean);
            p.median = Some((v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0);
            p.stddev = Some((v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt());
        }
        // A handful of distinct values reads better as a list than as bins.
        if p.distinct > 12 {
            let (a, b) = (v[0], v[v.len() - 1]);
            let step = (b - a) / 12.0;
            let mut bins = [0usize; 12];
            for x in &v {
                bins[(((x - a) / step) as usize).min(11)] += 1;
            }
            p.histogram = true;
            p.bins = bins
                .iter()
                .enumerate()
                .map(|(i, &n)| {
                    let x = a + step * i as f64;
                    (if is_ts { fmt_ts(x as i64).chars().take(16).collect() } else { compact(x) }, n)
                })
                .collect();
            return p;
        }
    }
    let mut m: HashMap<String, usize> = HashMap::new();
    let mut buf = String::new();
    for &r in &live {
        buf.clear();
        col.write(r, &mut buf);
        match m.get_mut(&buf) {
            Some(n) => *n += 1,
            None => _ = m.insert(buf.clone(), 1),
        }
    }
    p.distinct = m.len();
    let mut top: Vec<_> = m.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(12);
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
