//! Safe Format 2 scan helpers: Top-N bound exclusion, sparse active-row extraction,
//! dead-mask subtraction, time-stride pruning, zone equality selectivity,
//! sparse-part prefetch page coalescing, and manifest partition binary search
//! (`src/col/f2/scan/{scan,sparse_part}.c`).

use core::cmp::Ordering;

use crate::wire::SIFT_BOUND_BYTES;

/// Point-read row cap matching `SIFT_POINT_ROWS_MAX`.
pub const SCAN_POINT_ROWS_MAX: usize = 2048;

/// Rows per time stride (`SIFT_TSTRIDE_ROWS`).
pub const SCAN_TSTRIDE_ROWS: usize = 256;

/// Zone flags matching `src/col/granule/granule.h`.
pub const ZONE_FLAG_NONE: u32 = 1 << 0;
pub const ZONE_FLAG_FLOAT: u32 = 1 << 1;
pub const ZONE_FLAG_HAS_NAN: u32 = 1 << 2;
pub const ZONE_FLAG_PROMO: u32 = 1 << 3;

/// Maps an IEEE 754 `f64` to an `i64` in PostgreSQL sort order:
/// `-Infinity < finite numbers < +Infinity < NaN`, with `-0.0 == +0.0`.
#[inline]
pub fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let norm = if d == 0.0 { 0.0 } else { d };
    let s = norm.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

/// Extracts ordered `(lo, hi)` `i64` bounds from raw zone fields, or `None`
/// if the zone is absent or promoted.
#[inline]
pub fn zone_ordered_range(min_bits: u64, max_bits: u64, flags: u32) -> Option<(i64, i64)> {
    if (flags & (ZONE_FLAG_NONE | ZONE_FLAG_PROMO)) != 0 {
        return None;
    }
    if (flags & ZONE_FLAG_FLOAT) != 0 {
        let lo = f64_order_i64(f64::from_bits(min_bits));
        let hi = if (flags & ZONE_FLAG_HAS_NAN) != 0 {
            i64::MAX
        } else {
            f64_order_i64(f64::from_bits(max_bits))
        };
        return Some((lo, hi));
    }
    Some((min_bits as i64, max_bits as i64))
}

/// Top-N bound parameters matching `SiftF2Bound`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TopNBound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

/// Returns `true` when no row in a granule with zone `(min_bits, max_bits, nnull, flags)`
/// can beat `bound` (matching `sift_f2_bound_excludes`).
#[inline]
pub fn bound_excludes(
    bound: &TopNBound,
    min_bits: u64,
    max_bits: u64,
    nnull: u32,
    flags: u32,
    exceptions: bool,
) -> bool {
    if !bound.active || exceptions {
        return false;
    }
    let Some((lo, hi)) = zone_ordered_range(min_bits, max_bits, flags) else {
        return false;
    };
    if bound.nulls_first && nnull > 0 {
        return false;
    }
    if bound.worst_null {
        return bound.nulls_first;
    }
    if bound.ties {
        if bound.desc {
            hi < bound.value
        } else {
            lo > bound.value
        }
    } else if bound.desc {
        hi <= bound.value
    } else {
        lo >= bound.value
    }
}

/// Initializes an active granule bitmask from either an explicit sparse candidate
/// row list or all `[0, nrows)` rows.
pub fn active_bitmap_init(cand: Option<&[u16]>, nrows: usize, active: &mut [u64]) {
    let nwords = nrows.div_ceil(64).min(active.len());
    for w in active.iter_mut().take(nwords) {
        *w = 0;
    }
    if let Some(rows) = cand {
        for &r in rows {
            let idx = (r as usize) >> 6;
            if idx < active.len() {
                active[idx] |= 1u64 << (r & 63);
            }
        }
    } else {
        let full = (nrows / 64).min(active.len());
        for w in active.iter_mut().take(full) {
            *w = u64::MAX;
        }
        let rem = nrows & 63;
        if rem != 0 && full < active.len() {
            active[full] = (1u64 << rem) - 1;
        }
    }
}

