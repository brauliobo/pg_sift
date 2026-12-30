//! Pure Format 1 key-range partitioning and heavy-key isolation (`#![forbid(unsafe_code)]`).

#[inline]
pub fn range_of_key(bounds: &[i64], key: i64) -> usize {
    let (mut lo, mut hi) = (0usize, bounds.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if key <= bounds[mid] {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Computes strictly-increasing upper range boundaries from a sorted sample.
pub fn cut_ranges(nr: usize, sample: &[i64]) -> Vec<i64> {
    let nr_u = nr.max(1);
    let mut bounds = Vec::with_capacity(nr_u);
    if !sample.is_empty() && nr_u > 1 {
        let nsample = sample.len() as u64;
        for i in 0..(nr_u - 1) {
            let idx = ((i as u64 + 1) * nsample / (nr_u as u64)).saturating_sub(1) as usize;
            let q = sample[idx.min(sample.len() - 1)];
            if bounds.last().is_none_or(|&prev| q > prev) {
                bounds.push(q);
            }
        }
    }
    bounds
}

#[derive(Copy, Clone)]
struct KeyRun {
    key: i64,
    count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedRanges {
    pub bounds: Vec<i64>,
    pub single: Vec<bool>,
    pub nsingle: usize,
}

/// Isolates heavy keys into singleton ranges while balancing remaining keys across `nr` buckets.
pub fn isolate_ranges(
    nr: i32,
    entries: u64,
    ksample: &[i64],
    nksample: u32,
    heavy_rows: u64,
    max_single: i32,
) -> IsolatedRanges {
    let per_key = (entries as f64) / f64::from(nksample.max(1));
    let min_count = ((heavy_rows as f64) / per_key.max(1e-9)).ceil().max(3.0) as u32;
    let mut runs: Vec<KeyRun> = Vec::new();
    let mut i = 0usize;
    while i < ksample.len() {
        let mut j = i;
        let k = ksample[i];
        while j < ksample.len() && ksample[j] == k {
            j += 1;
        }
        runs.push(KeyRun {
            key: k,
            count: (j - i) as u32,
        });
        i = j;
    }
    sift_host::sort::sort_unstable_by(&mut runs[..], &mut |a, b| {
        b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key))
    });
    let max_s = max_single.max(0) as usize;
    let mut nsingle = 0usize;
    while nsingle < runs.len()
        && nsingle < max_s
        && runs[nsingle].count >= min_count
        && runs[nsingle].key > i64::MIN
    {
        nsingle += 1;
    }
    let mut tail = 0u64;
    for r in &runs[nsingle..] {
        tail += u64::from(r.count);
    }
    sift_host::sort::sort_unstable_by_key(&mut runs[..nsingle], |r| r.key);
    sift_host::sort::sort_unstable_by_key(&mut runs[nsingle..], |r| r.key);
    let cap = (nr.max(1) as usize) + 2 * nsingle + 2;
    let mut bounds = Vec::with_capacity(cap);
    let mut single = Vec::with_capacity(cap);
    let mut bound_add = |val: i64, is_single: bool| {
        if bounds.last().is_some_and(|&prev| val <= prev) {
            return;
        }
        bounds.push(val);
        single.push(is_single);
    };
    let denom = (nr - 2 * (nsingle as i32)).max(1) as f64;
    let target = (tail as f64) / denom;
    let (mut h, mut taken, mut emitted) = (0usize, 0u64, 0usize);
    let nrun = runs.len();
    for idx in nsingle..=nrun {
        while h < nsingle && (idx == nrun || runs[h].key < runs[idx].key) {
            bound_add(runs[h].key - 1, false);
            bound_add(runs[h].key, true);
            h += 1;
        }
        if idx == nrun {
            break;
        }
        taken += u64::from(runs[idx].count);
        if (taken as f64) >= target * ((emitted + 1) as f64) {
            bound_add(runs[idx].key, false);
            emitted += 1;
        }
    }
    IsolatedRanges {
        bounds,
        single,
        nsingle,
    }
}
