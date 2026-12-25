//! BM25 scoring kernels, `TopK` min-heap, phrase position matching, and Block-Max WAND
//! best-first top-k search across segments.
//!
//! Matches `src/bm25/kernels/kernels.c`, `src/bm25/phrase.c`, `src/bm25/bounds.c`,
//! `src/bm25/rank/{rank.c,search.c}`, and `src/bm25/eval/eval.c` with exact IEEE-754
//! float32 arithmetic (zero FMA contraction).

pub mod search;

pub use search::{SearchStats, count_matches, search_topk};

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::SIFT_MAX_DL;
use crate::bitmap::SiftTid;

pub const SIFT_KERN_UB_SLACK: f64 = 1.0 / 4096.0;
pub const SIFT_KERN_UB_SLACK_TERM: f64 = 1.0 / 1_048_576.0;

/// Per-query BM25 length normalization constants (`SiftBm25`).
#[derive(Copy, Clone, Debug, PartialEq)]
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
        Self {
            k1,
            b,
            avgdl: avg,
            c0: k1 * (1.0_f32 - b),
            c1: (k1 * b) / avg,
        }
    }

    #[inline]
    pub fn knorm(&self, dl: u16) -> f32 {
        self.c0 + self.c1 * f32::from(dl)
    }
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
pub fn bm25_score(w: f32, tf: u8, knorm: f32) -> f32 {
    let tf_f = f32::from(tf);
    w * (tf_f / (tf_f + knorm))
}

/// Conservative upper-bound weight scaling (`sift_kern_ub_weight`).
#[inline]
pub fn ub_weight(w: f32, avgdl_now: f64, avgdl_ref: f64, nterms: usize) -> f32 {
    let c = if avgdl_ref > 0.0 {
        (avgdl_now / avgdl_ref).max(1.0)
    } else {
        1.0
    };
    let slack = SIFT_KERN_UB_SLACK.max((nterms as f64) * SIFT_KERN_UB_SLACK_TERM);
    let d = f64::from(w) * c / 255.0 * (1.0 + slack);
    let f = d as f32;
    if f64::from(f) < d { f.next_up() } else { f }
}

/// Ranked search hit (`SiftHit`): descending score, ties broken by ascending `key`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub key: SiftTid,
    pub score: f32,
}

impl SearchHit {
    #[inline]
    pub fn is_better_than(&self, other: &Self) -> bool {
        self.score > other.score || (self.score == other.score && self.key < other.key)
    }
}

#[derive(Copy, Clone, Debug)]
struct MinHeapHit(SearchHit);

impl PartialEq for MinHeapHit {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key && self.0.score.to_bits() == other.0.score.to_bits()
    }
}
impl Eq for MinHeapHit {}

impl PartialOrd for MinHeapHit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MinHeapHit {
    fn cmp(&self, other: &Self) -> Ordering {
        // Worst hit at the top of BinaryHeap (max-heap inverted -> min-heap by quality).
        if self.0.is_better_than(&other.0) {
            Ordering::Less
        } else if other.0.is_better_than(&self.0) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }
}

/// Top-k min-heap matching `SiftTopK` (`sift_kern_topk_*`).
#[derive(Clone, Debug)]
pub struct TopK {
    k: usize,
    heap: BinaryHeap<MinHeapHit>,
    floor: f32,
}

impl TopK {
    pub fn new(k: usize) -> Self {
        Self {
            k,
            heap: BinaryHeap::with_capacity(k.min(1024)),
            floor: f32::NEG_INFINITY,
        }
    }

