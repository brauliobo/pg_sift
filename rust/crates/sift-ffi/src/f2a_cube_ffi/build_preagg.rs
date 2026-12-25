//! Live Rust replacement for `src/col/f2/cube/build_preagg.c`.
//!
//! Whole-part rollup from a covering sibling preagg during scope build/refresh.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    KeyAccC, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH,
    SIFT_SCOPE_PURE_GRANULE, SIFT_SCOPE_RDIMS_CAP, SIFT_SLA_BINS, SIFT_SMETA_CLUSTERED_11,
    SIFT_SMETA_CLUSTERED_PP, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDimC, SiftScopeGranCubeC, SiftScopeGranHeadC,
    SiftScopeMonthTableC, SiftScopePairMapC, SiftScopePreaggCellC, SiftScopeShapeC, SiftScopeZoneC,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_sbld_preagg_call,
    sift_f2a_sbld_preagg_em_add, sift_f2a_sbld_preagg_finish_part, sift_f2a_sbld_preagg_fold_key,
    sift_f2a_sbld_preagg_head, sift_f2a_sbld_preagg_info, sift_f2a_sbld_preagg_key_acc,
    sift_f2a_sbld_preagg_mask_info, sift_f2a_sbld_preagg_mpost_note,
    sift_f2a_sbld_preagg_part_switch, sift_f2a_sbld_preagg_prepare_part,
    sift_f2a_sbld_preagg_ref_append,
};
use crate::f2a_cube_ffi::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_init_inner, sift_rs_f2a_smonth_merge_cube, sift_scube_clear,
    sift_scube_dset_append, sift_scube_free, sift_smonth_clear, sift_smonth_free, sift_smonth_init,
};
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_sday_merge_cube, sift_scope_day_of, sift_sday_clear, sift_sday_free, sift_sday_init,
};
use crate::f2a_cube_ffi::dim::sift_sdim_group_for;
use crate::f2a_cube_ffi::dirty::{mm_test, sift_scube_set_time};
use crate::f2a_cube_ffi::extrema::{ext_merge2, rec_cnt_mut, shape_bin_ord};
use crate::f2a_cube_ffi::heap::sift_topk_invalidate;
use crate::f2a_cube_ffi::pairmap::{spm_next_res, spm_owners_res};
use crate::f2a_cube_ffi::set_err;
use crate::f2a_cube_ffi::topk::sift_rs_f2a_mmap_add;

struct TouchedKey {
    ord: u32,
    months: Vec<i32>,
}

struct PreaggPartCtx {
    b: *mut c_void,
    pm: *const SiftScopePairMapC,
    acc_cx: *mut HostMemCtx,
    gran_cx: *mut HostMemCtx,
    shape: SiftScopeShapeC,
    nrings: u32,
    key_shard_n: u32,
    key_shard_id: u32,
    base_gidx: u32,
    want_em: bool,
    has_time: bool,
    dset_filter_meas: i32,
    has_mask: bool,
    mask_all_lo: u32,
    mask_all_hi: u32,
    mask_off: *const u32,
    mask_gidx: *const u32,
    cell_cube: SiftScopeCubeAccC,
    cell_months: SiftScopeMonthTableC,
    cell_days: SiftScopeDayTableC,
    touched: Vec<TouchedKey>,
    touched_map: HashMap<u32, usize>,
    err: SiftErrBuf,
    status: SiftStatus,
}

#[inline]
fn key_in_shard(shard_n: u32, shard_id: u32, ord: u32) -> bool {
    shard_n <= 1 || (ord % shard_n) == shard_id
}

#[inline]
fn em_in_shard(shard_n: u32, shard_id: u32, member: i64) -> bool {
    shard_n <= 1 || ((member as u64) % u64::from(shard_n)) == u64::from(shard_id)
}