/// Clears dead bits from `active` and returns the total surviving popcount.
#[inline]
pub fn subtract_dead_mask(active: &mut [u64], dead: &[u64], nwords: usize) -> u32 {
    let len = nwords.min(active.len()).min(dead.len());
    let mut alive = 0u32;
    for w in 0..len {
        active[w] &= !dead[w];
        alive += active[w].count_ones();
    }
    alive
}

/// Extracts sparse active row indices into `out` when `live` is sparse enough
/// for point decoding (`live > 0 && live * 4 < n && live <= SCAN_POINT_ROWS_MAX`).
/// Returns the number of extracted row indices, or `0` when full decode is better.
pub fn active_rows_sparse(active: &[u64], live: u32, n: usize, out: &mut [u16]) -> usize {
    if live == 0 || (live as usize) * 4 >= n || (live as usize) > SCAN_POINT_ROWS_MAX {
        return 0;
    }
    let nwords = n.div_ceil(64).min(active.len());
    let mut m = 0usize;
    for (w, &word) in active.iter().take(nwords).enumerate() {
        let base = w * 64;
        let valid_bits = if base + 64 <= n {
            word
        } else {
            let rem = n - base;
            word & ((1u64 << rem) - 1)
        };
        let mut bits = valid_bits;
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            if m < out.len() {
                out[m] = (base + tz) as u16;
                m += 1;
            }
            bits &= bits - 1;
        }
    }
    m
}

/// Computes equality selectivity upper bound over a column's integer zones
/// (`eq_pass` in `src/col/f2/scan/scan.c`).
pub fn eq_pass_selectivity(zones: &[(i64, i64, u32)]) -> f64 {
    if zones.is_empty() {
        return 1.0;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for &(zmin, zmax, flags) in zones {
        if (flags & ZONE_FLAG_NONE) != 0 {
            return 1.0;
        }
        if zmin < lo {
            lo = zmin;
        }
        if zmax > hi {
            hi = zmax;
        }
    }
    let span = (hi as u64).wrapping_sub(lo as u64) as f64 + 1.0;
    (1.0 / span).max(1e-5)
}

/// Prunes `SCAN_TSTRIDE_ROWS`-row blocks in `active` whose `[tmin, tmax]` does
/// not overlap `[lo, hi]`. Returns the number of pruned strides that had at least
/// one active row.
pub fn time_stride_prune(strides: &[(i64, i64)], lo: i64, hi: i64, active: &mut [u64]) -> u64 {
    const WORDS_PER_STRIDE: usize = SCAN_TSTRIDE_ROWS / 64;
    let mut pruned = 0u64;
    for (i, &(tmin, tmax)) in strides.iter().enumerate() {
        let meets = tmin <= tmax && lo <= tmax && hi >= tmin;
        if !meets {
            let base = i * WORDS_PER_STRIDE;
            if base + WORDS_PER_STRIDE <= active.len() {
                let any = active[base..base + WORDS_PER_STRIDE]
                    .iter()
                    .any(|&w| w != 0);
                if any {
                    pruned += 1;
                }
                for w in &mut active[base..base + WORDS_PER_STRIDE] {
                    *w = 0;
                }
            }
        }
    }
    pruned
}

/// Coalesces ascending page ranges `(first, last)` (inclusive) into `out`,
/// bridging gaps of at most `max_gap` pages (`sparse_prefetch_granules`).
pub fn coalesce_prefetch_pages(ranges: &[(u64, u64)], max_gap: u64, out: &mut [u64]) -> usize {
    let mut np = 0usize;
    let cap = out.len();
    for &(first, last) in ranges {
        if last < first {
            continue;
        }
        let mut p = first;
        while p <= last && np < cap {
            if np > 0 && p <= out[np - 1] {
                p += 1;
                continue;
            }
            if np > 0 && p <= out[np - 1].saturating_add(max_gap) {
                while out[np - 1] < p && np < cap {
                    let next = out[np - 1] + 1;
                    out[np] = next;
                    np += 1;
                }
            } else {
                out[np] = p;
                np += 1;
            }
            p += 1;
        }
        if np >= cap {
            break;
        }
    }
    np
}

/// Binary search over sorted `skip_gens` (`part_skipped`).
#[inline]
pub fn part_skipped_bsearch(skip_gens: &[u64], part_gen: u64) -> bool {
    skip_gens.binary_search(&part_gen).is_ok()
}

/// Returns `true` when partition `[lo, hi)` overlaps query `[qlo, qhi)`.
/// An all-zero `hi` or `qhi` represents `+infinity`.
#[inline]
pub fn bound_overlaps(
    lo: &[u8; SIFT_BOUND_BYTES],
    hi: &[u8; SIFT_BOUND_BYTES],
    qlo: Option<&[u8; SIFT_BOUND_BYTES]>,
    qhi: Option<&[u8; SIFT_BOUND_BYTES]>,
) -> bool {
    let below_qhi = match qhi {
        None => true,
        Some(qh) => qh.iter().all(|&b| b == 0) || lo.cmp(qh) == Ordering::Less,
    };
    let above_qlo = match qlo {
        None => true,
        Some(ql) => hi.iter().all(|&b| b == 0) || hi.cmp(ql) == Ordering::Greater,
    };
    below_qhi && above_qlo
}

/// Binary searches for the first partition whose `[key_lo, key_hi)` overlaps `[lo, +inf)`
/// (`sift_f2_first_reaching`).
pub fn first_reaching_partition<'a, F>(
    npartitions: usize,
    lo: Option<&[u8; SIFT_BOUND_BYTES]>,
    get_bounds: F,
) -> usize
where
    F: Fn(usize) -> (&'a [u8; SIFT_BOUND_BYTES], &'a [u8; SIFT_BOUND_BYTES]),
{
    let mut a = 0usize;
    let mut b = npartitions;
    while a < b {
        let mid = a + ((b - a) >> 1);
        let (plo, phi) = get_bounds(mid);
        if bound_overlaps(plo, phi, lo, None) {
            b = mid;
        } else {
            a = mid + 1;
        }
    }
    a
}

