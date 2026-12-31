//! Turns a sheet into the few numbers of a chart: time or categories along one
//! side, one or more measures added up along the other. The answer is a sheet
//! itself, so it can also be read, copied and exported as a table.
use super::diff::measure;
use super::frame::{Data, Frame};
use super::sheet::{Filter, Kind, Op, Sheet};
use super::{FxHashMap, FxHashSet};
use crate::bq::types::{Field, Ty};
use chrono::{Datelike, NaiveDate};
use std::sync::Arc;

const HOUR: i64 = 3_600_000_000;
const DAY: i64 = 24 * HOUR;
/// More points than this are hard to read, so time is grouped more coarsely.
const POINTS: usize = 240;
/// Lines or colours; what is left over becomes "other".
pub const SERIES: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
pub enum Grain {
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}
pub const GRAINS: [Grain; 7] = [Grain::Minute, Grain::Hour, Grain::Day, Grain::Week, Grain::Month, Grain::Quarter, Grain::Year];

fn date(us: i64) -> NaiveDate {
    NaiveDate::from_num_days_from_ce_opt((us.div_euclid(DAY) + 719_163) as i32).unwrap_or_default()
}

fn micros(d: NaiveDate) -> i64 {
    (i64::from(d.num_days_from_ce()) - 719_163) * DAY
}

impl Grain {
    pub fn name(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
    /// Start of the bucket that holds `us`. Weeks start on Monday.
    pub fn floor(self, us: i64) -> i64 {
        let first = |m: u32| micros(date(us).with_day(1).and_then(|d| d.with_month(m)).unwrap_or_default());
        match self {
            Self::Minute => us.div_euclid(HOUR / 60) * (HOUR / 60),
            Self::Hour => us.div_euclid(HOUR) * HOUR,
            Self::Day => us.div_euclid(DAY) * DAY,
            // The epoch was a Thursday.
            Self::Week => (us.div_euclid(DAY) + 3).div_euclid(7) * 7 * DAY - 3 * DAY,
            Self::Month => first(date(us).month()),
            Self::Quarter => first(date(us).month0() / 3 * 3 + 1),
            Self::Year => first(1),
        }
    }
    /// Start of the bucket after the one that starts at `us`.
    pub fn next(self, us: i64) -> i64 {
        let days = match self {
            Self::Minute => return us + HOUR / 60,
            Self::Hour => return us + HOUR,
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 32,
            Self::Quarter => 93,
            Self::Year => 367,
        };
        self.floor(us + days * DAY)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Sum,
    Avg,
    Min,
    Max,
    Count,
}

impl Agg {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Avg => "average",
            Self::Min => "lowest",
            Self::Max => "highest",
            Self::Count => "rows",
        }
    }
    /// Parts add up to the whole, so they may be stacked and summed as "other".
    pub fn adds(self) -> bool {
        matches!(self, Self::Sum | Self::Count)
    }
}

/// What a chart shows. Columns are those of the sheet it is made from.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub x: usize,
    /// `None` counts rows.
    pub y: Option<usize>,
    pub split: Option<usize>,
    pub agg: Agg,
    /// `None` picks one that fits.
    pub grain: Option<Grain>,
    pub bars: bool,
    /// BigQuery added the rows up already: the column with the number of rows.
    /// The measure is a sum, followed by its count, lowest and highest value.
    pub rows: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct Chart {
    pub spec: Spec,
    /// Columns along the axis, of the measure and of the split.
    pub names: (String, String, Option<String>),
    /// What BigQuery added up, when the rows are not here, and the column of
    /// the x axis in the grid that this came from.
    pub data: Option<(Arc<Sheet>, usize)>,
    /// Whether bars were drawn last time, and whether there was room for them.
    pub bars: bool,
    pub fits: bool,
    /// The last series holds everything that has no colour of its own.
    pub other: bool,
    /// Bucket starts in microseconds; empty for categories.
    pub times: Vec<i64>,
    pub grain: Grain,
    /// The first and last bucket are only partly covered by the data.
    pub partial: (bool, bool),
    /// Every point stands for a single row, so there is nothing to add up.
    pub single: bool,
    /// Rows without a value on the x axis.
    pub skipped: usize,
    /// Render the Y/value axis on a signed logarithmic scale (`L` toggles).
    pub log_scale: bool,
}

/// `2026-01-31`, `2026-01`, `20260131`, each with a time after it if any.
fn parse(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| b.get(r)?.iter().try_fold(0i64, |a, c| c.is_ascii_digit().then(|| a * 10 + i64::from(c - b'0')));
    let dashed = b.get(4) == Some(&b'-');
    let (y, m, d) = match b.len() {
        7 if dashed => (n(0..4)?, n(5..7)?, 1),
        8 if !dashed => (n(0..4)?, n(4..6)?, n(6..8)?),
        10.. if dashed && b[7] == b'-' => (n(0..4)?, n(5..7)?, n(8..10)?),
        _ => return None,
    };
    let day = micros(NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32).filter(|_| (1800..2200).contains(&y))?);
    let clock = if b.len() >= 16 && matches!(b[10], b' ' | b'T') { (n(11..13)? * 60 + n(14..16)?) * (HOUR / 60) + if b.len() >= 19 { n(17..19)? * 1_000_000 } else { 0 } } else { 0 };
    Some(day + clock)
}