    pub fn set_floor(&mut self, floor: f32) {
        self.floor = floor;
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// Current pruning threshold (`sift_kern_topk_theta`): scores strictly greater than
    /// `theta` may still enter top-k.
    pub fn theta(&self) -> f32 {
        if self.k == 0 {
            return f32::INFINITY;
        }
        if self.heap.len() < self.k {
            self.floor
        } else {
            let worst = self.heap.peek().map_or(f32::NEG_INFINITY, |h| h.0.score);
            self.floor.max(worst.next_down())
        }
    }

    /// True if `(score, key)` would be admitted into top-k.
    pub fn admits(&self, score: f32, key: SiftTid) -> bool {
        if self.k == 0 {
            return false;
        }
        if self.heap.len() < self.k {
            return score > self.floor;
        }
        self.heap
            .peek()
            .is_none_or(|worst| SearchHit { key, score }.is_better_than(&worst.0))
    }

    pub fn push(&mut self, score: f32, key: SiftTid) {
        if self.k == 0 || !self.admits(score, key) {
            return;
        }
        if self.heap.len() == self.k {
            let _ = self.heap.pop();
        }
        self.heap.push(MinHeapHit(SearchHit { key, score }));
    }

    /// Consumes the heap and returns hits sorted best-first (score desc, key asc).
    pub fn into_sorted(self) -> Vec<SearchHit> {
        let mut v: Vec<SearchHit> = self.heap.into_iter().map(|h| h.0).collect();
        v.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
        v
    }
}

/// Galloping binary search for first index `>= start` in sorted `v` with `v[idx] >= want`
/// (`pos_gallop` in `bm25/phrase.c`).
pub fn pos_gallop(v: &[u32], start: usize, want: u32) -> usize {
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

/// Checks whether sorted per-term position lists satisfy phrase offsets `offs`
/// (`phrase_match` in `bm25/phrase.c`).
pub fn phrase_match_positions(lists: &[&[u32]], offs: &[u32]) -> bool {
    if lists.is_empty() || lists.len() != offs.len() {
        return false;
    }
    if lists.iter().any(|l| l.is_empty()) {
        return false;
    }
    if lists.len() == 1 {
        return true;
    }
    if lists.len() == 2 {
        let (pa, oa, pb, ob) = if lists[0].len() <= lists[1].len() {
            (lists[0], offs[0], lists[1], offs[1])
        } else {
            (lists[1], offs[1], lists[0], offs[0])
        };
        let mut j = 0usize;
        for &p in pa {
            if p < oa {
                continue;
            }
            let want = p - oa + ob;
            j = pos_gallop(pb, j, want);
            if j >= pb.len() {
                return false;
            }
            if pb[j] == want {
                return true;
            }
        }
        return false;
    }
    let mut drive = 0usize;
    for i in 1..lists.len() {
        if lists[i].len() < lists[drive].len() {
            drive = i;
        }
    }
    let d_off = offs[drive];
    let mut starts: Vec<u32> = lists[drive]
        .iter()
        .filter_map(|&p| p.checked_sub(d_off))
        .collect();
    if starts.is_empty() {
        return false;
    }
    for (i, &list) in lists.iter().enumerate() {
        if i == drive {
            continue;
        }
        let o = offs[i];
        let mut j = 0usize;
        let mut next_starts = Vec::new();
        for &st in &starts {
            let want = st.saturating_add(o);
            j = pos_gallop(list, j, want);
            if j >= list.len() {
                break;
            }
            if list[j] == want {
                next_starts.push(st);
            }
        }
        starts = next_starts;
        if starts.is_empty() {
            return false;
        }
    }
    true
}

/// Helper clamping document length to `SIFT_MAX_DL`.
#[inline]
pub const fn clamp_dl(dl: usize) -> u16 {
    if dl > SIFT_MAX_DL as usize {
        SIFT_MAX_DL
    } else {
        dl as u16
    }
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
    while i < n {
        let v = tf[i];
        if v <= 1 {
            let mut run = 1usize;
            while i + run < n && tf[i + run] <= 1 {
                run += 1;
            }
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

/// Restores min-heap invariant on `hits` starting at index `i` (worst hit at root).
pub fn topk_sift_down_by<T: Copy>(hits: &mut [T], mut i: usize, better: impl Fn(&T, &T) -> bool) {
    let n = hits.len();
    if i >= n {
        return;
    }
    let x = hits[i];
    let top = i;
    loop {
        let mut c = 2 * i + 1;
        if c >= n {
            break;
        }
        if c + 1 < n && better(&hits[c], &hits[c + 1]) {
            c += 1;
        }
        hits[i] = hits[c];
        i = c;
    }
    while i > top {
        let p = (i - 1) / 2;
        if !better(&hits[p], &x) {
            break;
        }
        hits[i] = hits[p];
        i = p;
    }
    hits[i] = x;
}

/// Pushes `entry` into an in-place min-heap slice `hits` of capacity `k`.
pub fn topk_push_by<T: Copy>(
    hits: &mut [T],
    n: &mut usize,
    k: usize,
    entry: T,
    better: impl Fn(&T, &T) -> bool,
) {
    if *n == k {
        hits[0] = entry;
        topk_sift_down_by(&mut hits[..k], 0, better);
        return;
    }
    let mut i = *n;
    *n += 1;
    while i > 0 {
        let p = (i - 1) / 2;
        if !better(&hits[p], &entry) {
            break;
        }
        hits[i] = hits[p];
        i = p;
    }
    hits[i] = entry;
}

/// Heapsorts `hits` in place into best-first order according to `better`.
pub fn topk_sort_by<T: Copy>(hits: &mut [T], better: impl Fn(&T, &T) -> bool) {
    let mut i = hits.len();
    while i > 1 {
        i -= 1;
        hits.swap(0, i);
        topk_sift_down_by(&mut hits[..i], 0, &better);
    }
}
