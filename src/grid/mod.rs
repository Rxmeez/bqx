//! Columnar result data and the VisiData-style sheets built on top of it.
pub mod chart;
pub mod diff;
pub mod expr;
pub mod frame;
pub mod join;
pub mod ops;
pub mod remote;
pub mod sheet;

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Fast non-cryptographic hasher (FxHash + SplitMix64 avalanche) for internal,
/// non-adversarial grid grouping, diffing, profiling, and charting.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn mix(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(FX_K);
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

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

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

/// A stable sort on several threads using a single ping-pong scratch buffer.
fn par_sort(v: &mut Vec<u32>, cmp: &(dyn Fn(&u32, &u32) -> std::cmp::Ordering + Sync)) {
    let n = threads(v.len());
    if n == 1 {
        return v.sort_by(cmp);
    }
    let len = v.len();
    let mut run = len.div_ceil(n);
    std::thread::scope(|s| v.chunks_mut(run).for_each(|c| _ = s.spawn(move || c.sort_by(cmp))));
    let mut scratch = vec![0u32; len];
    let mut in_v = true;
    while run < len {
        let step = run * 2;
        let (src, dst): (&[u32], &mut [u32]) = if in_v { (v.as_slice(), scratch.as_mut_slice()) } else { (scratch.as_slice(), v.as_mut_slice()) };
        std::thread::scope(|s| {
            for (src_pair, dst_pair) in src.chunks(step).zip(dst.chunks_mut(step)) {
                s.spawn(move || {
                    if src_pair.len() <= run {
                        dst_pair.copy_from_slice(src_pair);
                    } else {
                        let (a, b) = src_pair.split_at(run);
                        merge_into(a, b, dst_pair, cmp);
                    }
                });
            }
        });
        in_v = !in_v;
        run = step;
    }
    if !in_v {
        *v = scratch;
    }
}

fn merge_into(a: &[u32], b: &[u32], out: &mut [u32], cmp: &(dyn Fn(&u32, &u32) -> std::cmp::Ordering + Sync)) {
    let (mut i, mut j, mut k) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        // Equal rows keep their order: the left run came first.
        if cmp(&b[j], &a[i]).is_lt() {
            out[k] = b[j];
            j += 1;
        } else {
            out[k] = a[i];
            i += 1;
        }
        k += 1;
    }
    if i < a.len() {
        out[k..k + (a.len() - i)].copy_from_slice(&a[i..]);
    } else if j < b.len() {
        out[k..k + (b.len() - j)].copy_from_slice(&b[j..]);
    }
}

#[cfg(test)]
mod sort_tests {
    #[test]
    fn threads_sort_like_one() {
        // Many ties, so an unstable merge would show.
        let mut v: Vec<u32> = (0..200_003u32).map(|i| i.wrapping_mul(2_654_435_761)).collect();
        let mut w = v.clone();
        let cmp = |a: &u32, b: &u32| (a % 97).cmp(&(b % 97));
        super::par_sort(&mut v, &cmp);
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
}
