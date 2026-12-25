//! Pure BM25 planner cost estimation, INCLUDE attribute operator mapping,
//! and merge-range byte sizing (`src/bm25/planner/{path,attr}.c`, `src/bm25/merge/ranges.c`).

use sift_abi::hash::fmix64;
/// Dictionary pages read per single-term lookup (root hit, DICTIDX, DICT block).
pub const DICT_PAGES_PER_TERM: f64 = 2.0;
/// Front-coded bytes per range-expanded dictionary term.
pub const DICT_BYTES_PER_TERM: f64 = 24.0;
/// Estimated encoded bytes per posting (codec blob + tf sidecar).
pub const BYTES_PER_POSTING: f64 = 1.0;
/// Fraction of `cpu_operator_cost` per decoded posting.
pub const POSTING_CPU_FRACTION: f64 = 1.0 / 16.0;

/// Output of [`compute_bm25_index_work`].
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Bm25IndexWork {
    pub pages: f64,
    pub dict_cost: f64,
    pub total_cost: f64,
}

/// Computes BM25 index pages, dictionary lookup cost, and total scan cost from an estimate.
#[must_use]
pub fn compute_bm25_index_work(
    terms: f64,
    range_terms: f64,
    postings: f64,
    random_cost: f64,
    seq_cost: f64,
    cpu_operator_cost: f64,
    blcksz: f64,
) -> Bm25IndexWork {
    let lookup_pages = (terms - range_terms) * DICT_PAGES_PER_TERM;
    let range_pages = (range_terms * DICT_BYTES_PER_TERM / blcksz).ceil();
    let pages = lookup_pages + range_pages + (postings * BYTES_PER_POSTING / blcksz).ceil();
    let dict_cost = lookup_pages * random_cost + range_pages * seq_cost;
    let total_cost = dict_cost
        + (pages - lookup_pages - range_pages) * seq_cost
        + postings * cpu_operator_cost * POSTING_CPU_FRACTION;
    Bm25IndexWork {
        pages,
        dict_cost,
        total_cost,
    }
}

/// BM25 INCLUDE-column attribute test operators (`SIFT_AT_*` in `src/bm25/attr.h`).
pub const SIFT_AT_EQ: i32 = 0;
pub const SIFT_AT_NE: i32 = 1;
pub const SIFT_AT_LT: i32 = 2;
pub const SIFT_AT_LE: i32 = 3;
pub const SIFT_AT_GT: i32 = 4;
pub const SIFT_AT_GE: i32 = 5;

/// Commutes a binary comparison operator (`a op b` -> `b op' a`).
#[inline]
#[must_use]
pub const fn attr_commute_op(op: i32) -> i32 {
    match op {
        SIFT_AT_LT => SIFT_AT_GT,
        SIFT_AT_LE => SIFT_AT_GE,
        SIFT_AT_GT => SIFT_AT_LT,
        SIFT_AT_GE => SIFT_AT_LE,
        _ => op,
    }
}

/// Maps a PostgreSQL btree strategy number (`1..=5`) to a `SIFT_AT_*` operator (or `-1`).
#[inline]
#[must_use]
pub const fn attr_op_from_btree_strat(strat: i32) -> i32 {
    match strat {
        1 => SIFT_AT_LT,
        2 => SIFT_AT_LE,
        3 => SIFT_AT_EQ,
        4 => SIFT_AT_GE,
        5 => SIFT_AT_GT,
        _ => -1,
    }
}

/// Heap position span `[lo, hi]` as fractions of the heap (`pushdown.c:HeapSpan`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PushdownSpan {
    pub lo: f64,
    pub hi: f64,
}

/// Intersects two heap spans (`pushdown.c:span_intersect`).
#[inline]
#[must_use]
pub fn span_intersect(a: PushdownSpan, b: PushdownSpan) -> PushdownSpan {
    let lo = a.lo.max(b.lo);
    let hi = a.hi.min(b.hi).max(lo);
    PushdownSpan { lo, hi }
}

/// Unions two heap spans (`pushdown.c:span_union`).
#[inline]
#[must_use]
pub fn span_union(a: PushdownSpan, b: PushdownSpan) -> PushdownSpan {
    PushdownSpan {
        lo: a.lo.min(b.lo),
        hi: a.hi.max(b.hi),
    }
}

/// Mixes a column span with the whole heap according to physical correlation `rho`.
#[inline]
#[must_use]
pub fn span_correlate(mut span: PushdownSpan, rho: f64) -> PushdownSpan {
    if rho < 0.0 {
        span = PushdownSpan {
            lo: 1.0 - span.hi,
            hi: 1.0 - span.lo,
        };
    }
    let r2 = rho * rho;
    PushdownSpan {
        lo: r2 * span.lo,
        hi: 1.0 - r2 * (1.0 - span.hi),
    }
}

