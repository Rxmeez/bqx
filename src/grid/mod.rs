//! Columnar result data and the VisiData-style sheets built on top of it.
pub mod chart;
pub mod diff;
pub mod frame;
pub mod join;
pub mod ops;
pub mod remote;
pub mod sheet;

/// How many threads a job over `n` rows deserves.
fn threads(n: usize) -> usize {
    if n < 50_000 { 1 } else { std::thread::available_parallelism().map_or(1, |p| p.get().min(8)) }
}

/// Work on more rows than this happens on another thread.
pub const BIG: usize = 100_000;

/// A stable sort on several threads: sorted runs, then merges in pairs.
fn par_sort(v: &mut Vec<u32>, cmp: &(dyn Fn(&u32, &u32) -> std::cmp::Ordering + Sync)) {
    let n = threads(v.len());
    if n == 1 {
        return v.sort_by(cmp);
    }
    let size = v.len().div_ceil(n);
    std::thread::scope(|s| v.chunks_mut(size).for_each(|c| _ = s.spawn(move || c.sort_by(cmp))));
    let mut runs: Vec<Vec<u32>> = v.chunks(size).map(<[u32]>::to_vec).collect();
    while runs.len() > 1 {
        runs = std::thread::scope(|s| {
            let jobs: Vec<_> = runs.chunks(2).map(|p| s.spawn(move || if let [a, b] = p { merge(a, b, cmp) } else { p[0].clone() })).collect();
            jobs.into_iter().map(|j| j.join().expect("comparisons do not panic")).collect()
        });
    }
    *v = runs.pop().unwrap_or_default();
}

fn merge(a: &[u32], b: &[u32], cmp: &(dyn Fn(&u32, &u32) -> std::cmp::Ordering + Sync)) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        // Equal rows keep their order: the left run came first.
        if cmp(&b[j], &a[i]).is_lt() {
            out.push(b[j]);
            j += 1;
        } else {
            out.push(a[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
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
}
