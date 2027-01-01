use super::scan::derive_columns_impl;
use super::{
    CAggRaises, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_EL_FILTER_GATED_SKIPS, SIFT_EL_REJECTED_GRANULES_SKIPPED,
    ensure_col_buf, ensure_col_leaves_impl, fill_one_col_impl, fill_scan_tidvec, raise_at_impl,
};
use crate::common::result_to_status;
use crate::scan::fill::opt_ptr;
use crate::scan::fill::pg_scan::{sift_pg_sf_quals_read, sift_pg_sf_stat_op};
use crate::scan::fill::scan::filter::{cut_equi_filter_impl, pipe_raise_row_impl};
use crate::source::pred::CColView;
use crate::views::ColumnViews;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_C_DATUM;
use sift_f2_agg::scan::fill_engine::{
    SAGG_STAGE_ARG, SAGG_STAGE_GROUP_FILTER, SAGG_STAGE_JOIN, SAGG_STAGE_UNCAST_WHERE, SAGG_STAGE_WHERE,
    aggregate_raise_masks, col_is_elided, col_only_gated, first_set_row,
};
use sift_f2_agg::scan::fill_vec::{mask_andnot_popcount, popcount_mask_rows};
use sift_host::SiftError;
use sift_pg_agg_exec::filter_eval::FilterBatch;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;

