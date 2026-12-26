//! Staged `fold_prepare`, `pipe_raises`, and `refuse_nans` FFI cutover (`scan_fill.c`).

use core::ffi::c_int;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_f2_agg::scan::fill_engine::{
    SAGG_STAGE_ARG, SAGG_STAGE_GROUP_FILTER, SAGG_STAGE_JOIN, SAGG_STAGE_UNCAST_WHERE,
    SAGG_STAGE_WHERE, aggregate_raise_masks, col_is_elided, col_only_gated, first_set_row,
};
use sift_f2_agg::scan::fill_vec::{mask_andnot_popcount, popcount_mask_rows};
use sift_vec::VEC_WORDS;

use super::pg_scan_host::{
    sift_host_pg_mcxt_reset, sift_pg_sf_batch_op, sift_pg_sf_quals_read, sift_pg_sf_stat_op,
};
use super::scan::derive_columns_impl;
use super::scan_filter::{cut_equi_filter_impl, pipe_raise_row_impl};
use super::{
    CAggRaises, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_EL_FILTER_GATED_SKIPS,
    SIFT_EL_REJECTED_GRANULES_SKIPPED, ensure_col_buf, ensure_col_leaves_impl, fill_one_col_impl,
    fill_scan_tidvec, raise_at_impl, spec_fvec,
};
use crate::agg_core::exec::filter_eval::{sift_clause_pred_reach, sift_clause_union_rows};
use crate::f2::agg::common::{err_failed, err_status};
use crate::f2::agg::source::pred::CColView;
use crate::f2::storage::common::pg_rs_call;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_abi::agg::SAGG_C_DATUM;