/// Binary searches for the last partition at or after `from` whose `[key_lo, key_hi)`
/// overlaps `(-inf, hi)` (`sift_f2_last_overlapping`).
pub fn last_overlapping_partition<'a, F>(
    npartitions: usize,
    from: usize,
    hi: Option<&[u8; SIFT_BOUND_BYTES]>,
    get_bounds: F,
) -> i32
where
    F: Fn(usize) -> (&'a [u8; SIFT_BOUND_BYTES], &'a [u8; SIFT_BOUND_BYTES]),
{
    let mut a = from.min(npartitions);
    let mut b = npartitions;
    while a < b {
        let mid = a + ((b - a) >> 1);
        let (plo, phi) = get_bounds(mid);
        if bound_overlaps(plo, phi, None, hi) {
            a = mid + 1;
        } else {
            b = mid;
        }
    }
    (a as i32) - 1
}

/// Returns `true` when every predicate in `decided` is already decided.
#[inline]
pub fn all_preds_decided(decided: &[bool]) -> bool {
    decided.iter().all(|&d| d)
}

/// Checks whether a bitmap-only scan (`count(*)`) can answer the granule directly
/// without decoding any columns (`sift_f2_scan_bitmap_answers`).
#[inline]
pub fn scan_bitmap_answers(
    has_sink: bool,
    nsink_leaves: i32,
    has_bridge: bool,
    tids_unneeded: bool,
    pend_hit: bool,
    few: bool,
    decided: &[bool],
) -> bool {
    if !has_sink || nsink_leaves > 0 || has_bridge || !tids_unneeded || pend_hit || few {
        return false;
    }
    all_preds_decided(decided)
}

/// Checks whether any heap-ref entry in an L0 slab passes the TID range and bridge filters
/// (`slab_href_wanted`).
pub fn slab_href_any_wanted(
    tids: &[u64],
    blks: &[u32],
    tid_range: bool,
    tid_lo: u64,
    tid_hi: u64,
    mut bridge_allows: impl FnMut(u64) -> bool,
) -> bool {
    if tids.is_empty() || (tid_range && tid_lo >= tid_hi) {
        return false;
    }
    let lo_blk = (tid_lo >> 16) as u32;
    let hi_blk = ((tid_hi.saturating_sub(1)) >> 16) as u32;
    for (&tid, &blk) in tids.iter().zip(blks.iter()) {
        if tid_range && (blk < lo_blk || blk > hi_blk) {
            continue;
        }
        if !bridge_allows(tid) {
            continue;
        }
        return true;
    }
    false
}

