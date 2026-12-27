use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::{CSiftAggSlot64, SIFT_HT_MIN_SLOTS};
use crate::common::{agg_col_class, ht_bytes};
use crate::consts::{
    SAGG_AVG, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use core::ffi::{c_int, c_void};
use core::slice;
use sift_agg_group::filter::{
    find_covering_fold_set, find_smallest_parent_set, map_set_key_positions,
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
pub unsafe fn sift_agg_spec_fold_set(spec_raw: *const c_void) -> c_int {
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
pub unsafe extern "C" fn sift_rs_group_sets_plan(
    g_raw: *const c_void,
    limit_out: *mut u64,
) -> bool {
    unsafe {
        let (g, fine) = {
            let g = &*g_raw.cast::<CSiftAggGroup>();
            (g, &*g.set.add(g.fold as usize))
        };
        let (nsets, fine_ht) = (g.nsets as u64, &fine.ht);
        let (budget, tx_cap, stride) = (g.budget, g.tx.cap, u64::from(g.stride));
        let use_parts = g.dist_put.is_none()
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
            *limit_out = limit;
        }
        use_parts
    }
}
pub unsafe extern "C" fn sift_rs_group_sets_parent(
    g_raw: *const c_void,
    t: c_int,
    done: *const bool,
) -> c_int {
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
pub unsafe extern "C" fn sift_rs_group_sets_pos(
    from_raw: *const c_void,
    to_raw: *const c_void,
    pos_out: *mut c_int,
) {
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
