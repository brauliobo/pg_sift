//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/sets.c` (193 LOC).
//!
//! Thin FFI boundary backed by `#![forbid(unsafe_code)]` `sift_agg_group::filter`
//! (`find_covering_fold_set`, `find_smallest_parent_set`, `map_set_key_positions`).

use core::ffi::{c_int, c_void};
use core::slice;

use sift_agg_group::filter::{
    find_covering_fold_set, find_smallest_parent_set, map_set_key_positions,
};

use crate::agg::exec::abi::vec::{CSiftAggSlot64, SIFT_HT_MIN_SLOTS};

use crate::agg::exec::abi::agg::{CAggSet, CSiftAggCall, CSiftAggGroup, CSiftAggSpec};
use crate::agg::exec::{
    common::{agg_col_class, ht_bytes},
    consts::{
        SAGG_AVG, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR,
        SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    },
};

#[inline]
const fn fold_agg_ok(call: &CSiftAggCall) -> bool {
    let cls = agg_col_class(call.arg.typid, call.arg.scale);
    match call.kind {
        SAGG_COUNT_STAR | SAGG_COUNT | SAGG_GROUPING => true,
        SAGG_SUM | SAGG_AVG => cls == SAGG_C_I32 || cls == SAGG_C_I64,
        SAGG_MIN | SAGG_MAX => {
            cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64 || cls == SAGG_C_TEXT
        }
        _ => false,
    }
}

/// Returns the index of the grouping set that covers every other set when every aggregate
/// is safely rollup-summable, or `-1` otherwise (`sift_agg_spec_fold_set`).
///
/// # Safety
/// `spec_raw` must be a valid `SiftAggSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_fold_set(spec_raw: *const c_void) -> c_int {
    // SAFETY: caller guarantees `spec_raw` points to a valid `SiftAggSpec` with valid arrays.
    let (aggs, masks, nsets, topk) = unsafe {
        let spec = &*spec_raw.cast::<CSiftAggSpec>();
        let aggs = if spec.naggs <= 0 || spec.agg.is_null() {
            &[]
        } else {
            slice::from_raw_parts(spec.agg, spec.naggs as usize)
        };
        let masks = if spec.nsets <= 0 || spec.set_mask.is_null() {
            &[]
        } else {
            slice::from_raw_parts(spec.set_mask, spec.nsets as usize)
        };
        (aggs, masks, spec.nsets, spec.topk)
    };
    if nsets < 2 || topk > 0 || !aggs.iter().all(fold_agg_ok) {
        return -1;
    }
    find_covering_fold_set(masks).map_or(-1, |s| s as c_int)
}

/// Decides whether `group_sets_settle` should fold via spilled partitions and computes
/// the per-target spill limit (`sift_rs_group_sets_plan`).
///
/// # Safety
/// `g_raw` and `limit_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_sets_plan(
    g_raw: *const c_void,
    limit_out: *mut u64,
) -> bool {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup` and `g.set[g.fold]` is valid.
    let (g, fine) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (g, &*g.set.add(g.fold as usize))
    };
    let nsets = g.nsets as u64;
    let fine_ht = &fine.ht;
    let budget = g.budget;
    let tx_cap = g.tx.cap;
    let stride = u64::from(g.stride);

    let use_parts = g.dist_put.is_null()
        && (!fine.spill.is_null()
            || (!g.fold_off
                && fine.nk > 0
                && fine_ht.count > 0
                && ht_bytes(fine_ht) + tx_cap > budget / nsets));
    if use_parts {
        let min_table = 2
            * u64::from(SIFT_HT_MIN_SLOTS)
            * (core::mem::size_of::<CSiftAggSlot64>() as u64 + 1 + stride);
        let div = if g.own_recs { 1 } else { nsets - 1 };
        let limit = min_table.max(budget / 4 / div);
        // SAFETY: `limit_out` is writable.
        unsafe { *limit_out = limit };
    }
    use_parts
}

/// Finds the smallest already-settled parent set covering all keys of set `t`
/// (`sift_rs_group_sets_parent`).
///
/// # Safety
/// `g_raw` and `done` (`g->nsets` entries) must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_sets_parent(
    g_raw: *const c_void,
    t: c_int,
    done: *const bool,
) -> c_int {
    // SAFETY: caller guarantees `g_raw`, `g.set[..nsets]`, and `done[..nsets]` are valid.
    let (sets, done_s) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        let nsets = g.nsets as usize;
        (
            slice::from_raw_parts(g.set, nsets),
            slice::from_raw_parts(done, nsets),
        )
    };
    let t_mask = sets[t as usize].mask;
    let nsets = sets.len();
    let mut masks = [0u32; 64];
    let mut groups = [0u32; 64];
    let best = if nsets <= 64 {
        for (i, s) in sets.iter().enumerate() {
            masks[i] = s.mask;
            groups[i] = if s.nk == 0 { 1 } else { s.ht.count };
        }
        find_smallest_parent_set(t_mask, &masks[..nsets], &groups[..nsets], done_s)
    } else {
        let mv: Vec<u32> = sets.iter().map(|s| s.mask).collect();
        let gv: Vec<u32> = sets
            .iter()
            .map(|s| if s.nk == 0 { 1 } else { s.ht.count })
            .collect();
        find_smallest_parent_set(t_mask, &mv, &gv, done_s)
    };
    best.map_or(-1, |idx| idx as c_int)
}

/// Computes key index positions mapping `to->kidx[i]` into `from->kidx` (`sift_rs_group_sets_pos`).
///
/// # Safety
/// `from_raw`, `to_raw`, and `pos_out` (`to->nk` entries) must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_sets_pos(
    from_raw: *const c_void,
    to_raw: *const c_void,
    pos_out: *mut c_int,
) {
    // SAFETY: caller guarantees `from_raw`, `to_raw`, and `pos_out[..to.nk]` are valid.
    let (from, to, out) = unsafe {
        let from = &*from_raw.cast::<CAggSet>();
        let to = &*to_raw.cast::<CAggSet>();
        let out = slice::from_raw_parts_mut(pos_out, to.nk as usize);
        (from, to, out)
    };
    map_set_key_positions(
        &from.kidx[..from.nk as usize],
        &to.kidx[..to.nk as usize],
        out,
    );
}
