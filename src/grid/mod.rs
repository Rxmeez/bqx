//! Columnar result data and the VisiData-style sheets built on top of it.
pub mod chart;
pub mod diff;
pub mod expr;
pub mod frame;
pub mod join;
pub mod ops;
pub mod remote;
pub mod sheet;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Fast non-cryptographic hasher (folded multiply + SplitMix64 avalanche) for internal,
/// non-adversarial grid grouping, diffing, profiling, and charting.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    /// Both halves of the product, or a difference in the last letter of eight
    /// could be undone by the next one: rows are compared by this number alone.
    #[inline]
    fn mix(&mut self, v: u64) {
        let x = u128::from(self.0 ^ v ^ 0x9e37_79b9_7f4a_7c15) * u128::from(FX_K);
        self.0 = x as u64 ^ (x >> 64) as u64;
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // Avalanche high bits down into low bits so inputs with trailing zeros
        // (e.g. f64::to_bits() or day-aligned timestamps) spread evenly across
        // HashMap buckets instead of colliding on low bits.
        let mut h = self.0;
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            self.mix(u64::from_ne_bytes(bytes[..8].try_into().unwrap()));
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            self.mix(u64::from(u32::from_ne_bytes(bytes[..4].try_into().unwrap())));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            self.mix(u64::from(u16::from_ne_bytes(bytes[..2].try_into().unwrap())));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.mix(u64::from(b));
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.mix(i as u64);
    }
}

pub(crate) type FxBuild = BuildHasherDefault<FxHasher>;
pub(crate) type FxHashMap<K, V> = HashMap<K, V, FxBuild>;
pub(crate) type FxHashSet<K> = HashSet<K, FxBuild>;

/// How many threads a job over `n` rows deserves.
pub(crate) fn threads(n: usize) -> usize {
    if n < 50_000 { 1 } else { cores() }
}

pub(crate) fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |p| p.get().min(8))
}

/// Maps items on several threads, keeping their order. A thread takes the next
/// item when it is done with one, so uneven items share the work well.
pub(crate) fn par_map<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let n = items.len().min(cores());
    if n < 2 {
        return items.into_iter().map(f).collect();
    }
    let queue = std::sync::Mutex::new(items.into_iter().enumerate());
    let work = || {
        let mut done = vec![];
        loop {
            // The lock is gone before the work starts.
            let next = queue.lock().expect("taking an item does not panic").next();
            let Some((i, x)) = next else { return done };
            done.push((i, f(x)));
        }
    };
    let mut out: Vec<(usize, R)> = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..n).map(|_| s.spawn(work)).collect();
        jobs.into_iter().flat_map(|j| j.join().expect("the work does not panic")).collect()
    });
    out.sort_unstable_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// The first answer in `range`, as one scan from its start would find it. `f`
/// scans a block of the range and returns where its first answer is.
pub(crate) fn par_first<T: Send>(range: Range<usize>, block: usize, f: impl Fn(Range<usize>) -> Option<(usize, T)> + Sync) -> Option<(usize, T)> {
    let upto = |a: usize| a..(a + block).min(range.end);
    // Often the answer is near, and threads would only cost time.
    let first = f(upto(range.start));
    let from = range.start + block;
    if first.is_some() || from >= range.end {
        return first;
    }
    let (next, best) = (AtomicUsize::new(from), AtomicUsize::new(usize::MAX));
    let work = || loop {
        // Blocks are handed out in order, so all before the best one are taken.
        let a = next.fetch_add(block, Relaxed);
        if a >= range.end || a > best.load(Relaxed) {
            return None;
        }
        if let Some(x) = f(upto(a)) {
            best.fetch_min(x.0, Relaxed);
            return Some(x);
        }
    };
    let found: Vec<_> = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..cores()).map(|_| s.spawn(work)).collect();
        jobs.into_iter().filter_map(|j| j.join().expect("the scan does not panic")).collect()
    });
    found.into_iter().min_by_key(|x| x.0)
}