#[inline]
unsafe fn bq_filter_batch(bq: *mut core::ffi::c_void, s: *mut CAggScan, err: *mut SiftErrBuf) {
    // SAFETY: guarded PG `sift_agg_bq_filter`.
    unsafe {
        let _ = sift_pg_sf_batch_op(
            0,
            bq,
            ptr::addr_of_mut!((*s).bs).cast(),
            ptr::null(),
            0,
            err,
        );
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fill_stage_cols(
    s: *mut CAggScan,
    stage: u8,
    views: *const CColView,
    tid: *const u64,
    score: *const f32,
    part_gen: u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    active: c_int,
    raises: *mut *mut *mut u64,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s` is valid and `cols` covers `ncols`.
    unsafe {
        let sr = &*s;
        let ncols = sr.ncols.max(0) as usize;
        if !sr.cur_batch.is_null() && (*sr.cur_batch).load_leaves.is_some() {
            for i in 0..ncols {
                let c = &*sr.cols.add(i);
                if !c.lane
                    && c.stage == stage
                    && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
                {
                    ensure_col_leaves_impl(s, i as c_int, mask, stage == SAGG_STAGE_ARG, err);
                    if err_failed(err) {
                        return;
                    }
                }
            }
        }
        for i in 0..ncols {
            let c = &*sr.cols.add(i);
            if !c.lane
                && c.stage == stage
                && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
            {
                fill_one_col_impl(
                    s, i as c_int, views, tid, score, part_gen, off, n, mask, active, raises, err,
                );
                if err_failed(err) {
                    return;
                }
            }
        }
    }
}

unsafe fn gate_raises_impl(s: *mut CAggScan, raises: *const *mut u64, err: *mut SiftErrBuf) {
    // SAFETY: `s` and `raises` are live.
    unsafe {
        let all = (*s).bs;
        if !(*s).bq.is_null() {
            bq_filter_batch((*s).bq, s, err);
            if err_failed(err) {
                (*s).bs = all;
                return;
            }
        }
        derive_columns_impl(s, err);
        if err_failed(err) {
            (*s).bs = all;
            return;
        }
        let sr = &*s;
        let spec = &*sr.spec;
        let fvec = spec_fvec(spec);
        let fvecs = sr.argvec.add(fvec);
        for k in 0..(sr.ncols.max(0) as usize) {
            let rk = *raises.add(k);
            let c = &*sr.cols.add(k);
            if rk.is_null()
                || !col_only_gated(c.gates, c.fcol_used, c.ungated, c.jmember, c.json, c.jtype)
            {
                continue;
            }
            let mut keep = [0u64; VEC_WORDS];
            if c.gates != 0 {
                sift_clause_union_rows(
                    sr.gate_clause,
                    fvecs.cast(),
                    u32::from(sr.bs.n_raw),
                    sr.bs.mask.as_ptr(),
                    c.gates,
                    sr.batch_filter_all_true,
                    keep.as_mut_ptr(),
                );
            }
            if c.fcol_used {
                let mut bits = [0u64; VEC_WORDS];
                for f in 0..(spec.nfilters.max(0) as usize) {
                    let cl = &*sr.gate_clause.add(f);
                    for p in 0..(cl.npred.max(0) as usize) {
                        let pv = cl.pred[p].vec;
                        if pv < 0
                            || pv >= spec.nfcols
                            || *fvecs.add(pv as usize) != ptr::addr_of!(c.vec).cast_mut()
                        {
                            continue;
                        }
                        sift_clause_pred_reach(
                            cl,
                            p as c_int,
                            fvecs.cast(),
                            u32::from(sr.bs.n_raw),
                            sr.bs.mask.as_ptr(),
                            bits.as_mut_ptr(),
                        );
                        for w in 0..VEC_WORDS {
                            keep[w] |= bits[w];
                        }
                    }
                }
            }
            let rks = opt_slice_mut(rk, VEC_WORDS);
            for w in 0..VEC_WORDS {
                rks[w] &= keep[w];
            }
        }
        (*s).bs = all;
    }
}

pub(crate) unsafe fn pipe_raises_impl(
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    if s.is_null() || r.is_null() || n < 0 {
        return;
    }
    // SAFETY: `s` and `r` checked non-null.
    unsafe {
        let all = (*s).bs;
        let mut gone = [0u64; VEC_WORDS];
        let nw = (n as usize).div_ceil(64).min(VEC_WORDS);
        for (w, gword) in gone.iter_mut().enumerate().take(nw) {
            let mut bits = (*r).rows[w];
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let i = (w * 64 + b) as c_int;
                let drop_row = pipe_raise_row_impl(s, views, tid, r, off, n, i, err);
                if err_failed(err) {
                    (*s).bs = all;
                    return;
                }
                if drop_row {
                    *gword |= 1u64 << b;
                }
            }
        }
        (*s).bs = all;
        let left = mask_andnot_popcount(&mut (*s).bs.mask, &gone, n as usize);
        (*s).bs.n_active = left as u16;
        (*s).bs.all_active = left == n as u32;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fold_prepare_impl(
    s: *mut CAggScan,
    views: *const CColView,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    if s.is_null() || n < 0 {
        return false;
    }
    let nu = n as usize;
    // SAFETY: `s`, `views`, `score`, `tid` are live scan state.
    unsafe {
        let mut raises: *mut *mut u64 = ptr::null_mut();
        let mut uncast_bs = (*s).bs;
        let mut join_filled = false;

        if !(*s).batch_cx.is_null() {
            let _ = sift_host_pg_mcxt_reset((*s).batch_cx, err);
            if err_failed(err) {
                return false;
            }
        }
        (*s).read_again.fill(0);
        (*s).doc_cache = ptr::null_mut();
        (*s).doc_cache_n = 0;
        (*s).doc_cache_cap = 0;
        (*s).doc_cache_has_tid = false;

        let finish_rereads = |sc: *mut CAggScan| {
            let cnt = popcount_mask_rows(&(*sc).read_again, nu);
            (*(*sc).stats).heap_reread_rows += cnt;
        };
        let run_stage = |stage: u8, raises_ptr: &mut *mut *mut u64| -> bool {
            let mptr = (*s).bs.mask.as_ptr();
            let act = c_int::from((*s).bs.n_active);
            fill_stage_cols(
                s, stage, views, tid, score, part_gen, off, n, mptr, act, raises_ptr, err,
            );
            !err_failed(err)
        };

        if !(*s).bq_uncast.is_null() {
            if !run_stage(SAGG_STAGE_UNCAST_WHERE, &mut raises) {
                return false;
            }
            bq_filter_batch((*s).bq_uncast, s, err);
            if err_failed(err) {
                return false;
            }
            uncast_bs = (*s).bs;
            if (*s).bs.n_active == 0 {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(s);
                return false;
            }
        }
        let cut_equi = !(*s).bq.is_null()
            && !(*s).pipe.is_null()
            && !(*(*s).spec).ext.is_null()
            && (*(*(*s).spec).ext).cut_equi_only;
        if cut_equi {
            if (*s).bq_uncast.is_null() && !run_stage(SAGG_STAGE_UNCAST_WHERE, &mut raises) {
                return false;
            }
            if !run_stage(SAGG_STAGE_JOIN, &mut raises) {
                return false;
            }
            join_filled = true;
            if !cut_equi_filter_impl(s, n, err) || err_failed(err) {
                if !err_failed(err) {
                    sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                    finish_rereads(s);
                }
                return false;
            }
            uncast_bs = (*s).bs;
        }
        if !(*s).bq.is_null() {
            if !run_stage(SAGG_STAGE_WHERE, &mut raises) {
                return false;
            }
            bq_filter_batch((*s).bq, s, err);
            if err_failed(err) {
                return false;
            }
            if (*s).bs.n_active == 0 {
                if !raises.is_null() {
                    let mut rr = CAggRaises {
                        cols: raises,
                        _pad0: [0; 56],
                        kept: (*s).bs,
                        uncast: uncast_bs,
                        rows: [0; VEC_WORDS],
                        r#where: [0; VEC_WORDS],
                    };
                    let sr = &*s;
                    aggregate_raise_masks(
                        nu,
                        sr.ncols.max(0) as usize,
                        true,
                        &mut rr.rows,
                        None,
                        |k| {
                            let rk = *raises.add(k);
                            if rk.is_null() {
                                return None;
                            }
                            let c = &*sr.cols.add(k);
                            let is_w = !sr.bq.is_null() && sift_pg_sf_quals_read(sr, c);
                            let mut rm = [0u64; VEC_WORDS];
                            rm.copy_from_slice(opt_slice(rk, VEC_WORDS));
                            Some((is_w, rm, uncast_bs.mask))
                        },
                    );
                    if let Some(row_i) = first_set_row(&rr.rows, nu) {
                        raise_at_impl(s, views, tid, &rr, off, row_i as c_int, err);
                        if err_failed(err) {
                            return false;
                        }
                    }
                }
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(s);
                return false;
            }
        }
        if !join_filled && !run_stage(SAGG_STAGE_JOIN, &mut raises) {
            return false;
        }
        if !run_stage(SAGG_STAGE_GROUP_FILTER, &mut raises) {
            return false;
        }
        if (*s).has_gated_args && !(*s).gate_clause.is_null() {
            let spec = &*(*s).spec;
            let fvec = spec_fvec(spec);
            for f in 0..(spec.nfcols.max(0) as usize) {
                let drv = spec.fcol[f].derive;
                if drv > 0 {
                    let _ = sift_pg_sf_batch_op(
                        1,
                        (*s).derived.add((drv - 1) as usize).cast(),
                        ptr::addr_of_mut!((*s).bs).cast(),
                        ptr::null(),
                        0,
                        err,
                    );
                    if err_failed(err) {
                        return false;
                    }
                }
            }
            for i in 0..((*s).ncols.max(0) as usize) {
                let c = (*s).cols.add(i);
                let cr = &mut *c;
                if cr.lane || cr.stage != SAGG_STAGE_ARG {
                    continue;
                }
                if cr.gates != 0 && !cr.ungated {
                    let mut gated = [0u64; VEC_WORDS];
                    sift_clause_union_rows(
                        (*s).gate_clause,
                        (*s).argvec.add(fvec).cast(),
                        u32::from((*s).bs.n_raw),
                        (*s).bs.mask.as_ptr(),
                        cr.gates,
                        (*s).batch_filter_all_true,
                        gated.as_mut_ptr(),
                    );
                    let gcnt = popcount_mask_rows(&gated, nu) as u32;
                    if gcnt == 0 {
                        sift_pg_sf_stat_op(0, SIFT_EL_FILTER_GATED_SKIPS, 1, 0);
                        cr.valid.fill(0);
                        let buf = ensure_col_buf(s, c, err);
                        if err_failed(err) {
                            return false;
                        }
                        cr.vec.data = buf;
                        cr.vec.valid = cr.valid.as_mut_ptr();
                        cr.vec.nan = ptr::null_mut();
                        cr.vec.all_valid = false;
                        cr.vec.len = nu as u16;
                        cr.vec.dense = true;
                        cr.vec.sel = ptr::null_mut();
                        continue;
                    }
                    ensure_col_leaves_impl(s, i as c_int, gated.as_ptr(), true, err);
                    if !err_failed(err) {
                        fill_one_col_impl(
                            s,
                            i as c_int,
                            views,
                            tid,
                            score,
                            part_gen,
                            off,
                            n,
                            gated.as_ptr(),
                            gcnt as c_int,
                            &mut raises,
                            err,
                        );
                    }
                } else {
                    let bm = (*s).bs.mask.as_ptr();
                    let ba = c_int::from((*s).bs.n_active);
                    ensure_col_leaves_impl(s, i as c_int, bm, true, err);
                    if !err_failed(err) {
                        fill_one_col_impl(
                            s,
                            i as c_int,
                            views,
                            tid,
                            score,
                            part_gen,
                            off,
                            n,
                            bm,
                            ba,
                            &mut raises,
                            err,
                        );
                    }
                }
                if err_failed(err) {
                    return false;
                }
            }
        } else if !run_stage(SAGG_STAGE_ARG, &mut raises) {
            return false;
        }
        if !raises.is_null() {
            if ((*s).pipe.is_null() || (*s).emit.is_some()) && !(*s).gate_clause.is_null() {
                gate_raises_impl(s, raises, err);
                if err_failed(err) {
                    return false;
                }
            }
            let mut rr = CAggRaises {
                cols: raises,
                _pad0: [0; 56],
                kept: (*s).bs,
                uncast: uncast_bs,
                rows: [0; VEC_WORDS],
                r#where: [0; VEC_WORDS],
            };
            let sr = &*s;
            let kept_mask = rr.kept.mask;
            let uncast_mask = rr.uncast.mask;
            aggregate_raise_masks(
                nu,
                sr.ncols.max(0) as usize,
                false,
                &mut rr.rows,
                Some(&mut rr.r#where),
                |k| {
                    let rk = *raises.add(k);
                    if rk.is_null() {
                        return None;
                    }
                    let c = &*sr.cols.add(k);
                    let is_w = !sr.bq.is_null() && sift_pg_sf_quals_read(sr, c);
                    let mut rm = [0u64; VEC_WORDS];
                    rm.copy_from_slice(opt_slice(rk, VEC_WORDS));
                    let cm = if sr.bq.is_null() || is_w {
                        uncast_mask
                    } else {
                        kept_mask
                    };
                    Some((is_w, rm, cm))
                },
            );
            if !(*s).pipe.is_null() && (*s).emit.is_none() {
                if !(*s).rows.is_null() {
                    fill_scan_tidvec(s, tid, off as usize, nu);
                }
                pipe_raises_impl(s, views, tid, &rr, off, n, err);
            } else if let Some(row_i) = first_set_row(&rr.rows, nu) {
                raise_at_impl(s, views, tid, &rr, off, row_i as c_int, err);
            }
            if err_failed(err) {
                return false;
            }
        }
        finish_rereads(s);
        (*s).bs.n_active > 0
    }
}

/// Direct C-ABI export of `sift_f2_agg_fold_prepare` (called by `f2as_arms_hooks.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_fold_prepare` in `col/f2/agg/scan_int.h`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_fold_prepare(
    s: *mut CAggScan,
    views: *const CColView,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
) -> bool {
    let mut keep = false;
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            keep = fold_prepare_impl(s, views, score, tid, part_gen, off, n, eb);
            err_status(eb)
        });
    }
    keep
}

pub(crate) unsafe fn refuse_nans_impl(s: *const CAggScan, err: *mut SiftErrBuf) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` and `s.cols` cover `ncols`.
    unsafe {
        let sr = &*s;
        for i in 0..(sr.ncols.max(0) as usize) {
            let c = &*sr.cols.add(i);
            if !c.lane
                && c.attno != SIFT_AGG_SCORE_ATTNO
                && !c.jtype
                && c.cls != SAGG_C_DATUM
                && !c.nan_ok
                && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
            {
                let _ = sift_pg_sf_batch_op(
                    2,
                    ptr::addr_of!(c.vec).cast_mut().cast(),
                    ptr::addr_of!(sr.bs).cast_mut().cast(),
                    ptr::null(),
                    0,
                    err,
                );
                if err_failed(err) {
                    return;
                }
            }
        }
    }
}

/// Direct C-ABI export of `sift_f2_agg_refuse_nans` (called by `f2as_arms_hooks.c`).
///
/// # Safety
/// `s` must be a valid `AggScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_refuse_nans(s: *const CAggScan) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            refuse_nans_impl(s, eb);
            err_status(eb)
        });
    }
}
