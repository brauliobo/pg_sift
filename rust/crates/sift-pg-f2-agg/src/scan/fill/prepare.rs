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
unsafe fn bq_filter_batch(bq: *mut core::ffi::c_void, s: *mut CAggScan) -> Result<(), SiftError> {
    sift_pg_base::pg::error::pg_try(|eb| unsafe {
        leaf::preaggregate::agg_bq_filter(bq, (&raw mut (*s).bs).cast(), eb)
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
        let ncols = sr.ncols.max(0) as usize;
        if !sr.cur_batch.is_null() && (*sr.cur_batch).load_leaves.is_some() {
            for (i, c) in sift_pg_base::guard::opt_slice(sr.cols, ncols)
                .iter()
                .enumerate()
            {
                if !c.lane
                    && c.stage == stage
                    && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
                {
                    ensure_col_leaves_impl(s, i as i32, mask, stage == SAGG_STAGE_ARG)?;
                }
            }
        }
        for (i, c) in sift_pg_base::guard::opt_slice(sr.cols, ncols)
            .iter()
            .enumerate()
        {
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
        let all = (*s).bs;
        let res = (|| -> Result<(), SiftError> {
            if !(*s).bq.is_null() {
                bq_filter_batch((*s).bq, s)?;
            }
            derive_columns_impl(s)?;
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
                        fvecs,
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
                                p as i32,
                                fvecs,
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
            Ok(())
        })();
        (*s).bs = all;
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
        let all = (*s).bs;
        let mut gone = [0u64; VEC_WORDS];
        let nw = (n as usize).div_ceil(64).min(VEC_WORDS);
        let res = (|| -> Result<(), SiftError> {
            for (w, gword) in gone.iter_mut().enumerate().take(nw) {
                let mut bits = (*r).rows[w];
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
        (*s).bs = all;
        res?;
        let left = mask_andnot_popcount(&mut (*s).bs.mask, &gone, n as usize);
        (*s).bs.n_active = left as u16;
        (*s).bs.all_active = left == n as u32;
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
        let sr = &mut *s;
        let mut raises: *mut *mut u64 = ptr::null_mut();
        let (mut uncast_bs, mut join_filled) = (sr.bs, false);
        if !sr.batch_cx.is_null() {
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(sr.batch_cx, eb))?;
        }
        sr.read_again.fill(0);
        sr.doc_cache = ptr::null_mut();
        sr.doc_cache_n = 0;
        sr.doc_cache_cap = 0;
        sr.doc_cache_has_tid = false;
        let finish_rereads = |sc: *mut CAggScan| {
            let cnt = popcount_mask_rows(&(*sc).read_again, nu);
            (*(*sc).stats).heap_reread_rows += cnt;
        };
        let run_stage = |stage: u8, raises_ptr: &mut *mut *mut u64| -> Result<(), SiftError> {
            let mptr = (*s).bs.mask.as_ptr();
            let act = c_int::from((*s).bs.n_active);
            fill_stage_cols(
                s, stage, views, tid, score, part_gen, off, n, mptr, act, raises_ptr,
            )
        };
        if !(*s).bq_uncast.is_null() {
            run_stage(SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            bq_filter_batch((*s).bq_uncast, s)?;
            uncast_bs = (*s).bs;
            if (*s).bs.n_active == 0 {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(s);
                return Ok(false);
            }
        }
        let cut_equi = !(*s).bq.is_null()
            && !(*s).pipe.is_null()
            && !(*(*s).spec).ext.is_null()
            && (*(*(*s).spec).ext).cut_equi_only;
        if cut_equi {
            if (*s).bq_uncast.is_null() {
                run_stage(SAGG_STAGE_UNCAST_WHERE, &mut raises)?;
            }
            run_stage(SAGG_STAGE_JOIN, &mut raises)?;
            join_filled = true;
            if !cut_equi_filter_impl(s, n)? {
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(s);
                return Ok(false);
            }
            uncast_bs = (*s).bs;
        }
        if !(*s).bq.is_null() {
            run_stage(SAGG_STAGE_WHERE, &mut raises)?;
            bq_filter_batch((*s).bq, s)?;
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
                        raise_at_impl(s, views, tid, &rr, off, row_i as i32)?;
                    }
                }
                sift_pg_sf_stat_op(0, SIFT_EL_REJECTED_GRANULES_SKIPPED, 1, 0);
                finish_rereads(s);
                return Ok(false);
            }
        }
        if !join_filled {
            run_stage(SAGG_STAGE_JOIN, &mut raises)?;
        }
        run_stage(SAGG_STAGE_GROUP_FILTER, &mut raises)?;
        if (*s).has_gated_args && !(*s).gate_clause.is_null() {
            let spec = &*(*s).spec;
            let fvec = spec_fvec(spec);
            for f in 0..(spec.nfcols.max(0) as usize) {
                let drv = spec.fcol[f].derive;
                if drv > 0 {
                    sift_pg_base::pg::error::pg_try(|eb| {
                        leaf::preaggregate::agg_derived_eval(
                            (*s).derived.add((drv - 1) as usize).cast(),
                            ptr::addr_of_mut!((*s).bs).cast(),
                            eb,
                        )
                    })?;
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
                        (*s).argvec.add(fvec),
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
                        let buf = call_eb(|eb| ensure_col_buf(s, c, &mut *eb))?;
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
                        s,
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
                    let bm = (*s).bs.mask.as_ptr();
                    let ba = c_int::from((*s).bs.n_active);
                    ensure_col_leaves_impl(s, i as i32, bm, true)?;
                    fill_one_col_impl(
                        s,
                        i as i32,
                        views,
                        tid,
                        score,
                        part_gen,
                        off,
                        n,
                        bm,
                        ba,
                        &mut raises,
                    )?;
                }
            }
        } else {
            run_stage(SAGG_STAGE_ARG, &mut raises)?;
        }
        if !raises.is_null() {
            if ((*s).pipe.is_null() || (*s).emit.is_some()) && !(*s).gate_clause.is_null() {
                gate_raises_impl(s, raises)?;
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
            let (kept_mask, uncast_mask) = (rr.kept.mask, rr.uncast.mask);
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
                pipe_raises_impl(s, views, tid, &rr, off, n)?;
            } else if let Some(row_i) = first_set_row(&rr.rows, nu) {
                raise_at_impl(s, views, tid, &rr, off, row_i as i32)?;
            }
        }
        finish_rereads(s);
        Ok((*s).bs.n_active > 0)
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
        for i in 0..(sr.ncols.max(0) as usize) {
            let c = &*sr.cols.add(i);
            if !c.lane
                && c.attno != SIFT_AGG_SCORE_ATTNO
                && !c.jtype
                && c.cls != SAGG_C_DATUM
                && !c.nan_ok
                && !col_is_elided(c.non_filter_use, c.fclause_reads, sr.batch_filter_all_true)
            {
                sift_pg_base::pg::error::pg_try(|eb| {
                    leaf::preaggregate::agg_refuse_nan(
                        ptr::addr_of!(c.vec).cast_mut().cast(),
                        ptr::addr_of!(sr.bs).cast_mut().cast(),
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