/// Work on more rows than this happens on another thread.
pub const BIG: usize = 100_000;

/// `0..n` in as many parts as it deserves threads, at least one.
pub(crate) fn parts(n: usize) -> Vec<Range<usize>> {
    let size = n.div_ceil(threads(n)).max(1);
    (0..n.max(1)).step_by(size).map(|a| a..(a + size).min(n)).collect()
}

/// A stable sort on several threads.
pub(crate) fn par_sort<T: Copy + Default + Send + Sync>(v: &mut Vec<T>, cmp: impl Fn(&T, &T) -> Ordering + Sync) {
    let (len, n, cmp) = (v.len(), threads(v.len()), &cmp);
    if n == 1 {
        return v.sort_by(cmp);
    }
    let mut run = len.div_ceil(n);
    std::thread::scope(|s| v.chunks_mut(run).for_each(|c| _ = s.spawn(move || c.sort_by(cmp))));
    let mut to = vec![T::default(); len];
    while run < len {
        let step = run * 2;
        // The last merges are few but long, so all threads share each of them.
        let ways = n.div_ceil(len.div_ceil(step));
        std::thread::scope(|s| {
            for (pair, out) in v.chunks(step).zip(to.chunks_mut(step)) {
                let (a, b) = pair.split_at(run.min(pair.len()));
                merge(s, a, b, out, cmp, ways);
            }
        });
        std::mem::swap(v, &mut to);
        run = step;
    }
}

/// Merges two sorted runs, sharing the work out among `ways` threads.
fn merge<'s, T: Copy + Send + Sync, F: Fn(&T, &T) -> Ordering + Sync>(
    s: &'s std::thread::Scope<'s, '_>,
    a: &'s [T],
    b: &'s [T],
    out: &'s mut [T],
    cmp: &'s F,
    ways: usize,
) {
    if ways > 1 && !a.is_empty() {
        let mid = a.len() / 2;
        // Equal rows of `b` go after this one of `a`: the left run came first.
        let at = b.partition_point(|x| cmp(x, &a[mid]).is_lt());
        let ((a, a2), (b, b2)) = (a.split_at(mid), b.split_at(at));
        let (out, out2) = out.split_at_mut(mid + at);
        merge(s, a, b, out, cmp, ways / 2);
        return merge(s, a2, b2, out2, cmp, ways - ways / 2);
    }
    s.spawn(move || {
        let (mut i, mut j) = (0, 0);
        for o in out {
            if i == a.len() || j < b.len() && cmp(&b[j], &a[i]).is_lt() {
                *o = b[j];
                j += 1;
            } else {
                *o = a[i];
                i += 1;
            }
        }
    });
}

/// Sorts rows by one column like `Col::cmp`, keeping the order of equal ones.
/// Comparing a number next to the row is much quicker than fetching both cells.
pub(crate) fn sort_by_col(rows: &mut Vec<u32>, f: &frame::Frame, c: usize, desc: bool) {
    use frame::Data;
    let col = &f.cols[c];
    let mut nulls = vec![];
    if col.has_nulls() {
        rows.retain(|&r| {
            let null = col.is_null(r as usize);
            if null {
                nulls.push(r);
            }
            !null
        });
    }
    let sign = |x: i64| x as u64 ^ 1 << 63;
    // The order of `f64::total_cmp`.
    let float = |x: f64| {
        let bits = x.to_bits() as i64;
        sign(bits ^ ((bits >> 63) as u64 >> 1) as i64)
    };
    match &col.data {
        Data::Int(v) | Data::Ts(v) => sort_by_key(rows, desc, |r| sign(v[r]), None),
        Data::Float(v) => sort_by_key(rows, desc, |r| float(v[r]), None),
        Data::Bool(v) => sort_by_key(rows, desc, |r| v[r].into(), None),
        Data::Text(_) if f.numeric_text(c) => sort_by_key(rows, desc, |r| float(col.num(r).unwrap_or(f64::NAN)), None),
        Data::Text(t) => {
            // What all values start with says nothing.
            let first = rows.first().map_or(&[][..], |&r| t.bytes_at(r as usize));
            let same = par_map(parts(rows.len()), |p| {
                rows[p].iter().fold(first.len(), |n, &r| first[..n].iter().zip(t.bytes_at(r as usize)).take_while(|(a, b)| a == b).count())
            });
            let skip = same.into_iter().min().unwrap_or(0);
            let key = |r| {
                let (mut b, rest) = ([0; 8], &t.bytes_at(r)[skip..]);
                let n = rest.len().min(8);
                b[..n].copy_from_slice(&rest[..n]);
                u64::from_be_bytes(b)
            };
            sort_by_key(rows, desc, key, Some(&|a, b| t.bytes_at(a)[skip..].cmp(&t.bytes_at(b)[skip..])));
        }
    }
    // Nulls sort first ascending, matching GoogleSQL.
    if desc {
        rows.append(&mut nulls);
    } else if !nulls.is_empty() {
        nulls.append(rows);
        *rows = nulls;
    }
}

