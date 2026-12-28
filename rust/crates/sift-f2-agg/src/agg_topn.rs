//! Safe Rust algorithms for Format 2 Top-N tournament execution (`src/col/f2/agg/topn.c`):
//! - Frontier paging budget (`topn_frontier_pages`)
//! - Device part & row sorting/lookup (`sort_dev_parts`, `find_dev_part`, `sort_dev_row_order`)
//! - Partition expansion part ordering (`sort_part_ord`)
//! - Ordered-i64 <-> f64 decoding (`f64_from_order_i64`)
//! - Theta null pruning & null-mask override (`drop_worse_than_theta_null`, `apply_theta_nulls`)
//! - Sparse live-row extraction (`live_rows_collect`).

use sift_simd::agg::{CmpOp, cmp_f64, cmp_i64};
use sift_vec::{VEC_LEN, VEC_WORDS};

/// Computes `(part_page, partition_page, granules)` from frontier token cap (`topn.c:top_seed`).
#[inline]
pub const fn topn_frontier_pages(cap: u32, source_page_parts: u32) -> (u32, u32, u32) {
    let part_page = if cap / 4 < source_page_parts {
        cap / 4
    } else {
        source_page_parts
    };
    let raw_pp = cap.saturating_sub(1) / 4;
    let partition_page = if raw_pp > 1 { raw_pp } else { 1 };
    let granules = cap
        .saturating_sub(partition_page)
        .saturating_sub(part_page)
        .saturating_sub(1);
    (part_page, partition_page, granules)
}

/// Device-scanned part descriptor (`topn.c:DevPart`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TopNDevPart {
    pub gen_id: u64,
    pub slot: u32,
    pub idx: u32,
}

/// Sorts device parts by ascending `gen_id`.
#[inline]
pub fn sort_dev_parts(parts: &mut [TopNDevPart]) {
    sift_host::sort::sort_unstable_by_key(&mut parts[..], |p| p.gen_id);
}

/// Binary-searches sorted `parts` for `gen_id`.
#[inline]
pub fn find_dev_part(parts: &[TopNDevPart], gen_id: u64) -> Option<usize> {
    parts.binary_search_by_key(&gen_id, |p| p.gen_id).ok()
}

/// Fills `order_out[0..n]` with indices sorted by `(part_gens[i], granules[i])`.
pub fn sort_dev_row_order(part_gens: &[u64], granules: &[u32], order_out: &mut [u32]) {
    let n = part_gens.len().min(granules.len()).min(order_out.len());
    for (i, slot) in order_out.iter_mut().take(n).enumerate() {
        *slot = i as u32;
    }
    sift_host::sort::sort_by(&mut order_out[..n], &mut |&a, &b| {
        let ai = a as usize;
        let bi = b as usize;
        part_gens[ai]
            .cmp(&part_gens[bi])
            .then_with(|| granules[ai].cmp(&granules[bi]))
    });
}

/// Part ordering entry for `expand_partition` (`topn.c:PartOrd`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TopNPartOrd {
    pub best_val: i64,
    pub idx: u32,
    pub null_prio: u8,
}

/// Computes `(best_val, null_prio)` for a part's leading bound (`topn.c:expand_partition`).
#[inline]
pub const fn part_ord_key(
    known: bool,
    all_null: bool,
    has_null: bool,
    min_v: i64,
    max_v: i64,
    desc: bool,
    nulls_first: bool,
) -> (i64, u8) {
    let mut best_val = if desc { i64::MAX } else { i64::MIN };
    let null_prio = if !known {
        if nulls_first { 2 } else { 1 }
    } else if all_null {
        if nulls_first { 2 } else { 0 }
    } else {
        best_val = if desc { max_v } else { min_v };
        if has_null && nulls_first { 2 } else { 1 }
    };
    (best_val, null_prio)
}

