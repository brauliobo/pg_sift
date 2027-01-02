use sift_abi::heap::{sift_down, sift_up, sort_heap};

pub(crate) const SIFT_KERN_UB_SLACK: f64 = 1.0 / 4096.0;
pub(crate) const SIFT_KERN_UB_SLACK_TERM: f64 = 1.0 / 1_048_576.0;

/// Per-query BM25 length normalization constants (`SiftBm25`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Bm25Params {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub c0: f32,
    pub c1: f32,
}

impl Bm25Params {
    pub fn new(k1: f32, b: f32, avgdl: f32) -> Self {
        let avg = if avgdl > 0.0 { avgdl } else { 1.0 };
        Self { k1, b, avgdl: avg, c0: k1 * (1.0_f32 - b), c1: (k1 * b) / avg }
    }

    #[inline]
    pub(crate) fn knorm(&self, dl: u16) -> f32 {
        self.c0 + self.c1 * f32::from(dl)
    }
}

/// Blended document frequency across multiple terms of one leaf (`leaf_blended_df`).
pub fn leaf_blended_df(ndocs: f64, ldf: &[f64]) -> f64 {
    if ldf.len() == 1 {
        return ldf[0];
    }
    if ndocs <= 0.0 || ldf.is_empty() {
        return 0.0;
    }
    let (mut max_df, mut none) = (0.0_f64, 0.0_f64);
    for &d in ldf {
        if d >= ndocs {
            return ndocs;
        }
        if d > max_df {
            max_df = d;
        }
        none += (1.0 - d / ndocs).ln();
    }
    let df = ndocs * (1.0 - none.exp());
    df.max(max_df).min(ndocs)
}

/// Exact BM25 IDF (`sift_kern_idf`).
#[inline]
pub fn bm25_idf(ndocs: f64, df: f64) -> f32 {
    (1.0_f64 + (ndocs - df + 0.5) / (df + 0.5)).ln() as f32
}

/// Exact BM25 term weight (`sift_kern_term_weight`).
#[inline]
pub fn bm25_term_weight(boost: f32, idf: f32, k1: f32) -> f32 {
    (boost * idf) * (k1 + 1.0_f32)
}

/// Exact single-(doc, term) BM25 contribution (`sift_kern_bm25`).
#[inline]
pub(crate) fn bm25_score(w: f32, tf: u8, knorm: f32) -> f32 {
    let tf_f = f32::from(tf);
    w * (tf_f / (tf_f + knorm))
}

/// Conservative upper-bound weight scaling (`sift_kern_ub_weight`).
#[inline]
pub fn ub_weight(w: f32, avgdl_now: f64, avgdl_ref: f64, nterms: usize) -> f32 {
    let c = if avgdl_ref > 0.0 { (avgdl_now / avgdl_ref).max(1.0) } else { 1.0 };
    let slack = SIFT_KERN_UB_SLACK.max((nterms as f64) * SIFT_KERN_UB_SLACK_TERM);
    let d = f64::from(w) * c / 255.0 * (1.0 + slack);
    let f = d as f32;
    if f64::from(f) < d { f.next_up() } else { f }
}

/// Galloping binary search for first index `>= start` in sorted `v` with `v[idx] >= want`
/// (`pos_gallop` in `bm25/phrase.c`).
pub(crate) fn pos_gallop(v: &[u32], start: usize, want: u32) -> usize {
    let n = v.len();
    if start >= n || v[start] >= want {
        return start;
    }
    let mut lo = start;
    let mut step = 1usize;
    while lo + step < n && v[lo + step] < want {
        lo += step;
        step <<= 1;
    }
    let mut hi = (lo + step).min(n);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if v[mid] < want {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo + 1
}

/// Quantized 8-bit BM25 upper bound for `(tf, dl)` under `params` (`sift_kern_bound_u8`).
#[inline]
#[must_use]
pub fn bound_u8(params: &Bm25Params, tf: u32, dl: u32) -> u8 {
    let k1 = f64::from(params.k1);
    let b = f64::from(params.b);
    let avgdl = f64::from(params.avgdl);
    let k = k1 * (1.0 - b + b * f64::from(dl) / avgdl);
    let t = f64::from(tf);
    let q = (255.0 * t / (t + k)).ceil();
    if q < 1.0 {
        1
    } else if q > 255.0 {
        255
    } else {
        q as u8
    }
}

/// Encodes raw `tf` values into `(l1, nib, esc)` streams, updating `(rank, nib_pos, esc_pos)`.
pub fn tf_encode_slice(
    l1: &mut [u8],
    nib: &mut [u8],
    esc: &mut [u8],
    rank: &mut u32,
    nib_pos: &mut u32,
    esc_pos: &mut u32,
    tf: &[u8],
) {
    let mut i = 0usize;
    let n = tf.len();
    while i != n {
        let v = tf[i];
        if v <= 1 {
            let run = tf[i..n].iter().take_while(|&&x| x <= 1).count();
            i += run;
            *rank += run as u32;
            continue;
        }
        let r = *rank as usize;
        l1[r >> 3] |= 1u8 << (r & 7);
        let q = (u32::from(v) - 2).min(15);
        let nb = *nib_pos as usize;
        nib[nb >> 1] |= (q as u8) << ((nb & 1) * 4);
        *nib_pos += 1;
        if q == 15 {
            let e = *esc_pos as usize;
            esc[e] = v - 17;
            *esc_pos += 1;
        }
        i += 1;
        *rank += 1;
    }
}

/// Pushes `entry` into an in-place min-heap slice `hits` of capacity `k`.
pub fn topk_push_by<T: Copy>(hits: &mut [T], n: &mut usize, k: usize, entry: T, better: impl Fn(&T, &T) -> bool) {
    if *n == k {
        hits[0] = entry;
        sift_down(&mut hits[..k], 0, |a, b| better(b, a));
        return;
    }
    hits[*n] = entry;
    *n += 1;
    sift_up(&mut hits[..*n], |a, b| better(b, a));
}

/// Heapsorts `hits` in place into best-first order according to `better`.
pub fn topk_sort_by<T: Copy>(hits: &mut [T], better: impl Fn(&T, &T) -> bool) {
    sort_heap(hits, |a, b| better(b, a));
}