/// `tie` decides between rows with the same key.
fn sort_by_key(rows: &mut [u32], desc: bool, key: impl Fn(usize) -> u64 + Sync, tie: Option<&(dyn Fn(usize, usize) -> Ordering + Sync)>) {
    let mut v: Vec<(u64, u32)> = par_map(parts(rows.len()), |p| rows[p].iter().map(|&r| (key(r as usize), r)).collect::<Vec<_>>()).concat();
    match (tie, desc) {
        (None, false) => par_sort(&mut v, |a, b| a.0.cmp(&b.0)),
        (None, true) => par_sort(&mut v, |a, b| b.0.cmp(&a.0)),
        (Some(tie), _) => par_sort(&mut v, |a, b| {
            let (a, b) = if desc { (b, a) } else { (a, b) };
            a.0.cmp(&b.0).then_with(|| tie(a.1 as usize, b.1 as usize))
        }),
    }
    rows.iter_mut().zip(v).for_each(|(r, x)| *r = x.1);
}

#[cfg(test)]
mod sort_tests {
    #[test]
    fn threads_sort_like_one() {
        // Many ties, so an unstable merge would show.
        let mut v: Vec<u32> = (0..200_003u32).map(|i| i.wrapping_mul(2_654_435_761)).collect();
        let mut w = v.clone();
        let cmp = |a: &u32, b: &u32| (a % 97).cmp(&(b % 97));
        super::par_sort(&mut v, cmp);
        w.sort_by(cmp);
        assert_eq!(v, w);
    }

    #[test]
    fn threads_map_in_order() {
        let v: Vec<usize> = (0..1000).collect();
        assert_eq!(super::par_map(v.clone(), |x| x * 3), v.iter().map(|x| x * 3).collect::<Vec<_>>());
        assert!(super::par_map(Vec::<u8>::new(), |x| x).is_empty());
    }

    #[test]
    fn fx_hasher_avalanches_high_bits_into_low_buckets() {
        use std::hash::{Hash, Hasher};
        let mut buckets = [false; 64];
        for i in 1..=200 {
            let mut h = super::FxHasher::default();
            (i as f64).to_bits().hash(&mut h);
            buckets[(h.finish() & 63) as usize] = true;
        }
        assert!(buckets.iter().filter(|&&b| b).count() > 48, "f64 bits should spread across low buckets");
    }

    /// `1234567a` and `1234567A` then `a` and `u` gave the same number before.
    #[test]
    fn similar_texts_have_different_hashes() {
        use std::hash::{Hash, Hasher};
        let mut seen = std::collections::HashSet::new();
        for (x, y) in (b' '..b'~').flat_map(|x| (b' '..b'~').map(move |y| (x, y))) {
            let mut h = super::FxHasher::default();
            format!("1234567{}{}2345678", x as char, y as char).hash(&mut h);
            assert!(seen.insert(h.finish()), "{} {}", x as char, y as char);
        }
    }
}