fn time_at(f: &Frame, c: usize, r: usize) -> Option<i64> {
    let col = &f.cols[c];
    match &col.data {
        _ if col.is_null(r) => None,
        Data::Ts(v) => Some(v[r]),
        _ => parse(col.str(r)?),
    }
}

/// Dates, times, and text that holds nothing but dates.
pub fn temporal(f: &Frame, c: usize) -> bool {
    let x = &f.fields[c];
    if x.repeated {
        return false;
    }
    match x.ty {
        Ty::Date | Ty::Datetime | Ty::Timestamp => true,
        Ty::String => {
            let mut some = (0..f.len).filter_map(|r| f.cols[c].str(r)).take(50).peekable();
            some.peek().is_some() && some.all(|s| parse(s).is_some())
        }
        _ => false,
    }
}

fn number(f: &Field) -> bool {
    f.ty.numeric() && !f.repeated
}

/// Numbers worth drawing: everything but ids and parts of dates.
pub fn measures(s: &Sheet) -> Vec<usize> {
    s.visible_src().into_iter().filter(|&c| number(&s.frame.fields[c]) && measure(&s.frame.fields[c]) != Some(false)).collect()
}

/// Columns that can go along the x axis: time, then names, then ids and such.
pub fn axes(s: &Sheet) -> Vec<usize> {
    let f = &s.frame;
    let (mut time, rest): (Vec<_>, Vec<_>) = s.visible_src().into_iter().partition(|&c| temporal(f, c));
    let mut rest: Vec<usize> = rest.into_iter().filter(|&c| measure(&f.fields[c]) == Some(false)).collect();
    rest.sort_by_key(|&c| number(&f.fields[c]));
    time.extend(rest);
    time
}

/// Adding up averages and rates means nothing.
fn agg_for(name: &str) -> Agg {
    let n = name.to_lowercase();
    let has = |v: &[&str]| v.iter().any(|w| n.split(|c: char| !c.is_alphanumeric()).any(|p| p == *w));
    if has(&["avg", "average", "mean", "median", "rate", "ratio", "pct", "percent", "percentage", "share", "price", "score", "ctr", "cpc", "cpa", "roas", "margin"]) {
        Agg::Avg
    } else if has(&["max", "cumulative", "running", "peak"]) {
        Agg::Max
    } else {
        Agg::Sum
    }
}

/// The chart the cursor and the pinned columns ask for.
pub fn suggest(s: &Sheet) -> Option<Spec> {
    let f = &s.frame;
    let (axes, nums) = (axes(s), measures(s));
    let here = s.src();
    let pins: Vec<usize> = s.cols.iter().filter(|c| c.pinned && !c.hidden).map(|c| c.src).collect();
    let on = |c: &usize| Some(*c) == here;
    let time = |c: &&usize| temporal(f, **c);
    // Of several dates, the one that is always there.
    let empty = |c: usize| (0..f.len.min(2000)).filter(|&r| f.cols[c].is_null(r)).count();
    // Next to a date, the id under the cursor is hardly what is meant.
    let dated = axes.first().is_some_and(|c| temporal(f, *c));
    let x = axes.iter().copied().find(|c| on(c) && !(dated && number(&f.fields[*c]))).or_else(|| axes.iter().filter(time).find(|c| pins.contains(c)).or_else(|| axes.iter().filter(time).min_by_key(|c| empty(**c))).or_else(|| axes.iter().find(|c| pins.contains(c))).or(axes.first()).copied())?;
    let y = nums.iter().copied().find(|c| on(c) && *c != x).or_else(|| nums.iter().copied().find(|c| *c != x));
    let split = pins.into_iter().find(|&c| c != x && matches!(f.fields[c].ty, Ty::String | Ty::Bool) && !f.fields[c].repeated);
    Some(Spec { x, y, split, agg: y.map_or(Agg::Count, |y| agg_for(&f.fields[y].name)), grain: None, bars: false, rows: None })
}

/// Columns with few enough values to give each a colour.
pub fn splits(s: &Sheet, x: usize) -> Vec<usize> {
    let f = &s.frame;
    let few = |c: usize| {
        let col = &f.cols[c];
        let lim = f.len.min(2000);
        match &col.data {
            Data::Bool(v) => {
                let (mut t, mut fa, mut n) = (false, false, false);
                for (r, &b) in v.iter().enumerate().take(lim) {
                    if col.is_null(r) { n = true; } else if b { t = true; } else { fa = true; }
                }
                usize::from(t) + usize::from(fa) + usize::from(n)
            }
            Data::Text(_) => {
                let mut seen: FxHashSet<Option<&str>> = FxHashSet::default();
                for r in 0..lim {
                    seen.insert(col.str(r));
                    if seen.len() > 60 {
                        return 61;
                    }
                }
                seen.len()
            }
            _ => 0,
        }
    };
    s.visible_src().into_iter().filter(|&c| c != x && !f.fields[c].repeated && matches!(f.fields[c].ty, Ty::String | Ty::Bool) && !temporal(f, c) && (2..=60).contains(&few(c))).collect()
}