/// Scans one L0 slab batch page for any batch overlapping the query key bounds
/// (`slab_batch_chain_wanted`). Returns `true` if any batch overlaps or is compact/corrupt.
#[allow(clippy::too_many_arguments)]
pub fn slab_batch_page_has_overlap(
    page_data: &[u8],
    used: usize,
    nbatches: usize,
    hdr_off: usize,
    compact_hdr: usize,
    bytes_off: usize,
    flags_off: usize,
    key_lo_off: usize,
    key_hi_off: usize,
    row_compact_flag: u16,
    mut overlaps: impl FnMut(&[u8; SIFT_BOUND_BYTES], &[u8; SIFT_BOUND_BYTES]) -> bool,
) -> bool {
    let mut off = hdr_off;
    for _ in 0..nbatches {
        if off + compact_hdr > used || off + key_hi_off + SIFT_BOUND_BYTES > page_data.len() {
            return true;
        }
        let b_bytes = u32::from_ne_bytes([
            page_data[off + bytes_off],
            page_data[off + bytes_off + 1],
            page_data[off + bytes_off + 2],
            page_data[off + bytes_off + 3],
        ]) as usize;
        let b_flags =
            u16::from_ne_bytes([page_data[off + flags_off], page_data[off + flags_off + 1]]);
        if (b_bytes & 7) != 0 || off + b_bytes > used || (b_flags & row_compact_flag) != 0 {
            return true;
        }
        let mut klo = [0u8; SIFT_BOUND_BYTES];
        let mut khi = [0u8; SIFT_BOUND_BYTES];
        klo.copy_from_slice(&page_data[off + key_lo_off..off + key_lo_off + SIFT_BOUND_BYTES]);
        khi.copy_from_slice(&page_data[off + key_hi_off..off + key_hi_off + SIFT_BOUND_BYTES]);
        if overlaps(&klo, &khi) {
            return true;
        }
        off += b_bytes;
    }
    false
}

/// Computes effective active mask & live count for deferred leaf loading
/// (`f2_deferred_load_leaves`). Returns `(has_eff, use_keep, nlive)`.
pub fn compute_deferred_active_mask(
    mask: Option<&[u64]>,
    live: Option<&[u64]>,
    maybe: Option<&[u64]>,
    n: usize,
    keep: &mut [u64],
) -> (bool, bool, u32) {
    let nwords = n.div_ceil(64);
    if let Some(m) = mask {
        let mut nlive = 0u32;
        for &w in m.iter().take(nwords) {
            nlive += w.count_ones();
        }
        return (true, false, nlive);
    }
    let Some(lv) = live else {
        return (false, false, 0);
    };
    if let Some(mb) = maybe {
        let mut nlive = 0u32;
        for w in 0..nwords.min(keep.len()).min(lv.len()).min(mb.len()) {
            let v = lv[w] | mb[w];
            keep[w] = v;
            nlive += v.count_ones();
        }
        (true, true, nlive)
    } else {
        let mut nlive = 0u32;
        for &w in lv.iter().take(nwords) {
            nlive += w.count_ones();
        }
        (true, false, nlive)
    }
}

/// Collects chunk IDs (`leaf + 1`) for leaves that are neither decoded nor loaded yet.
pub fn collect_unloaded_leaf_chunks(
    leaves: &[i32],
    already_decoded: impl Fn(usize) -> bool,
    loaded: &[bool],
) -> Vec<i32> {
    let mut chunks = Vec::with_capacity(leaves.len());
    for &leaf in leaves {
        if leaf >= 0 {
            let lu = leaf as usize;
            if !already_decoded(lu) && lu + 1 < loaded.len() && !loaded[lu + 1] {
                chunks.push(leaf + 1);
            }
        }
    }
    chunks
}

