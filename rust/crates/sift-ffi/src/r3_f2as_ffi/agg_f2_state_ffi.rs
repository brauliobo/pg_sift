//! Thin `ffi_guard`-wrapped C-ABI shims for `src/col/f2/agg/{topn,card,scan_filter}.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::{agg_topn, card_fold}`.

use core::ptr;

use sift_f2_agg::agg_topn::{
    TopNDevPart, TopNPartOrd, clause_groups_all_true, drop_worse_than_theta_null, find_dev_part,
    live_rows_collect, part_ord_key, sort_dev_parts, sort_dev_row_order, sort_part_ord,
    topn_frontier_pages,
};
use sift_f2_agg::card_fold::{
    StratifiedPartPick, card_view_alloc_size, choose_stratified_parts, scale_card_leaf_counts,
};

use crate::guard::{opt_slice, opt_slice_mut};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsTopNDevPartC {
    pub part_gen: u64,
    pub slot: u32,
    pub idx: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsTopNPartOrdC {
    pub best_val: i64,
    pub idx: u32,
    pub null_prio: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsStratifiedPartPickC {
    pub part_seq: u32,
    pub parts_in_stratum: u32,
    pub rows: u64,
    pub min_granules: u64,
}

/// # Safety
/// Output pointers must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_frontier_pages(
    cap: u32,
    source_page_parts: u32,
    part_page_out: *mut u32,
    partition_page_out: *mut u32,
    granules_out: *mut u32,
) {
    let (pp, partp, g) = topn_frontier_pages(cap, source_page_parts);
    // SAFETY: writes non-null out pointers.
    unsafe {
        if !part_page_out.is_null() {
            *part_page_out = pp;
        }
        if !partition_page_out.is_null() {
            *partition_page_out = partp;
        }
        if !granules_out.is_null() {
            *granules_out = g;
        }
    }
}

/// # Safety
/// `parts` must cover `n` writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_sort_dev_parts(parts: *mut F2RsTopNDevPartC, n: i32) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `parts` covers `n` writable entries.
        let sl = unsafe { opt_slice_mut(parts, n.max(0) as usize) };
        let mut tmp: Vec<TopNDevPart> = sl
            .iter()
            .map(|p| TopNDevPart {
                gen_id: p.part_gen,
                slot: p.slot,
                idx: p.idx,
            })
            .collect();
        sort_dev_parts(&mut tmp);
        for (dst, src) in sl.iter_mut().zip(tmp.iter()) {
            *dst = F2RsTopNDevPartC {
                part_gen: src.gen_id,
                slot: src.slot,
                idx: src.idx,
            };
        }
        Ok(())
    });
}

/// # Safety
/// `parts` must cover `n` sorted entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_find_dev_part(
    parts: *const F2RsTopNDevPartC,
    n: i32,
    gen_id: u64,
) -> i32 {
    let mut out = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `parts` covers `n` entries.
        let sl = unsafe { opt_slice(parts, n.max(0) as usize) };
        let tmp: Vec<TopNDevPart> = sl
            .iter()
            .map(|p| TopNDevPart {
                gen_id: p.part_gen,
                slot: p.slot,
                idx: p.idx,
            })
            .collect();
        out = find_dev_part(&tmp, gen_id).map_or(-1, |i| i as i32);
        Ok(())
    });
    out
}

/// # Safety
/// `part_gens`, `granules`, and `order_out` must cover `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_sort_dev_row_order(
    part_gens: *const u64,
    granules: *const u32,
    n: u32,
    order_out: *mut u32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = n as usize;
        // SAFETY: caller guarantees valid slices of length `nu`.
        let (pg, gr, ord) = unsafe {
            (
                opt_slice(part_gens, nu),
                opt_slice(granules, nu),
                opt_slice_mut(order_out, nu),
            )
        };
        sort_dev_row_order(pg, gr, ord);
        Ok(())
    });
}

/// # Safety
/// Out pointers must be writable when non-null.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_part_ord_key(
    known: bool,
    all_null: bool,
    has_null: bool,
    min_v: i64,
    max_v: i64,
    desc: bool,
    nulls_first: bool,
    best_val_out: *mut i64,
    null_prio_out: *mut u8,
) {
    let (bv, np) = part_ord_key(known, all_null, has_null, min_v, max_v, desc, nulls_first);
    // SAFETY: writes non-null out pointers.
    unsafe {
        if !best_val_out.is_null() {
            *best_val_out = bv;
        }
        if !null_prio_out.is_null() {
            *null_prio_out = np;
        }
    }
}