/// Another measure, with the way of adding up that suits it.
pub fn with_measure(s: &Sheet, spec: &Spec, y: Option<usize>) -> Spec {
    Spec { y, agg: y.map_or(Agg::Count, |y| agg_for(&s.frame.fields[y].name)), ..spec.clone() }
}

#[derive(Clone, Copy)]
struct Acc {
    sum: f64,
    n: f64,
    min: f64,
    max: f64,
}

impl Acc {
    const NEW: Self = Self { sum: 0.0, n: 0.0, min: f64::INFINITY, max: f64::NEG_INFINITY };
    fn of(v: f64) -> Self {
        Self { sum: v, n: 1.0, min: v, max: v }
    }
    fn merge(&mut self, o: &Self) {
        self.sum += o.sum;
        self.n += o.n;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
    }
    fn get(&self, a: Agg) -> Option<f64> {
        (self.n > 0.0).then_some(match a {
            Agg::Sum => self.sum,
            Agg::Avg => self.sum / self.n,
            Agg::Min => self.min,
            Agg::Max => self.max,
            Agg::Count => self.n,
        })
    }
}

/// The finest grouping that suits the values and leaves a readable chart.
fn fitting(times: &[i64]) -> Grain {
    let (Some(a), Some(z)) = (times.iter().min(), times.iter().max()) else { return Grain::Day };
    // Monthly data drawn by day would be mostly holes.
    let own = [Grain::Year, Grain::Quarter, Grain::Month, Grain::Day, Grain::Hour, Grain::Minute].into_iter().find(|g| times.iter().all(|&t| g.floor(t) == t)).unwrap_or(Grain::Minute);
    let size = |g: Grain| (z - a) / (g.next(g.floor(*a)) - g.floor(*a)).max(1);
    GRAINS.into_iter().filter(|g| *g >= own).find(|g| size(*g) < POINTS as i64).unwrap_or(Grain::Year)
}

