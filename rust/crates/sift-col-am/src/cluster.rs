//! Pure-Rust format-neutral zone clustering math (`src/col/cluster.c`).

use core::cmp::Ordering;

/// One unit zone interval (`src/col/ffi.h` `SiftClusterZone`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftClusterZone {
    pub order: u64,
    pub lo: f64,
    pub hi: f64,
}

/// Clustering verdict classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterVerdict {
    None,
    Clustered,
    Partial,
    Scattered,
}

/// Pure-Rust clustering summary computed over a slice of `SiftClusterZone`.
#[derive(Clone, Copy, Debug)]
pub struct LeafClusterSummary {
    pub n: i64,
    pub useful_pct: f64,
    pub point: f64,
    pub range: f64,
    pub ideal: f64,
    pub depth: f64,
    pub corr: f64,
    pub has_range: bool,
    pub has_corr: bool,
    pub verdict: ClusterVerdict,
}

#[derive(Clone, Copy)]
struct Probe {
    mid: f64,
    pos: i64,
    rank: f64,
}

fn cmp_f64_c(a: f64, b: f64) -> Ordering {
    if a < b {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

fn count_below(a: &[f64], v: f64, inclusive: bool) -> i64 {
    let mut lo = 0usize;
    let mut hi = a.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let below = if inclusive { a[mid] <= v } else { a[mid] < v };
        if below {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo as i64
}

fn order_correlation(p: &mut [Probe]) -> Option<f64> {
    let n = p.len();
    if n < 2 {
        return None;
    }
    sift_host::sort::sort_by(&mut p[..], &mut |x, y| cmp_f64_c(x.mid, y.mid));
    let mut i = 0usize;
    while i < n {
        let mut j = i;
        while j < n && p[j].mid == p[i].mid {
            j += 1;
        }
        let avg_rank = ((i + j - 1) as f64) / 2.0;
        for slot in &mut p[i..j] {
            slot.rank = avg_rank;
        }
        i = j;
    }
    let mean = ((n - 1) as f64) / 2.0;
    let mut sxy = 0.0f64;
    let mut sxx = 0.0f64;
    let mut syy = 0.0f64;
    for item in p.iter() {
        let x = (item.pos as f64) - mean;
        let y = item.rank - mean;
        sxy += x * y;
        sxx += x * x;
        syy += y * y;
    }
    if syy == 0.0 {
        None
    } else {
        Some(sxy / (sxx * syy).sqrt())
    }
}

/// Computes zone clustering metrics over `zones` (sorted in place by `.order`) plus `nbad` unzoned units.
pub fn compute_leaf_clustering(
    zones: &mut [SiftClusterZone],
    n: i64,
    nbad: i64,
    width: f64,
) -> LeafClusterSummary {
    let mut out = LeafClusterSummary {
        n: 0,
        useful_pct: f64::NAN,
        point: 0.0,
        range: 0.0,
        ideal: 0.0,
        depth: 0.0,
        corr: 0.0,
        has_range: false,
        has_corr: false,
        verdict: ClusterVerdict::None,
    };

    if zones.len() > 1 {
        sift_host::sort::sort_by_key(&mut zones[..], |z| z.order);
    }

    let mut lo = Vec::with_capacity(zones.len());
    let mut hi = Vec::with_capacity(zones.len());
    let mut pr = Vec::with_capacity(zones.len());
    let mut gmin = f64::INFINITY;
    let mut gmax = f64::NEG_INFINITY;

    for (i, z) in zones.iter().enumerate() {
        lo.push(z.lo);
        hi.push(z.hi);
        pr.push(Probe {
            mid: (z.lo + z.hi) / 2.0,
            pos: i as i64,
            rank: 0.0,
        });
        if z.lo < gmin {
            gmin = z.lo;
        }
        if z.hi > gmax {
            gmax = z.hi;
        }
    }
    let span = gmax - gmin;
    let mut useful = 0i64;
    for i in 0..zones.len() {
        if hi[i] - lo[i] < span {
            useful += 1;
        }
    }
    out.n = n;
    if n + nbad > 0 {
        out.useful_pct = 100.0 * (useful as f64) / ((n + nbad) as f64);
    }
    if !zones.is_empty() {
        let half = width * span / 2.0;
        let mut slo = lo.clone();
        let mut shi = hi.clone();
        sift_host::sort::sort_by(&mut slo[..], &mut |&a, &b| cmp_f64_c(a, b));
        sift_host::sort::sort_by(&mut shi[..], &mut |&a, &b| cmp_f64_c(a, b));

        let mut point = 0.0f64;
        let mut range = 0.0f64;
        let mut depth = 0.0f64;
        for i in 0..zones.len() {
            point +=
                (count_below(&slo, pr[i].mid, true) - count_below(&shi, pr[i].mid, false)) as f64;
            range += (count_below(&slo, pr[i].mid + half, true)
                - count_below(&shi, pr[i].mid - half, false)) as f64;
            let d = (count_below(&slo, lo[i], true) - count_below(&shi, lo[i], false)) as f64;
            if d > depth {
                depth = d;
            }
        }
        let nf = n as f64;
        let nbadf = nbad as f64;
        point = point / nf + nbadf;
        range = range / nf + nbadf;
        let share = point / (nf + nbadf);
        out.has_range = true;
        out.depth = ((depth as i64) + nbad) as f64;
        out.point = point;
        out.range = range;
        out.ideal = nf.min(1.0 + width * nf) + nbadf;
        if let Some(corr) = order_correlation(&mut pr) {
            out.has_corr = true;
            out.corr = corr;
        }
        out.verdict = if point <= 2.0 || share <= 0.02 {
            ClusterVerdict::Clustered
        } else if share <= 0.25 {
            ClusterVerdict::Partial
        } else {
            ClusterVerdict::Scattered
        };
    }
    out
}