unsafe fn key_takes_part(ctx: &PreaggPartCtx, ord: u32) -> bool {
    if !key_in_shard(ctx.key_shard_n, ctx.key_shard_id, ord) {
        return false;
    }
    if !ctx.has_mask {
        return true;
    }
    if ctx.base_gidx >= ctx.mask_all_lo && ctx.base_gidx < ctx.mask_all_hi {
        return true;
    }
    // SAFETY: `ord < nkeys`.
    let (mut lo, hi) = unsafe {
        (
            *ctx.mask_off.add(ord as usize),
            *ctx.mask_off.add(ord as usize + 1),
        )
    };
    let end = hi;
    let mut hi_b = hi;
    while lo < hi_b {
        let mid = lo + (hi_b - lo) / 2;
        // SAFETY: `mid < total`.
        if unsafe { *ctx.mask_gidx.add(mid as usize) } < ctx.base_gidx {
            lo = mid + 1;
        } else {
            hi_b = mid;
        }
    }
    lo < end && {
        // SAFETY: `lo < end`.
        unsafe { *ctx.mask_gidx.add(lo as usize) == ctx.base_gidx }
    }
}

unsafe fn mask_aligns_part(
    has_mask: bool,
    all_lo: u32,
    all_hi: u32,
    off: *const u32,
    gidx: *const u32,
    nkeys: u32,
    base_gidx: u32,
    ngranules: u32,
) -> bool {
    if !has_mask {
        return true;
    }
    let end_gidx = base_gidx + ngranules;
    if base_gidx >= all_lo && end_gidx <= all_hi {
        return true;
    }
    if all_lo < end_gidx && all_hi > base_gidx {
        return false;
    }
    for ord in 0..(nkeys as usize) {
        // SAFETY: `ord < nkeys`.
        let (mut lo, end) = unsafe { (*off.add(ord), *off.add(ord + 1)) };
        let mut hi = end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            // SAFETY: `mid < end`.
            if unsafe { *gidx.add(mid as usize) } < base_gidx {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == end {
            continue;
        }
        // SAFETY: `lo < end`.
        let v_lo = unsafe { *gidx.add(lo as usize) };
        if v_lo >= end_gidx {
            continue;
        }
        if v_lo != base_gidx || lo + ngranules > end || {
            // SAFETY: `lo + ngranules - 1 < end`.
            unsafe { *gidx.add((lo + ngranules - 1) as usize) != end_gidx - 1 }
        } {
            return false;
        }
    }
    true
}

unsafe fn fill_cell_group(
    sh: &SiftScopeShapeC,
    dim: *mut SiftScopeDimC,
    key: *const i64,
    cell: &SiftScopePreaggCellC,
) {
    // SAFETY: inserts/finds group record.
    let rec = unsafe { sift_sdim_group_for(sh, dim, key) };
    if rec.is_null() {
        return;
    }
    // SAFETY: `dim` is valid.
    let nk = u32::from(unsafe { (*dim).nk });
    // SAFETY: accesses record measures, extrema, and bins.
    let (gm, ge, gb) = unsafe { crate::f2a_cube_ffi::cube::ops::rec_agg_ptrs(sh, rec, nk) };
    // SAFETY: increments group row count.
    unsafe { *rec_cnt_mut(rec, nk) += cell.row_count };
    for m in 0..u32::from(sh.nmeas) {
        let mi = m as usize;
        let la = &cell.leaf[mi];
        let nn = cell.row_count - la.nnull;
        // SAFETY: `mi < sh.nmeas`.
        let gm_m = unsafe { &mut *gm.add(mi) };
        if !ge.is_null() && nn > 0 {
            // SAFETY: `mi < sh.nmeas`.
            let ge_m = unsafe { &mut *ge.add(mi) };
            ext_merge2(
                sh,
                m,
                gm_m.nn > 0,
                true,
                &mut ge_m.min,
                &mut ge_m.max,
                &mut ge_m.min_cnt,
                &mut ge_m.max_cnt,
                &mut ge_m.min2_pack,
                &mut ge_m.max2_pack,
                la.min,
                la.max,
                0,
                0,
                0,
                0,
            );
        }
        gm_m.nn += nn;
        if mm_test(sh.float_meas, m) {
            // SAFETY: float union field.
            unsafe { gm_m.val.sum_f += la.sum_f };
        } else {
            // SAFETY: i128 sum union field.
            unsafe {
                let a = (gm_m.val.sum.lo as u128) | ((gm_m.val.sum.hi as u128) << 64);
                let b = (la.sum.lo as u128) | ((la.sum.hi as u128) << 64);
                let s = a.wrapping_add(b);
                gm_m.val.sum.lo = s as u64;
                gm_m.val.sum.hi = (s >> 64) as u64;
            }
        }
        if !gb.is_null() && mm_test(sh.bin_meas, m) && (la.zflags & SIFT_SLA_BINS) != 0 {
            let ord = shape_bin_ord(sh, m) as usize;
            // SAFETY: `ord < nbins`.
            let gbo = unsafe { &mut *gb.add(ord) };
            for b in 0..5 {
                gbo.bin_n[b] += la.bin_n[b];
            }
        }
    }
}

unsafe fn fill_cell_cube(
    a: *mut SiftScopeCubeAccC,
    cell: &SiftScopePreaggCellC,
    has_time: bool,
    dset_filter_meas: i32,
) {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let sh = ar.shape;
    // SAFETY: clears reusable cube accumulator.
    unsafe { sift_scube_clear(a) };
    ar.row_count = cell.row_count;
    if has_time && cell.has_time {
        // SAFETY: sets time bounds.
        unsafe {
            sift_scube_set_time(
                a,
                cell.time,
                cell.time,
                cell.row_count,
                cell.row_count,
                cell.row_count,
            );
        }
    }
    for m in 0..(sh.nmeas as usize) {
        // SAFETY: `m < sh.nmeas`.
        unsafe { *ar.leaf.add(m) = cell.leaf[m] };
    }
    if sh.ndsets >= 1 {
        // SAFETY: appends member to dset 0.
        unsafe { sift_scube_dset_append(a, 0, &cell.member, 1) };
    }
    if sh.ndsets >= 2
        && dset_filter_meas >= 0
        && (dset_filter_meas as u32) < u32::from(sh.nmeas)
        && cell.row_count > cell.leaf[dset_filter_meas as usize].nnull
    {
        // SAFETY: appends member to dset 1.
        unsafe { sift_scube_dset_append(a, 1, &cell.member, 1) };
    }
    for d in 0..(sh.ndims as usize) {
        // SAFETY: fills dim `d` group.
        unsafe { fill_cell_group(&sh, &mut ar.dim[d], &cell.dim[d], cell) };
    }
    for r in 0..(sh.nrollups as usize) {
        let mut rkey = [0i64; SIFT_SCOPE_RDIMS_CAP];
        for (j, slot) in rkey.iter_mut().enumerate().take(sh.rollup[r].nd as usize) {
            *slot = cell.dim[sh.rollup[r].dim[j] as usize];
        }
        // SAFETY: fills rollup `r` group.
        unsafe { fill_cell_group(&sh, &mut ar.rollup[r], rkey.as_ptr(), cell) };
    }
}

/// Callback invoked by `src->part_preagg` for each pre-aggregated cell.
///
/// # Safety
/// `vctx` must point to a valid `PreaggPartCtx` and `cell` to a valid `SiftScopePreaggCellC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2a_preagg_emit_cell(
    vctx: *mut c_void,
    cell: *const SiftScopePreaggCellC,
) {
    // SAFETY: `vctx` and `cell` are valid.
    let (ctx, cr) = unsafe { (&mut *vctx.cast::<PreaggPartCtx>(), &*cell) };
    if !ctx.status.is_ok() || cr.row_count == 0 {
        return;
    }
    // SAFETY: switches into `gran_cx`.
    let prev_cx = unsafe { sift_f2a_mcxt_switch(ctx.gran_cx) };
    // SAFETY: populates `ctx.cell_cube`.
    unsafe { fill_cell_cube(&mut ctx.cell_cube, cr, ctx.has_time, ctx.dset_filter_meas) };
    let mut gc = SiftScopeGranCubeC {
        all: &ctx.cell_cube,
        months: ptr::null(),
        days: ptr::null(),
        map: ptr::null(),
    };
    let mut month_id = SIFT_SCOPE_NO_MONTH;
    if ctx.has_time && cr.has_time {
        month_id = scope_month_of(cr.time);
        let day_id = sift_scope_day_of(cr.time);
        // SAFETY: populates reusable month/day tables.
        unsafe {
            sift_smonth_clear(&mut ctx.cell_months);
            sift_sday_clear(&mut ctx.cell_days);
        }
        // SAFETY: merges month and day cubes.
        let mut st = unsafe {
            sift_rs_f2a_smonth_merge_cube(
                &mut ctx.cell_months,
                ctx.shape,
                month_id,
                &ctx.cell_cube,
                ptr::null(),
                &mut ctx.err,
            )
        };
        if st.is_ok() {
            // SAFETY: merges day cube.
            st = unsafe {
                sift_rs_f2a_sday_merge_cube(
                    &mut ctx.cell_days,
                    ctx.shape,
                    day_id,
                    &ctx.cell_cube,
                    ptr::null(),
                    &mut ctx.err,
                )
            };
        }
        if !st.is_ok() {
            ctx.status = st;
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(prev_cx) };
            return;
        }
        gc.months = &ctx.cell_months;
        gc.days = &ctx.cell_days;
    }

    // SAFETY: switches into `acc_cx`.
    unsafe { sift_f2a_mcxt_switch(ctx.acc_cx) };
    if ctx.want_em && em_in_shard(ctx.key_shard_n, ctx.key_shard_id, cr.member) {
        let em_mo = if ctx.has_time && cr.has_time {
            month_id
        } else {
            SIFT_SCOPE_NO_MONTH
        };
        // SAFETY: folds cell into entity-month accumulator.
        let st = unsafe {
            sift_f2a_sbld_preagg_em_add(ctx.b, cr.member, em_mo, &ctx.cell_cube, &mut ctx.err)
        };
        if !st.is_ok() {
            ctx.status = st;
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(prev_cx) };
            return;
        }
    }

    let mut owners = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: gets member's owning keys.
    let st = unsafe { spm_owners_res(ctx.pm, cr.member, &mut owners, &mut ctx.err) };
    if !st.is_ok() {
        ctx.status = st;
        // SAFETY: restores context.
        unsafe { sift_f2a_mcxt_switch(prev_cx) };
        return;
    }
    let mut ord = 0u32;
    loop {
        let mut more = false;
        // SAFETY: advances owners iterator.
        let st = unsafe { spm_next_res(&mut owners, &mut ord, &mut more, &mut ctx.err) };
        if !st.is_ok() {
            ctx.status = st;
            break;
        }
        if !more {
            break;
        }
        // SAFETY: checks mask & shard filter.
        if !unsafe { key_takes_part(ctx, ord) } {
            continue;
        }
        let mut k: *mut KeyAccC = ptr::null_mut();
        // SAFETY: gets/creates `KeyAcc` for `ord`.
        let st = unsafe { sift_f2a_sbld_preagg_key_acc(ctx.b, ord, &mut k, &mut ctx.err) };
        if !st.is_ok() {
            ctx.status = st;
            break;
        }
        let (tk_idx, added) = if let Some(&idx) = ctx.touched_map.get(&ord) {
            (idx, false)
        } else {
            let idx = ctx.touched.len();
            ctx.touched.push(TouchedKey {
                ord,
                months: Vec::new(),
            });
            ctx.touched_map.insert(ord, idx);
            (idx, true)
        };
        // SAFETY: `k` is valid.
        let kr = unsafe { &mut *k };
        if added {
            // SAFETY: switches partition on `k`.
            let st = unsafe { sift_f2a_sbld_preagg_part_switch(ctx.b, k, &mut ctx.err) };
            if !st.is_ok() {
                ctx.status = st;
                break;
            }
            if kr.nrefs > 0 {
                // SAFETY: flushes open L1 node.
                let st = unsafe { sift_rs_f2a_sbld_flush_l1(ctx.b, k, false, &mut ctx.err) };
                if !st.is_ok() {
                    ctx.status = st;
                    break;
                }
            }
            for q in 0..(ctx.nrings as usize) {
                // SAFETY: invalidates ring `q`.
                unsafe { sift_topk_invalidate(kr.ring.add(q)) };
            }
        }
        // SAFETY: folds cell cube into `k` and notes member.
        let st = unsafe {
            sift_f2a_sbld_preagg_fold_key(
                ctx.b,
                k,
                &gc,
                cr.member,
                !kr.members_unknown,
                &mut ctx.err,
            )
        };
        if !st.is_ok() {
            ctx.status = st;
            break;
        }
        if ctx.has_time {
            if cr.has_time {
                let months = &mut ctx.touched[tk_idx].months;
                if !months.contains(&month_id) {
                    months.push(month_id);
                }
            } else {
                kr.has_null_time = true;
            }
        }
    }
    // SAFETY: restores previous context.
    unsafe { sift_f2a_mcxt_switch(prev_cx) };
}