use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_WORDS;
#[inline]
unsafe fn bq_filter_batch(bq: *mut core::ffi::c_void, s: &mut CAggScan<'_>) -> Result<(), SiftError> {
    sift_pg_base::pg::error::pg_try(|eb| unsafe { leaf::preaggregate::agg_bq_filter(bq, (&raw mut s.bs).cast(), eb) })
}
unsafe fn fill_stage_cols(
    sr: &mut CAggScan<'_>,
    stage: u8,
    views: ColumnViews<'_>,
    tid: *const u64,
    score: *const f32,
    part_gen: u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    active: c_int,
    raises: &mut *mut *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sr.cols.len();
        let all_true = sr.batch_filter_all_true;
        if sr.cur_batch.as_ref().is_some_and(|b| b.load_leaves.is_some()) {
            for i in 0..ncols {
                let c = &sr.cols[i];
                if !c.lane && c.stage == stage && !col_is_elided(c.non_filter_use, c.fclause_reads, all_true) {
                    ensure_col_leaves_impl(sr, i as i32, mask, stage == SAGG_STAGE_ARG)?;
                }
            }
        }
        for i in 0..ncols {
            let take = {
                let c = &sr.cols[i];
                !c.lane && c.stage == stage && !col_is_elided(c.non_filter_use, c.fclause_reads, all_true)
            };
            if take {
                fill_one_col_impl(sr, i as i32, views, tid, score, part_gen, off, n, mask, active, raises)?;
            }
        }
        Ok(())
    }
}
unsafe fn gate_raises_impl(sr: &mut CAggScan<'_>, raises: *const *mut u64) -> Result<(), SiftError> {
    unsafe {
        let all = sr.bs;
        let res = (|| -> Result<(), SiftError> {
            let bq = opt_ptr(sr.bq).cast::<core::ffi::c_void>();
            if !bq.is_null() {
                bq_filter_batch(bq, sr)?;
            }
            derive_columns_impl(sr)?;
            let spec = &*sr.spec;
            let fvecs = sr.filter_vectors(spec.filter_vec());
            let cols = &*sr.cols;
            let filters = FilterBatch::new(&sr.gate_clause, fvecs, &sr.bs);
            for (&rk, c) in opt_slice(raises, cols.len()).iter().zip(cols) {
                if rk.is_null() || !col_only_gated(c.gates, c.fcol_used, c.ungated, c.jmember, c.json, c.jtype) {
                    continue;
                }
                let mut keep = filters.union_rows(c.gates, sr.batch_filter_all_true)?;
                if c.fcol_used {
                    for clause in filters.clauses() {
                        for (p, pv) in clause.inputs() {
                            if pv < 0 || fvecs.get(pv as usize).copied() != Some(ptr::addr_of!(c.vec).cast_mut()) {
                                continue;
                            }
                            let bits = clause.reach(p)?;
                            for w in 0..VEC_WORDS {
                                keep[w] |= bits[w];
                            }
                        }
                    }
                }
                for (rw, kw) in opt_slice_mut(rk, VEC_WORDS).iter_mut().zip(keep) {
                    *rw &= kw;
                }
            }
            Ok(())
        })();
        sr.bs = all;
        res
    }
}
pub(crate) unsafe fn pipe_raises_impl(
    sr: &mut CAggScan<'_>,
    views: ColumnViews<'_>,
    tid: *const u64,
    rr: &CAggRaises,
    off: c_int,
    n: c_int,
) -> Result<(), SiftError> {
    if n < 0 {
        return Ok(());
    }
    unsafe {
        let all = sr.bs;
        let mut gone = [0u64; VEC_WORDS];
        let nw = (n as usize).div_ceil(64).min(VEC_WORDS);
        let res = (|| -> Result<(), SiftError> {
            for (w, gword) in gone.iter_mut().enumerate().take(nw) {
                let mut bits = rr.rows[w];
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let i = (w * 64 + b) as i32;
                    if pipe_raise_row_impl(sr, views, tid, rr, off, n, i)? {
                        *gword |= 1u64 << b;
                    }
                }
            }
            Ok(())
        })();
        sr.bs = all;
        res?;
        let left = mask_andnot_popcount(&mut sr.bs.mask, &gone, n as usize);
        sr.bs.n_active = left as u16;
        sr.bs.all_active = left == n as u32;
        Ok(())
    }
}
pub(crate) unsafe fn fold_prepare_impl(
    sr: &mut CAggScan<'_>,
    views: ColumnViews<'_>,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
) -> Result<bool, SiftError> {
    if n < 0 {
        return Ok(false);
    }
    let nu = n as usize;
    unsafe {
        let mut raises: *mut *mut u64 = ptr::null_mut();
        if let Some(cx) = &mut sr.batch_cx {
            cx.reset()?;
        }
        sr.read_again.fill(0);
        sr.doc_cache = ptr::null_mut();
        sr.doc_cache_n = 0;
        sr.doc_cache_cap = 0;
        sr.doc_cache_has_tid = false;
        let (mut uncast_bs, mut join_filled, bq_uncast, bq, pipe, emit, rows, spec_ptr, has_gated_args, ncols) = (
            sr.bs,
            false,
            opt_ptr(sr.bq_uncast).cast::<core::ffi::c_void>(),
            opt_ptr(sr.bq).cast::<core::ffi::c_void>(),
            sr.pipe,
            sr.emit,
            opt_ptr(sr.rows),
            sr.spec,
            sr.has_gated_args,
            sr.cols.len(),
        );
        let finish_rereads = |sc: &CAggScan<'_>| {
            let cnt = popcount_mask_rows(&sc.read_again, nu);
            (&mut *sc.stats).heap_reread_rows += cnt;
        };
        let run_stage = |s: &mut CAggScan<'_>, stage: u8, raises_ptr: &mut *mut *mut u64| -> Result<(), SiftError> {
            let (bm, ba) = (s.bs.mask.as_ptr(), c_int::from(s.bs.n_active));
            fill_stage_cols(s, stage, views, tid, score, part_gen, off, n, bm, ba, raises_ptr)
        };
        if !bq_uncast.is_null() {
            run_stage(sr, SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            bq_filter_batch(bq_uncast, sr)?;
            uncast_bs = sr.bs;
            if uncast_bs.n_active == 0 {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(sr);
                return Ok(false);
            }
        }
        let cut_equi = !bq.is_null() && !pipe.is_null() && spec_ptr.ext.as_ref().is_some_and(|ex| ex.cut_equi_only);
        if cut_equi {
            if bq_uncast.is_null() {
                run_stage(sr, SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            }
            run_stage(sr, SAGG_STAGE_JOIN, &mut raises)?;
            join_filled = true;
            if !cut_equi_filter_impl(sr, n)? {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(sr);
                return Ok(false);
            }
            uncast_bs = sr.bs;
        }
        if !bq.is_null() {
            run_stage(sr, SAGG_STAGE_WHERE, &mut raises)?;
            bq_filter_batch(bq, sr)?;
            if sr.bs.n_active == 0 {
                if !raises.is_null() {
                    let mut rr = CAggRaises {
                        cols: raises,
                        _pad0: [0; 56],
                        kept: sr.bs,
                        uncast: uncast_bs,
                        rows: [0; VEC_WORDS],
                        r#where: [0; VEC_WORDS],
                    };
                    let raises_s = opt_slice(raises, ncols);
                    let cols = &*sr.cols;
                    aggregate_raise_masks(nu, ncols, true, &mut rr.rows, None, |k| {
                        let rk = raises_s[k];
                        if rk.is_null() {
                            return None;
                        }
                        let is_w = sift_pg_sf_quals_read(sr, &cols[k]);
                        let mut rm = [0u64; VEC_WORDS];
                        rm.copy_from_slice(opt_slice(rk, VEC_WORDS));
                        Some((is_w, rm, uncast_bs.mask))
                    });
                    if let Some(row_i) = first_set_row(&rr.rows, nu) {
                        raise_at_impl(sr, views, tid, &rr, off, row_i as i32)?;
                    }
                }
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(sr);
                return Ok(false);
            }
        }
        if !join_filled {
            run_stage(sr, SAGG_STAGE_JOIN, &mut raises)?;
        }
        run_stage(sr, SAGG_STAGE_GROUP_FILTER, &mut raises)?;
        if has_gated_args && !sr.gate_clause.is_empty() {
            let spec = &*spec_ptr;
            for f in 0..(spec.nfcols.max(0) as usize) {
                let drv = spec.fcol[f].derive;
                if drv > 0 {
                    sift_pg_base::pg::error::pg_try(|eb| {
                        leaf::preaggregate::agg_derived_eval(
                            sr.derived.slot((drv - 1) as usize).cast(),
                            (&raw mut sr.bs).cast(),
                            eb,
                        )
                    })?;
                }
            }
            for i in 0..ncols {
                let (lane, stage, gates, ungated) = {
                    let cr = &sr.cols[i];
                    (cr.lane, cr.stage, cr.gates, cr.ungated)
                };
                if lane || stage != SAGG_STAGE_ARG {
                    continue;
                }
                if gates != 0 && !ungated {
                    let gated = FilterBatch::new(&sr.gate_clause, sr.filter_vectors(spec.filter_vec()), &sr.bs)
                        .union_rows(gates, sr.batch_filter_all_true)?;
                    let gcnt = popcount_mask_rows(&gated, nu) as u32;
                    if gcnt == 0 {
                        sift_pg_sf_stat_op(0, SIFT_EL_FILTER_GATED_SKIPS, 1, 0);
                        let cx = sr.cx_ptr();
                        let cr = &mut sr.cols[i];
                        let buf = ensure_col_buf(McxtRef::from_raw(cx), cr)?;
                        cr.valid.fill(0);
                        cr.vec = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                            data: buf.cast(),
                            valid: cr.valid.as_mut_ptr(),
                            nan: ptr::null(),
                            all_valid: false,
                            len: nu as u16,
                            dense: true,
                            sel: ptr::null_mut(),
                            ..cr.vec.parts()
                        })?;
                        continue;
                    }
                    ensure_col_leaves_impl(sr, i as i32, gated.as_ptr(), true)?;
                    fill_one_col_impl(
                        sr,
                        i as i32,
                        views,
                        tid,
                        score,
                        part_gen,
                        off,
                        n,
                        gated.as_ptr(),
                        gcnt as i32,
                        &mut raises,
                    )?;
                } else {
                    let (bm, ba) = (sr.bs.mask.as_ptr(), c_int::from(sr.bs.n_active));
                    ensure_col_leaves_impl(sr, i as i32, bm, true)?;
                    fill_one_col_impl(sr, i as i32, views, tid, score, part_gen, off, n, bm, ba, &mut raises)?;
                }
            }
        } else {
            run_stage(sr, SAGG_STAGE_ARG, &mut raises)?;
        }
        if !raises.is_null() {
            if (pipe.is_null() || emit.is_some()) && !sr.gate_clause.is_empty() {
                gate_raises_impl(sr, raises)?;
            }
            let mut rr = CAggRaises {
                cols: raises,
                _pad0: [0; 56],
                kept: sr.bs,
                uncast: uncast_bs,
                rows: [0; VEC_WORDS],
                r#where: [0; VEC_WORDS],
            };
            let (kept_mask, uncast_mask) = (rr.kept.mask, rr.uncast.mask);
            let raises_s = opt_slice(raises, ncols);
            let cols = &*sr.cols;
            aggregate_raise_masks(nu, ncols, false, &mut rr.rows, Some(&mut rr.r#where), |k| {
                let rk = raises_s[k];
                if rk.is_null() {
                    return None;
                }
                let is_w = !bq.is_null() && sift_pg_sf_quals_read(sr, &cols[k]);
                let mut rm = [0u64; VEC_WORDS];
                rm.copy_from_slice(opt_slice(rk, VEC_WORDS));
                let cm = if bq.is_null() || is_w { uncast_mask } else { kept_mask };
                Some((is_w, rm, cm))
            });
            if !pipe.is_null() && emit.is_none() {
                if !rows.is_null() {
                    fill_scan_tidvec(sr, tid, off as usize, nu)?;
                }
                pipe_raises_impl(sr, views, tid, &rr, off, n)?;
            } else if let Some(row_i) = first_set_row(&rr.rows, nu) {
                raise_at_impl(sr, views, tid, &rr, off, row_i as i32)?;
            }
        }
        finish_rereads(sr);
        Ok(sr.bs.n_active > 0)
    }
}
pub unsafe extern "C" fn sift_f2_agg_fold_prepare(
    s: *mut CAggScan<'_>,
    views: *const CColView,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
) -> bool {
    let mut keep = false;
    unsafe {
        let Some(sr) = s.as_mut() else {
            return false;
        };
        let views = sr.columns(views);
        pg_global::call(|eb| {
            let res = fold_prepare_impl(sr, views, score, tid, part_gen, off, n).map(|v| keep = v);
            result_to_status(eb, res)
        });
    }
    keep
}
pub(crate) unsafe fn refuse_nans_impl(sr: &CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        for c in &*sr.cols {
            if !c.lane
                && c.attno != SIFT_AGG_SCORE_ATTNO
                && !c.jtype
                && c.cls != SAGG_C_DATUM
                && !c.nan_ok
                && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
            {
                sift_pg_base::pg::error::pg_try(|eb| {
                    leaf::preaggregate::agg_refuse_nan(
                        crate::common::host_arg(ptr::addr_of!(c.vec)),
                        crate::common::host_arg(ptr::addr_of!(sr.bs)),
                        eb,
                    )
                })?;
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_refuse_nans(s: *const CAggScan<'_>) {
    unsafe {
        let Some(sr) = s.as_ref() else {
            return;
        };
        pg_global::call(|eb| result_to_status(eb, refuse_nans_impl(sr)));
    }
}
