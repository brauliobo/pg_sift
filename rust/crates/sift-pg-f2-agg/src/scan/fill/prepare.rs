use super::scan::derive_columns_impl;
use super::{
    CAggRaises, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_EL_FILTER_GATED_SKIPS,
    SIFT_EL_REJECTED_GRANULES_SKIPPED, ensure_col_buf, ensure_col_leaves_impl, fill_one_col_impl,
    fill_scan_tidvec, raise_at_impl, spec_fvec,
};
use crate::common::{call_eb, result_to_status};
use crate::scan::fill::pg_scan::{
    sift_host_pg_mcxt_reset, sift_pg_sf_quals_read, sift_pg_sf_stat_op,
};
use crate::scan::fill::scan::filter::{cut_equi_filter_impl, pipe_raise_row_impl};
use crate::source::pred::CColView;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_C_DATUM;
use sift_f2_agg::scan::fill_engine::{
    SAGG_STAGE_ARG, SAGG_STAGE_GROUP_FILTER, SAGG_STAGE_JOIN, SAGG_STAGE_UNCAST_WHERE,
    SAGG_STAGE_WHERE, aggregate_raise_masks, col_is_elided, col_only_gated, first_set_row,
};
use sift_f2_agg::scan::fill_vec::{mask_andnot_popcount, popcount_mask_rows};
use sift_host::SiftError;
use sift_pg_agg_exec::filter_eval::{sift_clause_pred_reach, sift_clause_union_rows};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_WORDS;
#[inline]
unsafe fn bq_filter_batch(bq: *mut core::ffi::c_void, s: &mut CAggScan) -> Result<(), SiftError> {
    sift_pg_base::pg::error::pg_try(|eb| unsafe {
        leaf::preaggregate::agg_bq_filter(bq, (&raw mut s.bs).cast(), eb)
    })
}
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
) -> Result<(), SiftError> {
    unsafe {
        let sr = &*s;
        let cols = opt_slice(sr.cols, sr.ncols.max(0) as usize);
        if sr.cur_batch.as_ref().is_some_and(|b| b.load_leaves.is_some()) {
            for (i, c) in cols.iter().enumerate() {
                if !c.lane
                    && c.stage == stage
                    && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
                {
                    ensure_col_leaves_impl(s, i as i32, mask, stage == SAGG_STAGE_ARG)?;
                }
            }
        }
        for (i, c) in cols.iter().enumerate() {
            if !c.lane
                && c.stage == stage
                && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
            {
                fill_one_col_impl(
                    s, i as i32, views, tid, score, part_gen, off, n, mask, active, raises,
                )?;
            }
        }
        Ok(())
    }
}
unsafe fn gate_raises_impl(s: *mut CAggScan, raises: *const *mut u64) -> Result<(), SiftError> {
    unsafe {
        let all = (&*s).bs;
        let res = (|| -> Result<(), SiftError> {
            let bq = (&*s).bq;
            if !bq.is_null() {
                bq_filter_batch(bq, &mut *s)?;
            }
            derive_columns_impl(s)?;
            let sr = &*s;
            let spec = &*sr.spec;
            let fvec = spec_fvec(spec);
            let fvecs_ptr = sr.argvec.add(fvec);
            let fvecs = opt_slice(fvecs_ptr, spec.nfcols.max(0) as usize);
            let cols = opt_slice(sr.cols, sr.ncols.max(0) as usize);
            let clauses = opt_slice(sr.gate_clause, spec.nfilters.max(0) as usize);
            for (&rk, c) in opt_slice(raises, cols.len()).iter().zip(cols) {
                if rk.is_null()
                    || !col_only_gated(c.gates, c.fcol_used, c.ungated, c.jmember, c.json, c.jtype)
                {
                    continue;
                }
                let mut keep = [0u64; VEC_WORDS];
                if c.gates != 0 {
                    sift_clause_union_rows(
                        sr.gate_clause,
                        fvecs_ptr,
                        u32::from(sr.bs.n_raw),
                        sr.bs.mask.as_ptr(),
                        c.gates,
                        sr.batch_filter_all_true,
                        keep.as_mut_ptr(),
                    );
                }
                if c.fcol_used {
                    let mut bits = [0u64; VEC_WORDS];
                    for cl in clauses {
                        for p in 0..(cl.npred.max(0) as usize) {
                            let pv = cl.pred[p].vec;
                            if pv < 0
                                || fvecs.get(pv as usize).copied()
                                    != Some(ptr::addr_of!(c.vec).cast_mut())
                            {
                                continue;
                            }
                            sift_clause_pred_reach(
                                cl,
                                p as i32,
                                fvecs_ptr,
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
                for (rw, kw) in opt_slice_mut(rk, VEC_WORDS).iter_mut().zip(keep) {
                    *rw &= kw;
                }
            }
            Ok(())
        })();
        (&mut *s).bs = all;
        res
    }
}
pub(crate) unsafe fn pipe_raises_impl(
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    n: c_int,
) -> Result<(), SiftError> {
    if s.is_null() || r.is_null() || n < 0 {
        return Ok(());
    }
    unsafe {
        let rr = &*r;
        let all = (&*s).bs;
        let mut gone = [0u64; VEC_WORDS];
        let nw = (n as usize).div_ceil(64).min(VEC_WORDS);
        let res = (|| -> Result<(), SiftError> {
            for (w, gword) in gone.iter_mut().enumerate().take(nw) {
                let mut bits = rr.rows[w];
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let i = (w * 64 + b) as i32;
                    if pipe_raise_row_impl(s, views, tid, r, off, n, i)? {
                        *gword |= 1u64 << b;
                    }
                }
            }
            Ok(())
        })();
        let sr = &mut *s;
        sr.bs = all;
        res?;
        let left = mask_andnot_popcount(&mut sr.bs.mask, &gone, n as usize);
        sr.bs.n_active = left as u16;
        sr.bs.all_active = left == n as u32;
        Ok(())
    }
}
pub(crate) unsafe fn fold_prepare_impl(
    s: *mut CAggScan,
    views: *const CColView,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
) -> Result<bool, SiftError> {
    if s.is_null() || n < 0 {
        return Ok(false);
    }
    let nu = n as usize;
    unsafe {
        let mut raises: *mut *mut u64 = ptr::null_mut();
        let (mut uncast_bs, mut join_filled, bq_uncast, bq, pipe, emit, rows, spec_ptr, gate_clause, has_gated_args, ncols) = {
            let sr = &mut *s;
            if !sr.batch_cx.is_null() {
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(sr.batch_cx, eb))?;
            }
            sr.read_again.fill(0);
            sr.doc_cache = ptr::null_mut();
            sr.doc_cache_n = 0;
            sr.doc_cache_cap = 0;
            sr.doc_cache_has_tid = false;
            (
                sr.bs,
                false,
                sr.bq_uncast,
                sr.bq,
                sr.pipe,
                sr.emit,
                sr.rows,
                sr.spec,
                sr.gate_clause,
                sr.has_gated_args,
                sr.ncols.max(0) as usize,
            )
        };
        let finish_rereads = |sc: &CAggScan| {
            let cnt = popcount_mask_rows(&sc.read_again, nu);
            (&mut *sc.stats).heap_reread_rows += cnt;
        };
        let run_stage = |s: *mut CAggScan, stage: u8, raises_ptr: &mut *mut *mut u64| -> Result<(), SiftError> {
            let sr = &*s;
            fill_stage_cols(
                s,
                stage,
                views,
                tid,
                score,
                part_gen,
                off,
                n,
                sr.bs.mask.as_ptr(),
                c_int::from(sr.bs.n_active),
                raises_ptr,
            )
        };
        if !bq_uncast.is_null() {
            run_stage(s, SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            bq_filter_batch(bq_uncast, &mut *s)?;
            uncast_bs = (&*s).bs;
            if uncast_bs.n_active == 0 {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(&*s);
                return Ok(false);
            }
        }
        let cut_equi = !bq.is_null()
            && !pipe.is_null()
            && spec_ptr
                .as_ref()
                .and_then(|sp| sp.ext.as_ref())
                .is_some_and(|ex| ex.cut_equi_only);
        if cut_equi {
            if bq_uncast.is_null() {
                run_stage(s, SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            }
            run_stage(s, SAGG_STAGE_JOIN, &mut raises)?;
            join_filled = true;
            if !cut_equi_filter_impl(s, n)? {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(&*s);
                return Ok(false);
            }
            uncast_bs = (&*s).bs;
        }
        if !bq.is_null() {
            run_stage(s, SAGG_STAGE_WHERE, &mut raises)?;
            bq_filter_batch(bq, &mut *s)?;
            if (&*s).bs.n_active == 0 {
                if !raises.is_null() {
                    let sr = &*s;
                    let mut rr = CAggRaises {
                        cols: raises,
                        _pad0: [0; 56],
                        kept: sr.bs,
                        uncast: uncast_bs,
                        rows: [0; VEC_WORDS],
                        r#where: [0; VEC_WORDS],
                    };
                    let raises_s = opt_slice(raises, ncols);
                    let cols = opt_slice(sr.cols, ncols);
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
                        raise_at_impl(s, views, tid, &rr, off, row_i as i32)?;
                    }
                }
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(&*s);
                return Ok(false);
            }
        }
        if !join_filled {
            run_stage(s, SAGG_STAGE_JOIN, &mut raises)?;
        }
        run_stage(s, SAGG_STAGE_GROUP_FILTER, &mut raises)?;
        if has_gated_args && !gate_clause.is_null() {
            let spec = &*spec_ptr;
            let fvec = spec_fvec(spec);
            let derived = (&*s).derived;
            for f in 0..(spec.nfcols.max(0) as usize) {
                let drv = spec.fcol[f].derive;
                if drv > 0 {
                    sift_pg_base::pg::error::pg_try(|eb| {
                        leaf::preaggregate::agg_derived_eval(
                            derived.add((drv - 1) as usize).cast(),
                            (&raw mut (&mut *s).bs).cast(),
                            eb,
                        )
                    })?;
                }
            }
            let (cols_ptr, argvec_f) = {
                let sr = &*s;
                (sr.cols, sr.argvec.add(fvec))
            };
            for i in 0..ncols {
                let c = cols_ptr.add(i);
                let (lane, stage, gates, ungated) = {
                    let cr = &*c;
                    (cr.lane, cr.stage, cr.gates, cr.ungated)
                };
                if lane || stage != SAGG_STAGE_ARG {
                    continue;
                }
                if gates != 0 && !ungated {
                    let mut gated = [0u64; VEC_WORDS];
                    {
                        let sr = &*s;
                        sift_clause_union_rows(
                            gate_clause,
                            argvec_f,
                            u32::from(sr.bs.n_raw),
                            sr.bs.mask.as_ptr(),
                            gates,
                            sr.batch_filter_all_true,
                            gated.as_mut_ptr(),
                        );
                    }
                    let gcnt = popcount_mask_rows(&gated, nu) as u32;
                    if gcnt == 0 {
                        sift_pg_sf_stat_op(0, SIFT_EL_FILTER_GATED_SKIPS, 1, 0);
                        let buf = call_eb(|eb| ensure_col_buf(s, c, &mut *eb))?;
                        let cr = &mut *c;
                        cr.valid.fill(0);
                        cr.vec.data = buf.cast();
                        cr.vec.valid = cr.valid.as_mut_ptr();
                        cr.vec.nan = ptr::null_mut();
                        cr.vec.all_valid = false;
                        cr.vec.len = nu as u16;
                        cr.vec.dense = true;
                        cr.vec.sel = ptr::null_mut();
                        continue;
                    }
                    ensure_col_leaves_impl(s, i as i32, gated.as_ptr(), true)?;
                    fill_one_col_impl(
                        s, i as i32, views, tid, score, part_gen, off, n, gated.as_ptr(),
                        gcnt as i32, &mut raises,
                    )?;
                } else {
                    let (bm, ba) = {
                        let sr = &*s;
                        (sr.bs.mask.as_ptr(), c_int::from(sr.bs.n_active))
                    };
                    ensure_col_leaves_impl(s, i as i32, bm, true)?;
                    fill_one_col_impl(
                        s, i as i32, views, tid, score, part_gen, off, n, bm, ba, &mut raises,
                    )?;
                }
            }
        } else {
            run_stage(s, SAGG_STAGE_ARG, &mut raises)?;
        }
        if !raises.is_null() {
            if (pipe.is_null() || emit.is_some()) && !gate_clause.is_null() {
                gate_raises_impl(s, raises)?;
            }
            let sr = &*s;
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
            let cols = opt_slice(sr.cols, ncols);
            aggregate_raise_masks(
                nu,
                ncols,
                false,
                &mut rr.rows,
                Some(&mut rr.r#where),
                |k| {
                    let rk = raises_s[k];
                    if rk.is_null() {
                        return None;
                    }
                    let is_w = !bq.is_null() && sift_pg_sf_quals_read(sr, &cols[k]);
                    let mut rm = [0u64; VEC_WORDS];
                    rm.copy_from_slice(opt_slice(rk, VEC_WORDS));
                    let cm = if bq.is_null() || is_w {
                        uncast_mask
                    } else {
                        kept_mask
                    };
                    Some((is_w, rm, cm))
                },
            );
            if !pipe.is_null() && emit.is_none() {
                if !rows.is_null() {
                    fill_scan_tidvec(s, tid, off as usize, nu);
                }
                pipe_raises_impl(s, views, tid, &rr, off, n)?;
            } else if let Some(row_i) = first_set_row(&rr.rows, nu) {
                raise_at_impl(s, views, tid, &rr, off, row_i as i32)?;
            }
        }
        let sr = &*s;
        finish_rereads(sr);
        Ok(sr.bs.n_active > 0)
    }
}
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
    unsafe {
        pg_global::call(|eb| {
            let res = fold_prepare_impl(s, views, score, tid, part_gen, off, n).map(|v| keep = v);
            result_to_status(eb, res)
        });
    }
    keep
}
pub(crate) unsafe fn refuse_nans_impl(s: *const CAggScan) -> Result<(), SiftError> {
    if s.is_null() {
        return Ok(());
    }
    unsafe {
        let sr = &*s;
        for c in opt_slice(sr.cols, sr.ncols.max(0) as usize) {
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
pub unsafe extern "C" fn sift_f2_agg_refuse_nans(s: *const CAggScan) {
    unsafe {
        pg_global::call(|eb| result_to_status(eb, refuse_nans_impl(s)));
    }
}