fn key_members_overlap_zone(k: &KeyAccC, mz: &SiftScopeZoneC) -> bool {
    if !mz.has_min_max {
        return true;
    }
    if mz.max < k.mlo || mz.min > k.mhi {
        return false;
    }
    if k.members.is_null() || k.members_unknown {
        return true;
    }
    // SAFETY: `k.members` has `k.nmembers` sorted entries.
    let s = unsafe { core::slice::from_raw_parts(k.members, k.nmembers as usize) };
    let lo = s.partition_point(|&v| v < mz.min);
    lo < s.len() && s[lo] <= mz.max
}

/// FFI entrypoint for `sift_scope_build_try_preagg_part`.
///
/// # Safety
/// `b`, `src`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_try_preagg_part(
    b: *mut c_void,
    src: *const c_void,
    base_gidx: u32,
    ngranules: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    if ngranules == 0 || (ngranules as usize) > SIFT_SCOPE_L1_CAP {
        return SiftStatus::Ok;
    }
    let mut has_part_preagg = false;
    let mut flags = 0u32;
    let mut shape = SiftScopeShapeC::default();
    let mut time_leaf = -1i16;
    let mut has_list_meas = false;
    let mut store_l0 = false;
    let mut row_filter = false;
    let mut key_shard_n = 0u32;
    let mut key_shard_id = 0u32;
    let mut nrings = 1u32;
    let mut pm: *const SiftScopePairMapC = ptr::null();
    let mut acc_cx = ptr::null_mut();
    let mut gran_cx = ptr::null_mut();
    let mut dset_filter_meas = -1i32;
    let mut em_live = false;
    // SAFETY: reads `SiftScopeBuild` and `src` preagg eligibility fields.
    unsafe {
        sift_f2a_sbld_preagg_info(
            b,
            src,
            &mut has_part_preagg,
            &mut flags,
            &mut shape,
            &mut time_leaf,
            &mut has_list_meas,
            &mut store_l0,
            &mut row_filter,
            &mut key_shard_n,
            &mut key_shard_id,
            &mut nrings,
            &mut pm,
            &mut acc_cx,
            &mut gran_cx,
            &mut dset_filter_meas,
            &mut em_live,
        );
    }
    if !has_part_preagg {
        return SiftStatus::Ok;
    }
    if (flags
        & (SIFT_SMETA_NULL_FILTERED
            | SIFT_SMETA_DUAL_EXCL
            | SIFT_SMETA_CLUSTERED_11
            | SIFT_SMETA_CLUSTERED_PP
            | SIFT_SMETA_MULTISET))
        != 0
        || shape.ndsets > 2
        || has_list_meas
    {
        return SiftStatus::Ok;
    }

    let mut has_mask = false;
    let mut mask_all_lo = 0u32;
    let mut mask_all_hi = 0u32;
    let mut mask_off: *const u32 = ptr::null();
    let mut mask_gidx: *const u32 = ptr::null();
    // SAFETY: reads mask fields.
    unsafe {
        sift_f2a_sbld_preagg_mask_info(
            b,
            &mut has_mask,
            &mut mask_all_lo,
            &mut mask_all_hi,
            &mut mask_off,
            &mut mask_gidx,
        );
    }
    // SAFETY: `pm` is valid.
    let nkeys = unsafe { (*pm).nkeys };
    // SAFETY: validates mask alignment.
    if !unsafe {
        mask_aligns_part(
            has_mask,
            mask_all_lo,
            mask_all_hi,
            mask_off,
            mask_gidx,
            nkeys,
            base_gidx,
            ngranules,
        )
    } {
        return SiftStatus::Ok;
    }

    // SAFETY: switches into `acc_cx` (mirrors `IN_BUILD(b)`).
    let caller_cx = unsafe { sift_f2a_mcxt_switch(acc_cx) };
    // SAFETY: checks interrupts.
    let st = unsafe { sift_host_check_interrupts(err) };
    if !st.is_ok() {
        // SAFETY: restores caller context.
        unsafe { sift_f2a_mcxt_switch(caller_cx) };
        return st;
    }
    // SAFETY: resets `gran_cx` and sets `b->caller`, `b->in_granule`, `b->cur_part_id`, `sift_em_set_part`.
    unsafe {
        sift_f2a_mcxt_reset(gran_cx);
        sift_f2a_sbld_preagg_prepare_part(b, caller_cx, base_gidx);
    }

    let mut heads = [SiftScopeGranHeadC::default(); SIFT_SCOPE_L1_CAP];
    for (g, head) in heads.iter_mut().take(ngranules as usize).enumerate() {
        // SAFETY: reads granule head in caller context.
        let st = unsafe { sift_f2a_sbld_preagg_head(b, src, base_gidx + (g as u32), head, err) };
        if !st.is_ok() {
            // SAFETY: clears `in_granule` and restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return st;
        }
        if head.nabsorbed != 0 {
            // SAFETY: clears `in_granule` and restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return SiftStatus::Ok;
        }
    }

    let want_em = em_live
        && (!has_mask || (base_gidx >= mask_all_lo && base_gidx + ngranules <= mask_all_hi));

    // SAFETY: initializes temporary cell accumulators in `gran_cx`.
    let old_g = unsafe { sift_f2a_mcxt_switch(gran_cx) };
    let mut cell_cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut cell_months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut cell_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    // SAFETY: initializes `cell_cube`, `cell_months`, `cell_days`.
    let st = unsafe { scube_init_inner(cell_cube.as_mut_ptr(), shape, err) };
    if !st.is_ok() {
        // SAFETY: restores contexts.
        unsafe {
            sift_f2a_mcxt_switch(old_g);
            sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
            sift_f2a_mcxt_switch(caller_cx);
        }
        return st;
    }
    // SAFETY: initializes month/day tables and restores `acc_cx`.
    unsafe {
        sift_smonth_init(cell_months.as_mut_ptr());
        sift_sday_init(cell_days.as_mut_ptr());
        sift_f2a_mcxt_switch(old_g);
    }

    let mut ctx = PreaggPartCtx {
        b,
        pm,
        acc_cx,
        gran_cx,
        shape,
        nrings,
        key_shard_n,
        key_shard_id,
        base_gidx,
        want_em,
        has_time: time_leaf >= 0,
        dset_filter_meas,
        has_mask,
        mask_all_lo,
        mask_all_hi,
        mask_off,
        mask_gidx,
        // SAFETY: initialized above.
        cell_cube: unsafe { cell_cube.assume_init() },
        // SAFETY: initialized above.
        cell_months: unsafe { cell_months.assume_init() },
        // SAFETY: initialized above.
        cell_days: unsafe { cell_days.assume_init() },
        touched: Vec::new(),
        touched_map: HashMap::new(),
        err: SiftErrBuf::zeroed(),
        status: SiftStatus::Ok,
    };

    let mut ok = false;
    // SAFETY: invokes `src->part_preagg` with `sift_f2a_preagg_emit_cell`.
    let st = unsafe {
        sift_f2a_sbld_preagg_call(
            b,
            src,
            base_gidx,
            ngranules,
            ptr::from_mut(&mut ctx).cast::<c_void>(),
            &mut ok,
            err,
        )
    };
    // SAFETY: frees temporary cell accumulators in `gran_cx`.
    unsafe {
        sift_scube_free(&mut ctx.cell_cube);
        sift_smonth_free(&mut ctx.cell_months);
        sift_sday_free(&mut ctx.cell_days);
    }
    if !st.is_ok() {
        // SAFETY: clears `in_granule` and restores caller context.
        unsafe {
            sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
            sift_f2a_mcxt_switch(caller_cx);
        }
        return st;
    }
    if !ctx.status.is_ok() {
        if !err.is_null() {
            // SAFETY: propagates error captured inside callback.
            unsafe { *err = ctx.err };
        }
        // SAFETY: clears `in_granule` and restores caller context.
        unsafe {
            sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
            sift_f2a_mcxt_switch(caller_cx);
        }
        return ctx.status;
    }
    if !ok {
        if !ctx.touched.is_empty() {
            // SAFETY: clears `in_granule` and restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope preagg part: part_preagg returned false after emitting cells",
            );
        }
        // SAFETY: clears `in_granule` and restores caller context.
        unsafe {
            sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
            sift_f2a_mcxt_switch(caller_cx);
        }
        return SiftStatus::Ok;
    }

    for (g, head) in heads.iter().take(ngranules as usize).enumerate() {
        // SAFETY: notes granule into mpost if active.
        let st = unsafe { sift_f2a_sbld_preagg_mpost_note(b, base_gidx + (g as u32), head, err) };
        if !st.is_ok() {
            // SAFETY: restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return st;
        }
    }

    for tk in &ctx.touched {
        let mut k: *mut KeyAccC = ptr::null_mut();
        // SAFETY: gets `KeyAcc` for `tk.ord`.
        let st = unsafe { sift_f2a_sbld_preagg_key_acc(b, tk.ord, &mut k, err) };
        if !st.is_ok() {
            // SAFETY: restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return st;
        }
        // SAFETY: `k` is valid.
        let kr = unsafe { &mut *k };
        if !kr.members.is_null() && !kr.members_unknown && kr.nmembers > 0 {
            // SAFETY: sorts and dedups `kr.members`.
            let s = unsafe { core::slice::from_raw_parts_mut(kr.members, kr.nmembers as usize) };
            s.sort_unstable();
            let mut w = 0usize;
            for i in 0..s.len() {
                if w == 0 || s[w - 1] != s[i] {
                    s[w] = s[i];
                    w += 1;
                }
            }
            kr.nmembers = w as u32;
        }
        for (g, head) in heads.iter().take(ngranules as usize).enumerate() {
            if head.nrows == 0 || !key_members_overlap_zone(kr, &head.member) {
                continue;
            }
            if ctx.has_time {
                let has_tz = head.time.has_min_max;
                let mo_lo = if has_tz {
                    scope_month_of(head.time.min)
                } else {
                    0
                };
                let mo_hi = if has_tz {
                    scope_month_of(head.time.max)
                } else {
                    0
                };
                for &mo in &tk.months {
                    if !has_tz || (mo >= mo_lo && mo <= mo_hi) {
                        // SAFETY: adds granule arrival to monthmap.
                        let st =
                            unsafe { sift_rs_f2a_mmap_add(&mut kr.mmap, mo, kr.narrivals, err) };
                        if !st.is_ok() {
                            // SAFETY: restores caller context.
                            unsafe {
                                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                                sift_f2a_mcxt_switch(caller_cx);
                            }
                            return st;
                        }
                    }
                }
            }
            let slice = if !store_l0
                && !row_filter
                && head.member.has_min_max
                && head.member.nnull == 0
                && head.member.min == head.member.max
            {
                SIFT_SCOPE_PURE_GRANULE
            } else {
                SIFT_SCOPE_INLINE_SCAN
            };
            // SAFETY: appends granule ref to `k`.
            unsafe { sift_f2a_sbld_preagg_ref_append(k, base_gidx + (g as u32), slice) };
        }
        if kr.nrefs > 0 {
            // SAFETY: flushes open L1 node.
            let st = unsafe { sift_rs_f2a_sbld_flush_l1(b, k, false, err) };
            if !st.is_ok() {
                // SAFETY: restores caller context.
                unsafe {
                    sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                    sift_f2a_mcxt_switch(caller_cx);
                }
                return st;
            }
        }
        // SAFETY: updates accounting for `k`.
        let st = unsafe { crate::f2a_cube_ffi::abi::sift_f2a_sbld_preagg_account(b, k, err) };
        if !st.is_ok() {
            // SAFETY: restores caller context.
            unsafe {
                sift_f2a_sbld_preagg_finish_part(b, 0, false, err);
                sift_f2a_mcxt_switch(caller_cx);
            }
            return st;
        }
    }

    // SAFETY: updates stats, enforces budget, clears `in_granule`, and restores caller context.
    let st = unsafe { sift_f2a_sbld_preagg_finish_part(b, ngranules, true, err) };
    // SAFETY: restores caller context.
    unsafe { sift_f2a_mcxt_switch(caller_cx) };
    crate::try_status!(st);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