/// Evaluates residual row verdicts (`V_NO=0`, `V_YES=1`, `V_MAYBE=2`) over `active`,
/// populating `sink_live`, `sink_maybe`, and `res_active`. Returns `(res_n, has_maybe)`.
pub fn split_residual_verdicts(
    active: &[u64],
    nwords: usize,
    mut verdict_at: impl FnMut(usize) -> u8,
    sink_live: &mut [u64],
    sink_maybe: &mut [u64],
    res_active: &mut [u64],
) -> (u32, bool) {
    let mut res_n = 0u32;
    let mut has_maybe = false;
    for w in 0..nwords.min(active.len()) {
        let mut bits = active[w];
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            let r = w * 64 + tz;
            let v = verdict_at(r);
            if v != 0 {
                let bit = 1u64 << tz;
                if v == 1 {
                    sink_live[w] |= bit;
                } else {
                    sink_maybe[w] |= bit;
                    has_maybe = true;
                }
                res_active[w] |= bit;
                res_n += 1;
            }
            bits &= bits - 1;
        }
    }
    (res_n, has_maybe)
}

/// Clears pending-deleted rows from `res_active`, `sink_live`, and optional `sink_maybe`.
pub fn filter_pdel_from_masks(
    res_active: &mut [u64],
    sink_live: &mut [u64],
    mut sink_maybe: Option<&mut [u64]>,
    tids: &[u64],
    nwords: usize,
    mut is_pdel: impl FnMut(u64) -> bool,
) {
    for w in 0..nwords.min(res_active.len()) {
        let mut bits = res_active[w];
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            let r = w * 64 + tz;
            if r < tids.len() && is_pdel(tids[r]) {
                let clr = !(1u64 << tz);
                sink_live[w] &= clr;
                if let Some(ref mut sm) = sink_maybe {
                    sm[w] &= clr;
                }
                res_active[w] &= clr;
            }
            bits &= bits - 1;
        }
    }
}

/// Clears pending-deleted rows in-place from a single `sink_live` bitmap.
pub fn filter_pdel_live_only(
    sink_live: &mut [u64],
    tids: &[u64],
    nwords: usize,
    mut is_pdel: impl FnMut(u64) -> bool,
) {
    for w in 0..nwords.min(sink_live.len()) {
        let mut bits = sink_live[w];
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            let r = w * 64 + tz;
            if r < tids.len() && is_pdel(tids[r]) {
                sink_live[w] &= !(1u64 << tz);
            }
            bits &= bits - 1;
        }
    }
}

/// Copies `active & ~dead` (or `active` when `dead` is `None`) into `live_out`.
pub fn apply_dead_to_live(
    active: &[u64],
    dead: Option<&[u64]>,
    nwords: usize,
    live_out: &mut [u64],
) {
    let nw = nwords.min(active.len()).min(live_out.len());
    match dead {
        Some(dl) => {
            for w in 0..nw.min(dl.len()) {
                live_out[w] = active[w] & !dl[w];
            }
        }
        None => live_out[..nw].copy_from_slice(&active[..nw]),
    }
}

/// Collects unloaded predicate chunk IDs (`load_pred_chunks`).
pub fn collect_pred_chunks(
    pred_cols: &[i32],
    pred_nleaves: &[i32],
    decided: &[bool],
    loaded: &[bool],
) -> Vec<i32> {
    let mut chunks = Vec::new();
    for k in 0..pred_cols.len().min(pred_nleaves.len()).min(decided.len()) {
        if decided[k] {
            continue;
        }
        let c0 = pred_cols[k];
        let c1 = c0 + pred_nleaves[k];
        for c in c0..c1 {
            if c >= 0 && (c as usize) + 1 < loaded.len() && !loaded[(c as usize) + 1] {
                chunks.push(c + 1);
            }
        }
    }
    chunks
}