/// Sorts `entries` in tournament expansion priority order (`topn.c:part_ord_cmp`).
pub fn sort_part_ord(entries: &mut [TopNPartOrd], desc: bool) {
    sift_host::sort::sort_by(&mut entries[..], &mut |x, y| {
        if x.null_prio != y.null_prio {
            return y.null_prio.cmp(&x.null_prio);
        }
        if x.null_prio == 1 && x.best_val != y.best_val {
            return if desc {
                y.best_val.cmp(&x.best_val)
            } else {
                x.best_val.cmp(&y.best_val)
            };
        }
        x.idx.cmp(&y.idx)
    });
}

/// Inverse of `sift_f64_order_i64` (`topn.c:f64_from_order_i64`).
#[inline]
pub const fn f64_from_order_i64(th: i64) -> f64 {
    if th == i64::MAX {
        return f64::NAN;
    }
    let bits = if th < 0 {
        (th ^ i64::MAX) as u64
    } else {
        th as u64
    };
    f64::from_bits(bits)
}

/// Prunes candidate rows in `cand` when tournament theta is NULL (`topn.c:drop_worse_than_theta`).
/// Returns the number of rows pruned.
pub fn drop_worse_than_theta_null(
    cand: &mut [u64],
    isnull: &[bool],
    n: usize,
    nulls_first: bool,
    strict: bool,
) -> u32 {
    let mut pruned = 0u32;
    let limit = n.min(isnull.len());
    for (r, &is_null) in isnull.iter().take(limit).enumerate() {
        let w = r >> 6;
        if w >= cand.len() {
            break;
        }
        let bit = 1u64 << (r & 63);
        if (cand[w] & bit) == 0 {
            continue;
        }
        let drop = if nulls_first {
            !is_null || strict
        } else {
            is_null && strict
        };
        if drop {
            cand[w] &= !bit;
            pruned += 1;
        }
    }
    pruned
}

/// Applies `nulls_first` overrides to SIMD comparison bitmap `keep` for rows where `isnull[j]` is true.
pub fn apply_theta_null_overrides(keep: &mut [u64], isnull: &[bool], nulls_first: bool) {
    let Some(first) = isnull.iter().position(|&b| b) else {
        return;
    };
    for (j, &is_null) in isnull.iter().enumerate().skip(first) {
        if is_null {
            let w = j >> 6;
            if w >= keep.len() {
                break;
            }
            let bit = 1u64 << (j & 63);
            if nulls_first {
                keep[w] |= bit;
            } else {
                keep[w] &= !bit;
            }
        }
    }
}

/// Counts live bits in `live[0..ceil(n/64)]` and, if sparse (`nlive * 4 < n && nlive <= point_rows_max`),
/// writes matching row ordinals into `rows_out`. Returns `nlive`.
pub fn live_rows_collect(
    live: &[u64],
    n: usize,
    mut rows_out: Option<&mut [u16]>,
    point_rows_max: usize,
) -> u32 {
    let words = n.div_ceil(64).min(live.len());
    let nlive: u32 = live[..words].iter().map(|&w| w.count_ones()).sum();
    if let Some(ref mut out) = rows_out
        && nlive > 0
        && (nlive as usize) * 4 < n
        && (nlive as usize) <= point_rows_max
    {
        let mut m = 0usize;
        for (w, &word) in live[..words].iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let r = w * 64 + (bits.trailing_zeros() as usize);
                if m < out.len() {
                    out[m] = r as u16;
                    m += 1;
                }
                bits &= bits - 1;
            }
        }
    }
    nlive
}

/// Evaluates whether a FILTER clause's predicate groups are all zone-provable (`scan_filter.c`).
///
/// Group `0` predicates are standalone conjuncts (must each be `true`); groups `1..32` are OR-groups
/// (at least one predicate in each present group must be `true`).
pub fn clause_groups_all_true(groups: &[i32], ok: &[bool]) -> bool {
    let n = groups.len().min(ok.len());
    if n == 0 {
        return false;
    }
    let mut checked_groups = 0u32;
    for p in 0..n {
        let grp = groups[p];
        if grp == 0 {
            if !ok[p] {
                return false;
            }
            continue;
        }
        if !(0..32).contains(&grp) {
            return false;
        }
        if ((checked_groups >> (grp as u32)) & 1) != 0 {
            continue;
        }
        checked_groups |= 1u32 << (grp as u32);
        let any_true = (0..n).any(|q| groups[q] == grp && ok[q]);
        if !any_true {
            return false;
        }
    }
    true
}