/// # Safety
/// `entries` must cover `n` writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_sort_part_ord(
    entries: *mut F2RsTopNPartOrdC,
    n: u32,
    desc: bool,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `entries` covers `n` writable entries.
        let sl = unsafe { opt_slice_mut(entries, n as usize) };
        let mut tmp: Vec<TopNPartOrd> = sl
            .iter()
            .map(|e| TopNPartOrd {
                best_val: e.best_val,
                idx: e.idx,
                null_prio: e.null_prio,
            })
            .collect();
        sort_part_ord(&mut tmp, desc);
        for (dst, src) in sl.iter_mut().zip(tmp.iter()) {
            *dst = F2RsTopNPartOrdC {
                best_val: src.best_val,
                idx: src.idx,
                null_prio: src.null_prio,
            };
        }
        Ok(())
    });
}

/// # Safety
/// `cand` covers `ceil(n/64)` words; `isnull` covers `n` bools.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_drop_theta_null(
    cand: *mut u64,
    isnull: *const bool,
    n: i32,
    nulls_first: bool,
    strict: bool,
) -> u32 {
    let mut pruned = 0u32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = n.max(0) as usize;
        // SAFETY: caller guarantees valid slices.
        let (cw, nl) = unsafe { (opt_slice_mut(cand, nu.div_ceil(64)), opt_slice(isnull, nu)) };
        pruned = drop_worse_than_theta_null(cw, nl, nu, nulls_first, strict);
        Ok(())
    });
    pruned
}

/// # Safety
/// `live` covers `ceil(n/64)` words; `rows_out`, if non-null, covers `point_rows_max` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_topn_live_rows_collect(
    live: *const u64,
    n: i32,
    rows_out: *mut u16,
    point_rows_max: u32,
) -> u32 {
    let mut nlive = 0u32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = n.max(0) as usize;
        let prm = point_rows_max as usize;
        // SAFETY: caller guarantees valid slices.
        let live_sl = unsafe { opt_slice(live, nu.div_ceil(64)) };
        let rows_opt = if rows_out.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `rows_out` covers `prm` writable entries.
            Some(unsafe { opt_slice_mut(rows_out, prm) })
        };
        nlive = live_rows_collect(live_sl, nu, rows_opt, prm);
        Ok(())
    });
    nlive
}

/// # Safety
/// `groups` and `ok` cover `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_agg_clause_groups_all_true(
    groups: *const i32,
    ok: *const bool,
    n: i32,
) -> bool {
    let mut res = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = n.max(0) as usize;
        // SAFETY: caller guarantees valid slices.
        let (gs, os) = unsafe { (opt_slice(groups, nu), opt_slice(ok, nu)) };
        res = clause_groups_all_true(gs, os);
        Ok(())
    });
    res
}

/// # Safety
/// `part_nrows` covers `total` entries; `out` covers `max_samples` writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_card_choose_parts(
    part_nrows: *const u64,
    total: u32,
    max_samples: i32,
    granule_rows: u64,
    out: *mut F2RsStratifiedPartPickC,
) -> i32 {
    let mut n = 0i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let ms = max_samples.max(0) as usize;
        // SAFETY: caller guarantees valid slices.
        let (pn, o) = unsafe {
            (
                opt_slice(part_nrows, total as usize),
                opt_slice_mut(out, ms),
            )
        };
        let mut tmp = vec![StratifiedPartPick::default(); ms];
        let picked = choose_stratified_parts(pn, ms, granule_rows, &mut tmp);
        for i in 0..picked.min(o.len()) {
            o[i] = F2RsStratifiedPartPickC {
                part_seq: tmp[i].part_seq,
                parts_in_stratum: tmp[i].parts_in_stratum,
                rows: tmp[i].rows,
                min_granules: tmp[i].min_granules,
            };
        }
        n = picked as i32;
        Ok(())
    });
    n
}

/// # Safety
/// Out pointers must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_card_scale_leaf(
    all_parts: bool,
    total_rows: u64,
    sample_rows: f64,
    null_rows: f64,
    key_rows: f64,
    null_out: *mut u64,
    key_out: *mut u64,
) {
    let (sn, sk) = scale_card_leaf_counts(all_parts, total_rows, sample_rows, null_rows, key_rows);
    // SAFETY: writes non-null out pointers.
    unsafe {
        if !null_out.is_null() {
            *null_out = sn;
        }
        if !key_out.is_null() {
            *key_out = sk;
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_card_view_size(
    ncols: u32,
    nparts: u32,
    nsample: u32,
    view_sz: usize,
    colstat_sz: usize,
    part_sz: usize,
    sample_sz: usize,
    ptr_sz: usize,
) -> usize {
    card_view_alloc_size(
        ncols, nparts, nsample, view_sz, colstat_sz, part_sz, sample_sz, ptr_sz,
    )
}