/// Collects unloaded payload chunk IDs (`load_payload_chunks`).
pub fn collect_payload_chunks(
    need_tids: bool,
    has_sink: bool,
    ret_leaves: &[i32],
    sink_leaves: &[i32],
    loaded: &[bool],
) -> Vec<i32> {
    let mut chunks = Vec::new();
    if need_tids && !loaded.is_empty() && !loaded[0] {
        chunks.push(0);
    }
    if !has_sink {
        for &leaf in ret_leaves {
            if leaf >= 0 && (leaf as usize) + 1 < loaded.len() && !loaded[(leaf as usize) + 1] {
                chunks.push(leaf + 1);
            }
        }
    }
    for &leaf in sink_leaves {
        if leaf >= 0 && (leaf as usize) + 1 < loaded.len() && !loaded[(leaf as usize) + 1] {
            chunks.push(leaf + 1);
        }
    }
    chunks
}

/// Marks which columns have variant exceptions (`sift_f2_part_cfilt`).
pub fn build_col_has_exc(exc_cols: &[i32], ncols: usize) -> Vec<bool> {
    let mut out = vec![false; ncols];
    for &c in exc_cols {
        if c >= 0 && (c as usize) < ncols {
            out[c as usize] = true;
        }
    }
    out
}

/// Groups contiguous point-candidate granule IDs in `[lo, hi)` into half-open spans
/// (`scan_span`).
pub fn expand_point_cand_spans(
    lo: u32,
    hi: u32,
    mut next_cand: impl FnMut(u32) -> u32,
) -> Vec<(u32, u32)> {
    let mut spans = Vec::new();
    let mut g = next_cand(lo);
    while g < hi {
        let mut end = g + 1;
        while end < hi && next_cand(end) == end {
            end += 1;
        }
        spans.push((g, end));
        g = next_cand(end);
    }
    spans
}

/// Computes `keyp[r]` booleans from rowbuf `isnull` and optional `tag` slices (`scan_slab`).
pub fn build_keyp_from_rowbuf(isnull: &[bool], tags: Option<&[u8]>, out: &mut [bool]) {
    let n = isnull.len().min(out.len());
    for i in 0..n {
        let tg = tags.map_or(0, |t| t[i]);
        out[i] = sift_granule::key_row_present(isnull[i], tg);
    }
}

/// Computes initial adaptive-filter prior `(pass_prior, cpu_ns_row)` for one predicate
/// (`price_filter`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn price_filter_prior(
    has_dict: bool,
    dict_matches: u32,
    dict_maybe: u32,
    dict_n: u32,
    is_int_eq: bool,
    cur_pass: f64,
    cur_cpu: f64,
    eq_sel: f64,
) -> (f64, f64) {
    if has_dict {
        let denom = dict_n.max(1) as f64;
        ((dict_matches + dict_maybe) as f64 / denom, 0.25)
    } else if is_int_eq {
        (cur_pass.min(eq_sel), cur_cpu)
    } else {
        (cur_pass, cur_cpu)
    }
}

/// Returns predicate evaluation order for sparse-part pruning: cheap non-string
/// predicates first, then string predicates.
pub fn sparse_pred_eval_order(npreds: usize, pred_is_str: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut order = Vec::with_capacity(npreds);
    for pass in 0..2 {
        let want_cheap = pass == 0;
        for k in 0..npreds {
            if (!pred_is_str(k)) == want_cheap {
                order.push(k);
            }
        }
    }
    order
}

/// Applies row verdicts (`0=NO, 1=YES, 2=MAYBE`) for `rows[..]` into
/// `sink_live`, `sink_maybe`, and `res_active`. Returns `(surviving_count, has_maybe)`.
pub fn apply_residual_verdicts(
    rows: &[u16],
    verdicts: &[u8],
    nwords: usize,
    sink_live: &mut [u64],
    sink_maybe: &mut [u64],
    res_active: &mut [u64],
) -> (u32, bool) {
    let nw = nwords
        .min(sink_live.len())
        .min(sink_maybe.len())
        .min(res_active.len());
    let mut res_n = 0u32;
    let mut has_maybe = false;
    for (&r_u16, &v) in rows.iter().zip(verdicts.iter()) {
        if v == 0 {
            continue;
        }
        let r = r_u16 as usize;
        let w = r >> 6;
        let bit = 1u64 << (r & 63);
        if w < nw {
            if v == 1 {
                sink_live[w] |= bit;
            } else {
                sink_maybe[w] |= bit;
                has_maybe = true;
            }
            res_active[w] |= bit;
            res_n += 1;
        }
    }
    (res_n, has_maybe)
}