pub fn build(s: &Sheet, spec: &Spec) -> Option<Sheet> {
    let f = &*s.frame;
    let rows = s.targets();
    let time = temporal(f, spec.x);
    let mut skipped = 0;

    // Which bucket each row belongs to, in the order they are drawn later.
    let mut times: Vec<i64> = vec![];
    let mut place: FxHashMap<i64, u32> = FxHashMap::default();
    let mut at: Vec<Option<u32>> = Vec::with_capacity(rows.len());
    let mut firsts: Vec<u32> = vec![];
    let mut grain = spec.grain.unwrap_or(Grain::Day);
    let mut partial = (false, false);
    if time {
        let all: Vec<Option<i64>> = rows.iter().map(|&r| time_at(f, spec.x, r as usize)).collect();
        let known: Vec<i64> = all.iter().flatten().copied().collect();
        let (lo, hi) = (*known.iter().min()?, *known.iter().max()?);
        grain = spec.grain.unwrap_or_else(|| fitting(&known));
        let mut last = (i64::MIN, 0);
        for t in all {
            let Some(t) = t else {
                skipped += 1;
                at.push(None);
                continue;
            };
            let b = grain.floor(t);
            if last.0 != b || times.is_empty() {
                let next = times.len() as u32;
                let i = *place.entry(b).or_insert(next);
                if i == next {
                    times.push(b);
                }
                last = (b, i);
            }
            at.push(Some(last.1));
        }
        // Whether the outer buckets are whole can be told from finer values only.
        if grain > Grain::Day {
            let end = grain.next(grain.floor(hi));
            let step = if grain == Grain::Week || grain == Grain::Month { 1 } else { 31 };
            partial = (lo - grain.floor(lo) >= step * DAY, end - hi > step * DAY && !known.iter().all(|&t| Grain::Month.floor(t) == t || grain.floor(t) == t));
        }
    } else if matches!(f.cols[spec.x].data, Data::Text(_)) {
        let col = &f.cols[spec.x];
        let mut names: FxHashMap<Option<&str>, u32> = FxHashMap::default();
        for &r in &rows {
            let key = col.str(r as usize);
            let i = *names.entry(key).or_insert_with(|| {
                firsts.push(r);
                firsts.len() as u32 - 1
            });
            at.push(Some(i));
        }
    } else {
        let col = &f.cols[spec.x];
        let mut names: FxHashMap<String, u32> = FxHashMap::default();
        let mut name = String::new();
        for &r in &rows {
            name.clear();
            if col.is_null(r as usize) {
                name.push('\0');
            } else {
                col.write(r as usize, &mut name);
            }
            let i = match names.get(&name) {
                Some(&i) => i,
                None => {
                    names.insert(name.clone(), firsts.len() as u32);
                    firsts.push(r);
                    firsts.len() as u32 - 1
                }
            };
            at.push(Some(i));
        }
    }
    let buckets = if time { times.len() } else { firsts.len() };
    if buckets == 0 {
        return None;
    }

    // Parts of the split, the largest first.
    let mut part: Vec<u32> = vec![0; rows.len()];
    let mut parts: Vec<String> = vec![];
    let keep = spec.split.filter(|_| time || spec.agg.adds());
    if let Some(c) = keep {
        let col = &f.cols[c];
        if matches!(col.data, Data::Text(_)) {
            let mut ids: FxHashMap<&str, u32> = FxHashMap::default();
            for (p, &r) in part.iter_mut().zip(&rows) {
                let v = col.str(r as usize).unwrap_or("null");
                *p = *ids.entry(v).or_insert_with(|| {
                    parts.push(v.to_string());
                    parts.len() as u32 - 1
                });
            }
        } else {
            let mut ids: FxHashMap<String, u32> = FxHashMap::default();
            let mut buf = String::new();
            for (p, &r) in part.iter_mut().zip(&rows) {
                buf.clear();
                if col.is_null(r as usize) {
                    buf.push_str("null");
                } else {
                    col.write(r as usize, &mut buf);
                }
                *p = match ids.get(&buf) {
                    Some(&i) => i,
                    None => {
                        let i = parts.len() as u32;
                        parts.push(buf.clone());
                        ids.insert(buf.clone(), i);
                        i
                    }
                };
            }
        }
    }
    let n = parts.len().max(1);
    let value = |r: usize| match (spec.y.filter(|_| spec.agg != Agg::Count), spec.rows) {
        (None, None) => Some(Acc::of(0.0)),
        (None, Some(c)) => Some(Acc { n: f.cols[c].num(r)?, ..Acc::of(0.0) }),
        (Some(y), None) => f.cols[y].num(r).map(Acc::of),
        (Some(y), Some(_)) => {
            let v = |i: usize| f.cols[y + i].num(r);
            Some(Acc { sum: v(0)?, n: v(1)?, min: v(2)?, max: v(3)? })
        }
    };
    let mut total = vec![Acc::NEW; n];
    let mut single = spec.rows.is_none();
    let mut seen: FxHashMap<(u32, u32), (Acc, u32)> = FxHashMap::default();
    for ((&r, b), &p) in rows.iter().zip(&at).zip(&part) {
        if let (Some(b), Some(v)) = (b, value(r as usize)) {
            total[p as usize].merge(&v);
            let e = seen.entry((*b, p)).or_insert((Acc::NEW, 0u32));
            e.0.merge(&v);
            e.1 += 1;
            single &= e.1 == 1;
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    let weight = |p: usize| if spec.agg.adds() { total[p].get(spec.agg).unwrap_or(0.0).abs() } else { total[p].n };
    order.sort_by(|&a, &b| weight(b).total_cmp(&weight(a)).then(a.cmp(&b)));
    let mut slot = vec![None; n];
    let cut = if n > SERIES { SERIES - 1 } else { n };
    order.iter().take(cut).enumerate().for_each(|(i, &p)| slot[p] = Some(i));
    let mut width = cut;
    let rest = n - cut;
    if rest > 0 {
        order.iter().skip(cut).for_each(|&p| slot[p] = Some(cut));
        width += 1;
    }
    let mut cells = vec![Acc::NEW; buckets * width];
    for ((b, p), (a, _)) in &seen {
        if let Some(i) = slot[*p as usize] {
            cells[*b as usize * width + i].merge(a);
        }
    }

    // Time runs forward; categories go from large to small, unless they are
    // numbers such as hours, which have an order of their own.
    let mut line: Vec<usize> = (0..buckets).collect();
    if time {
        line.sort_by_key(|&b| times[b]);
    } else if number(&f.fields[spec.x]) {
        line.sort_by(|&a, &b| f.cols[spec.x].cmp(firsts[a] as usize, firsts[b] as usize, f.numeric_text(spec.x)));
    } else {
        let sum = |b: usize| cells[b * width..(b + 1) * width].iter().filter_map(|a| a.get(spec.agg)).fold(None, |a: Option<f64>, v| Some(a.unwrap_or(0.0) + v)).unwrap_or(f64::NEG_INFINITY);
        line.sort_by(|&a, &b| sum(b).total_cmp(&sum(a)));
    }

    let name = spec.y.filter(|_| spec.agg != Agg::Count).map_or("rows".to_string(), |y| f.fields[y].name.clone());
    let unit = spec.y.filter(|_| spec.agg != Agg::Count).map(|y| f.fields[y].unit).unwrap_or_default();
    let mut xf = f.fields[spec.x].clone();
    if time {
        xf.ty = if grain < Grain::Day { Ty::Timestamp } else { Ty::Date };
    }
    let mut fields = vec![xf];
    for i in 0..width {
        let label = match (keep, i == cut) {
            (None, _) => name.clone(),
            (_, true) => format!("other ({rest})"),
            _ => parts[order[i]].clone(),
        };
        let mut y = Field::new(&label, Ty::Float);
        y.unit = unit;
        fields.push(y);
    }
    let mut out = Frame::new(fields);
    for &b in &line {
        match time {
            true if grain < Grain::Day => out.cols[0].push_int(times[b]),
            true => out.cols[0].push_str(&date(times[b]).to_string()),
            false => out.cols[0].push_from(&f.cols[spec.x], firsts[b] as usize),
        }
        for i in 0..width {
            match cells[b * width + i].get(spec.agg) {
                Some(v) => out.cols[1 + i].push_float((v * 1e6).round() / 1e6),
                None => out.cols[1 + i].push_null(),
            }
        }
    }
    out.len = buckets;
    let by = if time { grain.name().to_string() } else { f.fields[spec.x].name.clone() };
    let mut sheet = Sheet::new(format!("{name} by {by}"), Kind::Data, Arc::new(out));
    // The last period that is over says more than one that just began.
    sheet.row = if time { (buckets - 1).saturating_sub(usize::from(partial.1)) } else { 0 };
    times.sort_unstable();
    sheet.chart = Some(Box::new(Chart { names: (f.fields[spec.x].name.clone(), name, keep.map(|c| f.fields[c].name.clone())), data: None, bars: false, fits: true, other: rest > 0, spec: spec.clone(), times, grain, partial, single, skipped, log_scale: false }));
    Some(sheet)
}

/// Builds a chart with one or more Y columns (`ys`). When `ys.len() <= 1`,
/// delegates to `build`; when `ys.len() > 1` (wide multi-series), each chosen
/// numeric column becomes its own series sharing the X axis.
pub fn build_multi(s: &Sheet, x: usize, ys: &[usize], split: Option<usize>, agg: Agg, grain: Option<Grain>, bars: bool) -> Option<Sheet> {
    if ys.len() <= 1 {
        let spec = Spec { x, y: ys.first().copied(), split, agg, grain, bars, rows: None };
        return build(s, &spec);
    }
    let f = &s.frame;
    let ys: Vec<usize> = ys.iter().copied().filter(|&c| c < f.cols.len()).take(SERIES).collect();
    if x >= f.cols.len() || ys.is_empty() || s.rows.is_empty() {
        return None;
    }
    let time = temporal(f, x);
    let mut skipped = 0usize;
    let mut keys: Vec<(usize, i64)> = vec![];
    let mut raw_times: Vec<i64> = vec![];
    if time {
        for &r in &s.rows {
            match time_at(f, x, r as usize) {
                Some(t) => {
                    raw_times.push(t);
                    keys.push((r as usize, t));
                }
                None => skipped += 1,
            }
        }
        if raw_times.is_empty() {
            return None;
        }
    }
    let grain = if time {
        let lo = *raw_times.iter().min().unwrap();
        let hi = *raw_times.iter().max().unwrap();
        grain.unwrap_or_else(|| {
            let span = (hi - lo).max(1);
            if span <= 2 * DAY {
                Grain::Hour
            } else if span <= POINTS as i64 * DAY {
                Grain::Day
            } else if span <= POINTS as i64 * 7 * DAY {
                Grain::Week
            } else if span <= POINTS as i64 * 31 * DAY {
                Grain::Month
            } else {
                Grain::Year
            }
        })
    } else {
        Grain::Day
    };

    let mut times: Vec<i64> = vec![];
    let mut firsts: Vec<usize> = vec![];
    let mut cells: Vec<Vec<Acc>> = vec![]; // [bucket][series]
    let width = ys.len();
    let mut single = true;

    if time {
        let mut tmap: FxHashMap<i64, usize> = FxHashMap::default();
        for (r, t) in keys {
            let b_t = grain.floor(t);
            let bi = *tmap.entry(b_t).or_insert_with(|| {
                let i = times.len();
                times.push(b_t);
                firsts.push(r);
                cells.push(vec![Acc::NEW; width]);
                i
            });
            for (si, &yc) in ys.iter().enumerate() {
                if let Some(v) = f.cols[yc].num(r) {
                    if cells[bi][si].n > 0.0 {
                        single = false;
                    }
                    cells[bi][si].merge(&Acc::of(v));
                }
            }
        }
    } else if matches!(f.cols[x].data, Data::Text(_)) {
        let col = &f.cols[x];
        let mut smap: FxHashMap<Option<&str>, usize> = FxHashMap::default();
        for &r in &s.rows {
            let r = r as usize;
            let bi = *smap.entry(col.str(r)).or_insert_with(|| {
                let i = firsts.len();
                firsts.push(r);
                cells.push(vec![Acc::NEW; width]);
                i
            });
            for (si, &yc) in ys.iter().enumerate() {
                if let Some(v) = f.cols[yc].num(r) {
                    if cells[bi][si].n > 0.0 {
                        single = false;
                    }
                    cells[bi][si].merge(&Acc::of(v));
                }
            }
        }
    } else {
        let mut buckets_map: FxHashMap<String, usize> = FxHashMap::default();
        let mut buf = String::new();
        for &r in &s.rows {
            let r = r as usize;
            buf.clear();
            if f.cols[x].is_null(r) {
                buf.push('\0');
            } else {
                f.cols[x].write(r, &mut buf);
            }
            let bi = match buckets_map.get(&buf) {
                Some(&i) => i,
                None => {
                    let i = firsts.len();
                    firsts.push(r);
                    cells.push(vec![Acc::NEW; width]);
                    buckets_map.insert(buf.clone(), i);
                    i
                }
            };
            for (si, &yc) in ys.iter().enumerate() {
                if let Some(v) = f.cols[yc].num(r) {
                    if cells[bi][si].n > 0.0 {
                        single = false;
                    }
                    cells[bi][si].merge(&Acc::of(v));
                }
            }
        }
    }

    let buckets = firsts.len();
    if buckets == 0 {
        return None;
    }
    let mut order: Vec<usize> = (0..buckets).collect();
    if time {
        order.sort_by_key(|&b| times[b]);
    } else {
        let total = |b: usize| -> f64 { (0..width).filter_map(|i| cells[b][i].get(agg)).map(f64::abs).sum() };
        order.sort_by(|&a, &b| total(b).total_cmp(&total(a)));
    }
    let mut xf = f.fields[x].clone();
    if time {
        xf.ty = if grain < Grain::Day { Ty::Timestamp } else { Ty::Date };
    }
    let mut fields = vec![xf];
    for &yc in &ys {
        let mut yf = Field::new(&f.fields[yc].name, Ty::Float);
        yf.unit = f.fields[yc].unit;
        fields.push(yf);
    }
    let mut out = Frame::new(fields);
    let mut sorted_times = vec![];
    for &b in &order {
        if time {
            sorted_times.push(times[b]);
            if grain < Grain::Day {
                out.cols[0].push_int(times[b]);
            } else {
                out.cols[0].push_str(&date(times[b]).to_string());
            }
        } else {
            out.cols[0].push_from(&f.cols[x], firsts[b]);
        }
        for i in 0..width {
            match cells[b][i].get(agg) {
                Some(v) => out.cols[1 + i].push_float((v * 1e6).round() / 1e6),
                None => out.cols[1 + i].push_null(),
            }
        }
    }
    out.len = buckets;
    let y_names = ys.iter().map(|&c| f.fields[c].name.as_str()).collect::<Vec<_>>().join(", ");
    let mut sheet = Sheet::new(format!("{y_names} by {}", f.fields[x].name), Kind::Data, Arc::new(out));
    sheet.row = if time { buckets.saturating_sub(1) } else { 0 };
    let spec = Spec { x, y: Some(ys[0]), split: None, agg, grain: Some(grain), bars, rows: None };
    sheet.chart = Some(Box::new(Chart {
        names: (f.fields[x].name.clone(), y_names, None),
        data: None,
        bars,
        fits: true,
        other: false,
        spec,
        times: sorted_times,
        grain,
        partial: (false, false),
        single,
        skipped,
        log_scale: false,
    }));
    Some(sheet)
}

/// The filters that lead to the rows behind a point: `of` is the sheet the
/// chart was made from.
pub fn behind(chart: &Sheet, of: &Sheet) -> Option<Vec<Filter>> {
    let (c, r) = (chart.chart.as_ref()?, chart.cur()?);
    let x = c.data.as_ref().map_or(c.spec.x, |d| d.1);
    let Some(&t) = c.times.get(r) else {
        let null = chart.frame.cols[0].is_null(r);
        return Some(vec![Filter { col: x, op: if null { Op::Null } else { Op::Eq }, val: chart.frame.text(0, r) }]);
    };
    // Text is compared as text, so the limits are written the way it is.
    let sample = (0..of.frame.len).find_map(|r| of.frame.cols[x].str(r)).filter(|_| of.frame.fields[x].ty == Ty::String).map_or(0, str::len);
    let write = |t: i64| match sample {
        7 => date(t).format("%Y-%m").to_string(),
        8 => date(t).format("%Y%m%d").to_string(),
        // A DATETIME has a T in the middle.
        _ if c.grain < Grain::Day && of.frame.fields[x].ty != Ty::Timestamp => super::frame::fmt_ts(t).replace(' ', "T"),
        _ if c.grain < Grain::Day => super::frame::fmt_ts(t),
        _ => date(t).to_string(),
    };
    Some(vec![Filter { col: x, op: Op::Ge, val: write(t) }, Filter { col: x, op: Op::Lt, val: write(c.grain.next(t)) }])
}

/// A name for a point in time, short enough for an axis or complete.
pub fn label(t: i64, g: Grain, full: bool) -> String {
    let d = date(t);
    let clock = || format!("{:02}:{:02}", t.rem_euclid(DAY) / HOUR, t.rem_euclid(HOUR) / (HOUR / 60));
    match (g, full) {
        (Grain::Minute | Grain::Hour, true) => format!("{} {}", d.format("%a %-d %b %Y"), clock()),
        (Grain::Minute | Grain::Hour, false) => clock(),
        (Grain::Day, true) => d.format("%a %-d %b %Y").to_string(),
        (Grain::Week, true) => d.format("week of %-d %b %Y").to_string(),
        (Grain::Day | Grain::Week, false) => d.format("%-d %b").to_string(),
        (Grain::Month, true) => d.format("%B %Y").to_string(),
        (Grain::Month, false) => d.format("%b").to_string(),
        (Grain::Quarter, true) => format!("Q{} {}", d.month0() / 3 + 1, d.year()),
        (Grain::Quarter, false) => format!("Q{}", d.month0() / 3 + 1),
        (Grain::Year, _) => d.year().to_string(),
    }
}

/// Round numbers that span `lo..hi` in about `n` steps.
pub fn ticks(lo: f64, hi: f64, n: usize) -> Vec<f64> {
    let span = (hi - lo).max(f64::MIN_POSITIVE);
    let raw = span / n.max(1) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0].into_iter().map(|m| m * mag).find(|s| *s >= raw * 0.999).unwrap_or(10.0 * mag);
    let first = (lo / step).floor() as i64;
    let last = (hi / step).ceil() as i64;
    // So far from zero that the steps are lost in the digits of the number.
    if first.unsigned_abs().max(last.unsigned_abs()) > 1 << 53 {
        return vec![lo];
    }
    (first..=last.min(first + 50)).map(|i| i as f64 * step).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(cols: &[(&str, Ty)], rows: &[&[&str]]) -> Sheet {
        let mut f = Frame::new(cols.iter().map(|(n, t)| Field::new(n, *t)).collect());
        for r in rows {
            for (c, v) in f.cols.iter_mut().zip(*r) {
                if *v == "null" { c.push_null() } else { c.push_str(v) }
            }
            f.len += 1;
        }
        Sheet::new("t", Kind::Data, Arc::new(f))
    }

    fn col(s: &Sheet, c: usize) -> Vec<String> {
        (0..s.frame.len).map(|r| if s.frame.cols[c].is_null(r) { "null".into() } else { s.frame.text(c, r) }).collect()
    }

    const SALES: &[(&str, Ty)] = &[("day", Ty::Date), ("channel", Ty::String), ("store_id", Ty::Int), ("revenue", Ty::Float), ("avg_price", Ty::Float)];

    #[test]
    fn a_date_and_a_number_make_a_line() {
        let s = sheet(SALES, &[&["2026-01-02", "web", "1", "10", "2"], &["2026-01-01", "app", "2", "5", "4"], &["2026-01-02", "app", "3", "1", "6"], &["null", "app", "3", "100", "6"]]);
        let p = suggest(&s).unwrap();
        assert_eq!((p.x, p.y, p.agg, p.split), (0, Some(3), Agg::Sum, None), "an id is no measure");
        let c = build(&s, &p).unwrap();
        assert_eq!((col(&c, 0), col(&c, 1)), (vec!["2026-01-01".into(), "2026-01-02".into()], vec!["5".into(), "11".into()]));
        let k = c.chart.as_ref().unwrap();
        assert_eq!((k.skipped, k.single, k.grain), (1, false, Grain::Day));
        // Averages are not added up.
        let p = with_measure(&s, &p, Some(4));
        assert_eq!(col(&build(&s, &p).unwrap(), 1), ["4", "4"]);
        // The pinned column splits it.
        let mut s = s;
        s.goto_src(1);
        s.pin();
        s.goto_src(3);
        let c = build(&s, &suggest(&s).unwrap()).unwrap();
        assert_eq!(c.frame.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["day", "web", "app"]);
        assert_eq!(col(&c, 1), ["null", "10"]);
    }

    #[test]
    fn time_is_grouped_to_fit() {
        let days: Vec<String> = (0..1000).map(|i| date(micros(NaiveDate::from_ymd_opt(2023, 1, 10).unwrap()) + i * DAY).to_string()).collect();
        let rows: Vec<Vec<&str>> = days.iter().map(|d| vec![d.as_str(), "1"]).collect();
        let s = sheet(&[("d", Ty::Date), ("n", Ty::Int)], &rows.iter().map(|r| &r[..]).collect::<Vec<_>>());
        let mut p = suggest(&s).unwrap();
        let c = build(&s, &p).unwrap();
        assert_eq!(c.chart.as_ref().unwrap().grain, Grain::Week);
        assert_eq!(col(&c, 1)[1], "7");
        p.grain = Some(Grain::Month);
        let c = build(&s, &p).unwrap();
        assert_eq!((col(&c, 0)[0].as_str(), col(&c, 1)[0].as_str()), ("2023-01-01", "22"));
        assert_eq!(c.chart.as_ref().unwrap().partial, (true, true), "January started late, and the last month is not over");
        assert_eq!(behind(&c, &s).unwrap().iter().map(|f| f.val.clone()).collect::<Vec<_>>(), ["2025-09-01", "2025-10-01"]);
        // Monthly text stays monthly.
        let s = sheet(&[("month", Ty::String), ("n", Ty::Int)], &[&["2025-11", "1"], &["2025-12", "2"], &["2026-01", "3"]]);
        let mut c = build(&s, &suggest(&s).unwrap()).unwrap();
        let k = c.chart.as_ref().unwrap();
        assert_eq!((k.grain, k.partial, k.single), (Grain::Month, (false, false), true));
        c.row = 1;
        assert_eq!(behind(&c, &s).unwrap()[1].val, "2026-01");
    }

    #[test]
    fn categories_go_from_large_to_small_and_the_rest_adds_up() {
        let rows: Vec<Vec<String>> = (0..9).map(|i| vec![["Oslo", "Rome", "Bern"][i % 3].into(), format!("p{i}"), (i + 1).to_string()]).collect();
        let rows: Vec<Vec<&str>> = rows.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let mut s = sheet(&[("city", Ty::String), ("product", Ty::String), ("n", Ty::Int)], &rows.iter().map(|r| &r[..]).collect::<Vec<_>>());
        let c = build(&s, &suggest(&s).unwrap()).unwrap();
        assert_eq!((col(&c, 0), col(&c, 1)), (vec!["Bern".into(), "Rome".into(), "Oslo".into()], vec!["18".into(), "15".into(), "12".into()]));
        s.goto_src(1);
        s.pin();
        s.goto_src(0);
        let c = build(&s, &suggest(&s).unwrap()).unwrap();
        assert_eq!((c.frame.cols.len(), c.chart.as_ref().unwrap().other, c.frame.fields[SERIES].name.as_str()), (1 + SERIES, true, "other (4)"));
        let all: f64 = (1..=SERIES).flat_map(|i| (0..3).filter_map(|r| c.frame.cols[i].num(r)).collect::<Vec<_>>()).sum();
        assert_eq!(all, 45.0, "nothing is lost in other");
    }

    #[test]
    fn sums_from_bigquery_fold_further() {
        let s = sheet(
            &[("day", Ty::Date), ("rows", Ty::Int), ("revenue", Ty::Float), ("vals", Ty::Int), ("low", Ty::Float), ("high", Ty::Float)],
            &[&["2026-01-05", "10", "100", "10", "1", "30"], &["2026-01-06", "30", "900", "20", "2", "80"], &["2026-01-07", "5", "null", "0", "null", "null"]],
        );
        let mut p = Spec { x: 0, y: Some(2), split: None, agg: Agg::Avg, grain: Some(Grain::Week), bars: false, rows: Some(1) };
        assert_eq!(col(&build(&s, &p).unwrap(), 1), ["33.333333"], "weighted, not the mean of two means");
        for (agg, want) in [(Agg::Count, "45"), (Agg::Max, "80"), (Agg::Min, "1")] {
            p.agg = agg;
            assert_eq!(col(&build(&s, &p).unwrap(), 1), [want]);
        }
    }

    #[test]
    fn grains_and_ticks() {
        let t = parse("2026-12-26 13:45:10").unwrap();
        let f = |g: Grain| crate::grid::frame::fmt_ts(g.floor(t));
        assert!(f(Grain::Hour).starts_with("2026-12-26 13:00") && f(Grain::Week).starts_with("2026-12-21") && f(Grain::Quarter).starts_with("2026-10-01"));
        assert_eq!(date(Grain::Quarter.next(Grain::Quarter.floor(t))).to_string(), "2027-01-01");
        for g in GRAINS {
            assert!(g.next(g.floor(t)) > t && g.floor(g.next(g.floor(t))) == g.next(g.floor(t)));
        }
        assert_eq!(ticks(1e18, 1e18, 4), [1e18]);
        assert_eq!(ticks(-1e300, -1e300, 4), [-1e300]);
        assert_eq!(ticks(0.0, 97.0, 4), [0.0, 25.0, 50.0, 75.0, 100.0]);
        assert_eq!(ticks(-3.0, 7.0, 4), [-5.0, -2.5, 0.0, 2.5, 5.0, 7.5]);
        assert!(parse("2026-13-01").is_none() && parse("hello wo").is_none() && parse("12345678").is_none());
    }

    #[test]
    fn wide_multi_series_plots_multiple_y_columns() {
        let s = sheet(
            &[("day", Ty::Date), ("revenue", Ty::Float), ("cost", Ty::Float), ("profit", Ty::Float)],
            &[&["2026-01-01", "100", "60", "40"], &["2026-01-02", "150", "70", "80"]],
        );
        let c = build_multi(&s, 0, &[1, 2, 3], None, Agg::Sum, Some(Grain::Day), false).unwrap();
        assert_eq!(c.frame.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["day", "revenue", "cost", "profit"]);
        assert_eq!(col(&c, 1), ["100", "150"]);
        assert_eq!(col(&c, 2), ["60", "70"]);
        assert_eq!(col(&c, 3), ["40", "80"]);
    }
}