/// Computes `btree_descent_cost` (`pushdown.c`).
#[inline]
#[must_use]
pub fn btree_descent_cost(tuples: f64, tree_height: i32, cpu_operator_cost: f64) -> f64 {
    let lg = (tuples.max(2.0).ln() / core::f64::consts::LN_2).ceil();
    (lg + f64::from(tree_height.max(0) + 1) * 50.0) * cpu_operator_cost
}

/// Computes `saop_descents` (`pushdown.c`).
#[inline]
#[must_use]
pub fn saop_descents(index_pages: f64, range: f64, scans: f64) -> f64 {
    let leaves = index_pages.max(1.0) * range;
    (leaves * (1.0 - (-scans / leaves.max(1.0)).exp())).max(1.0)
}

/// Computes `saop_saving` adjustment for an index path (`pushdown.c`).
#[inline]
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn saop_saving_cost(
    indextotalcost: f64,
    mut total: f64,
    pages: f64,
    descents: f64,
    descent_cost: f64,
    random_page_cost: f64,
    seq_page_cost: f64,
) -> f64 {
    total -= pages * (random_page_cost - seq_page_cost);
    total += (descents - 1.0) * descent_cost - (pages - descents).max(0.0) * seq_page_cost;
    (indextotalcost - total).max(0.0)
}

/// Computes final `(sel, cost, start, span)` for `sift_filter_estimate` (`pushdown.c`).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn filter_estimate_finish(
    tuples: f64,
    rel_tuples: f64,
    rel_pages: f64,
    mut pages: f64,
    index_cost: f64,
    correlation: f64,
    maxentries: f64,
    filter_entry_cost: f64,
    span: PushdownSpan,
    bitmap_sel: f64,
) -> (f64, f64, f64, f64) {
    let minpages = ((tuples / rel_tuples.max(1.0) * rel_pages).ceil()).min(pages);
    pages = minpages + (1.0 - correlation * correlation) * (pages - minpages);
    let lossy = if pages > maxentries {
        1.0 - maxentries / pages
    } else {
        0.0
    };
    let mut sel = (tuples / rel_tuples.max(1.0)).min(1.0);
    sel += ((pages / rel_pages.max(1.0)).min(1.0) - sel) * lossy;
    let cost = index_cost + (tuples + pages.min(maxentries)) * filter_entry_cost;
    let start = span.lo;
    let span_w = (span.hi - span.lo).max(bitmap_sel);
    (sel, cost, start, span_w)
}

/// Probes and inserts `v` into open-addressed `set`/`slots` (`cscan/exec.c:read_semi`).
/// Returns `0` = already present or inserted, `1` = needs grow (`nset == cap`), `2` = overflow (`nset >= max_set`).
pub fn semi_set_insert(
    set: &mut [i64],
    nset: &mut usize,
    max_set: usize,
    slots: &mut [u32],
    mask: u32,
    v: i64,
) -> i32 {
    let mut h = (fmix64(v as u64) as u32) & mask;
    while slots[h as usize] != 0 && set[(slots[h as usize] - 1) as usize] != v {
        h = (h + 1) & mask;
    }
    if slots[h as usize] != 0 {
        return 0;
    }
    if *nset >= max_set {
        return 2;
    }
    if *nset == set.len() {
        return 1;
    }
    set[*nset] = v;
    *nset += 1;
    slots[h as usize] = *nset as u32;
    0
}

/// Rehashes `set[..nset]` into zeroed `slots[..=mask]` and inserts `v` (`cscan/exec.c:read_semi`).
pub fn semi_set_rehash_insert(
    set: &mut [i64],
    nset: &mut usize,
    slots: &mut [u32],
    mask: u32,
    v: i64,
) {
    for (j, &val) in set[..*nset].iter().enumerate() {
        let mut s = (fmix64(val as u64) as u32) & mask;
        while slots[s as usize] != 0 {
            s = (s + 1) & mask;
        }
        slots[s as usize] = (j + 1) as u32;
    }
    let mut h = (fmix64(v as u64) as u32) & mask;
    while slots[h as usize] != 0 {
        h = (h + 1) & mask;
    }
    set[*nset] = v;
    *nset += 1;
    slots[h as usize] = *nset as u32;
}

/// Sorts `set[..nset]` ascending (`cscan/exec.c:read_semi`).
pub fn semi_set_sort(set: &mut [i64]) {
    set.sort_unstable();
}

/// Computes `avg_dl` for fallback scoring (`score_fallback.c`).
#[inline]
#[must_use]
pub fn fb_avg_dl(sum: u64, ndocs: u64) -> f32 {
    if sum > 0 {
        ((sum as f64) / (ndocs as f64)) as f32
    } else {
        1.0_f32
    }
}

/// Computes BM25 leaf weights for a fallback clause (`score_fallback.c:weigh_clause`).
pub fn fb_weigh_leaves(ndocs: u64, k1: f32, boosts: &[f32], dfs: &[u64], weights_out: &mut [f32]) {
    let n = ndocs as f64;
    for i in 0..boosts.len() {
        let idf = crate::rank::bm25_idf(n, dfs[i] as f64);
        weights_out[i] = crate::rank::bm25_term_weight(boosts[i], idf, k1);
    }
}