/// Extracts set row indices from `mask` (optionally filtering pending deletes
/// via `is_pdel` and recording exact-vs-maybe flags from `live_mask`).
pub fn extract_mask_rows(
    mask: &[u64],
    live_mask: Option<&[u64]>,
    tids: &[u64],
    nrows: usize,
    mut is_pdel: impl FnMut(u64) -> bool,
    out_rows: &mut [u16],
    mut out_yes: Option<&mut [bool]>,
) -> usize {
    let nw = nrows.div_ceil(64).min(mask.len());
    let mut cnt = 0usize;
    for (w, &word) in mask.iter().take(nw).enumerate() {
        let mut bits = word;
        while bits != 0 && cnt < out_rows.len() {
            let tz = bits.trailing_zeros() as usize;
            let r = w * 64 + tz;
            if r < nrows {
                let skip = r < tids.len() && is_pdel(tids[r]);
                if !skip {
                    out_rows[cnt] = r as u16;
                    if let Some(ref mut dy) = out_yes
                        && cnt < dy.len()
                    {
                        dy[cnt] =
                            live_mask.is_none_or(|lm| w < lm.len() && ((lm[w] >> tz) & 1) != 0);
                    }
                    cnt += 1;
                }
            }
            bits &= bits - 1;
        }
    }
    cnt
}

/// Filters `n` L0 slab rows by optional bridge bitmask `bmask` and pending-delete
/// predicate `is_pdel`, writing surviving row indices into `out_rows`.
pub fn filter_slab_live_rows(
    tids: &[u64],
    bmask: Option<&[u64]>,
    mut is_pdel: impl FnMut(u64) -> bool,
    out_rows: &mut [i32],
) -> usize {
    let mut cnt = 0usize;
    for (r, &tid) in tids.iter().enumerate() {
        if cnt >= out_rows.len() {
            break;
        }
        if is_pdel(tid) {
            continue;
        }
        if let Some(bm) = bmask {
            let w = r >> 6;
            if w >= bm.len() || ((bm[w] >> (r & 63)) & 1) == 0 {
                continue;
            }
        }
        out_rows[cnt] = r as i32;
        cnt += 1;
    }
    cnt
}

/// Intersects an optional external row mask into `active[..nwords]` in place.
#[inline]
pub fn intersect_row_mask(active: &mut [u64], mask: Option<&[u64]>, nrows: usize) {
    if let Some(m) = mask {
        let nw = nrows.div_ceil(64).min(active.len()).min(m.len());
        for w in 0..nw {
            active[w] &= m[w];
        }
        let rem = nrows & 63;
        if rem != 0 && nw > 0 {
            active[nw - 1] &= (1u64 << rem) - 1;
        }
    }
}

/// Returns `true` when `active[..nwords]` has at most `limit` set bits (`sift_f2_scan_few_rows`).
#[inline]
pub fn active_popcount_le(active: &[u64], nrows: usize, limit: u32) -> bool {
    let nw = nrows.div_ceil(64).min(active.len());
    let mut sum = 0u32;
    for &w in active.iter().take(nw) {
        sum += w.count_ones();
        if sum > limit {
            return false;
        }
    }
    true
}

/// Returns `true` when every row bit in `mask[..nrows]` is zero (`sift_scan_mask_empty`).
#[inline]
pub fn mask_is_empty(mask: &[u64], nrows: usize) -> bool {
    let nw = nrows.div_ceil(64).min(mask.len());
    for (i, &w) in mask.iter().take(nw).enumerate() {
        let v = if i + 1 == nw && (nrows & 63) != 0 {
            w & ((1u64 << (nrows & 63)) - 1)
        } else {
            w
        };
        if v != 0 {
            return false;
        }
    }
    true
}