/// Shared non-null theta pruning chunk driver (`topn.c:drop_worse_than_theta`).
fn drop_worse_than_theta_chunks(
    cand: &mut [u64],
    isnull: &[bool],
    n: usize,
    nulls_first: bool,
    mut cmp_chunk: impl FnMut(&mut [u64], usize, usize),
) -> u32 {
    let mut pruned = 0u32;
    let mut keep = [0u64; VEC_WORDS];
    let limit = n.min(isnull.len());
    let mut r0 = 0usize;
    while r0 < limit {
        let len = VEC_LEN.min(limit - r0);
        let words = len.div_ceil(64);
        let w0 = r0 >> 6;
        if w0 + words > cand.len() {
            break;
        }
        let before: u32 = cand[w0..w0 + words].iter().map(|&w| w.count_ones()).sum();
        if before != 0 {
            keep[..words].fill(0);
            cmp_chunk(&mut keep[..words], r0, len);
            apply_theta_null_overrides(&mut keep[..words], &isnull[r0..r0 + len], nulls_first);
            let mut after = 0u32;
            for w in 0..words {
                cand[w0 + w] &= keep[w];
                after += cand[w0 + w].count_ones();
            }
            pruned += before - after;
        }
        r0 += VEC_LEN;
    }
    pruned
}

#[derive(Debug)]
pub struct DropWorseThanThetaI64Args<'a0, 'a1, 'a2> {
    pub cand: &'a0 mut [u64],
    pub vals: &'a1 [i64],
    pub isnull: &'a2 [bool],
    pub n: usize,
    pub th: i64,
    pub desc: bool,
    pub nulls_first: bool,
    pub strict: bool,
}
/// Prunes candidate rows in `cand` whose leading `i64` key is worse than non-null `th`.
pub fn drop_worse_than_theta_i64(
    DropWorseThanThetaI64Args {
        cand,
        vals,
        isnull,
        n,
        th,
        desc,
        nulls_first,
        strict,
    }: DropWorseThanThetaI64Args<'_, '_, '_>,
) -> u32 {
    let op = match (desc, strict) {
        (true, true) => CmpOp::Gt,
        (true, false) => CmpOp::Ge,
        (false, true) => CmpOp::Lt,
        (false, false) => CmpOp::Le,
    };
    let limit = n.min(vals.len());
    drop_worse_than_theta_chunks(cand, isnull, limit, nulls_first, |keep, r0, len| {
        cmp_i64(keep, &vals[r0..r0 + len], op, th);
    })
}

#[derive(Debug)]
pub struct DropWorseThanThetaF64Args<'a0, 'a1, 'a2> {
    pub cand: &'a0 mut [u64],
    pub vals: &'a1 [f64],
    pub isnull: &'a2 [bool],
    pub n: usize,
    pub th: i64,
    pub desc: bool,
    pub nulls_first: bool,
    pub strict: bool,
}
/// Prunes candidate rows in `cand` whose leading `f64` key is worse than non-null ordered `th`.
pub fn drop_worse_than_theta_f64(
    DropWorseThanThetaF64Args {
        cand,
        vals,
        isnull,
        n,
        th,
        desc,
        nulls_first,
        strict,
    }: DropWorseThanThetaF64Args<'_, '_, '_>,
) -> u32 {
    let op = match (desc, strict) {
        (true, true) => CmpOp::Gt,
        (true, false) => CmpOp::Ge,
        (false, true) => CmpOp::Lt,
        (false, false) => CmpOp::Le,
    };
    let th_f64 = f64_from_order_i64(th);
    let limit = n.min(vals.len());
    drop_worse_than_theta_chunks(cand, isnull, limit, nulls_first, |keep, r0, len| {
        cmp_f64(keep, &vals[r0..r0 + len], op, th_f64);
    })
}
