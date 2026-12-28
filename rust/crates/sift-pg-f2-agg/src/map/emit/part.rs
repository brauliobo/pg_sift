use crate::common::{err_failed, host_alloc_in};
use crate::consts::SIFT_DATEBIN_MONTH;
pub(crate) use crate::leaf::ops::{
    sift_pg_map_cell_counts_read, sift_pg_map_force_agg, sift_pg_map_gran_live_dirty,
    sift_pg_map_index_has_pred, sift_pg_map_list_len, sift_pg_map_part_open_desc,
    sift_pg_map_record_covers_offer, sift_pg_map_stored_implied_preds, sift_pg_map_stored_sort,
    sift_pg_map_veto_has_cost_exceeds,
};
pub(crate) use crate::leaf::pg_context::sift_r3_pg_mcxt_switch;
use crate::map::abi::{
    CMapCellCountsHdr, CMapCovReq, CMapPlanPredQuery, CMapPreagg, CMapPreaggStored,
    CMapStoredPartCache, SIFT_AGG_MAX_KEYS,
};
use crate::map::bound::{MapCdFilterRsArgs, map_cd_filter_rs};
use crate::map_helpers::{
    map_date_day_dim, map_ensure_part_exc, map_preagg_preferred, map_stored_slot,
};
use crate::preagg::dist::bind::sift_agg_preagg_find_cal_dim;
use crate::preagg::elem::dicts::sift_agg_preagg_fn_map;
use crate::preagg::elem::range::{
    SiftAggPreaggRangeMatchMonthArgs, sift_agg_preagg_range_match_month,
    sift_agg_preagg_range_month_aligned,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::source_preds::sift_rs_preagg_layout_cube_preds_ok;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SVEC_STRVIEW;
use sift_abi::handles::SiftDerivedListPart;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{SLUG_COL_DELTA, SLUG_COST_EXCEEDS, SLUG_NO_MATCHING_CUBE};
unsafe extern "C" {
    pub(crate) fn MemoryContextDeleteChildren(cx: *mut sift_abi::HostMemCtx);
}
pub(crate) use crate::common::sift_f2agg_mcxt_create;
pub(crate) use crate::leaf::pg_context::bms_free;
pub(crate) use sift_pg_base::pg::externs::{MemoryContextDelete, MemoryContextReset};
#[inline]
pub(crate) unsafe fn sift_derived_list_unlock(derived: *mut SiftDerivedListPart) {
    unsafe {
        sift_pg_f2_scope::preagg::lookup::orch::sift_derived_list_unlock(
            derived.cast_const().cast(),
        )
    };
}
#[inline]
pub(crate) unsafe fn sift_derived_list_close(derived: *mut SiftDerivedListPart) {
    unsafe { sift_pg_f2_scope::preagg::lookup::read_api::sift_derived_list_close(derived.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_pg_map_mcxt_reset(cx: *mut sift_abi::HostMemCtx, delete_children: bool) {
    unsafe {
        if delete_children {
            MemoryContextDeleteChildren(cx);
        }
        MemoryContextReset(cx);
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_map_derived_list_release(derived_ptr: &mut *mut c_void) {
    unsafe {
        let d = *derived_ptr;
        if !d.is_null() {
            sift_derived_list_unlock(d.cast());
            sift_derived_list_close(d.cast());
            *derived_ptr = ptr::null_mut();
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_map_bms_free(bms: *mut sift_abi::PgBitmapset) {
    unsafe { bms_free(bms) };
}
#[inline]
pub(crate) unsafe fn part_cache_drop_derived_rs(ce: *mut CMapStoredPartCache) {
    unsafe { sift_pg_map_derived_list_release(&mut (*ce).derived) };
}
pub(super) struct PreopenPrepRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) m: *mut CMapPreagg,
    pub(super) o: *const CSiftF2GranOffer,
    pub(super) stored_arg: *mut c_void,
    pub(super) ce: *mut CMapStoredPartCache,
    pub(super) rec: *const SiftDerivedRecord,
    pub(super) need_live_out: &'a0 mut bool,
    pub(super) slot_out: &'a1 mut u32,
    pub(super) cubes_out: &'a2 mut *const CSiftPreaggCubeDesc,
    pub(super) ncubes_out: &'a3 mut c_int,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn preopen_prep_rs(
    PreopenPrepRsArgs {
        m,
        o,
        stored_arg,
        ce,
        rec,
        need_live_out,
        slot_out,
        cubes_out,
        ncubes_out,
        err,
    }: PreopenPrepRsArgs<'_, '_, '_, '_>,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let stored = &mut *stored_arg.cast::<CMapPreaggStored>();
        let cer = &mut *ce;
        let (dgen, mut cd_bloom) = ((*rec).link.derived_gen, stored.att_bloom);
        let mut cd_inputs = stored.inputs;
        if !or.patch.is_null() {
            map_cd_filter_rs(MapCdFilterRsArgs {
                m,
                o,
                stored,
                cd: ptr::null(),
                pb: ptr::null(),
                att_bloom_out: &mut cd_bloom,
                inputs_out: &mut cd_inputs,
                err,
            });
            return_on_error!(err, false);
        }
        let nl = sift_pg_map_gran_live_dirty(stored_arg, rec, o, cd_bloom, cd_inputs, err);
        if cd_inputs != stored.inputs {
            sift_pg_map_bms_free(cd_inputs.cast_mut());
        }
        return_on_error!(err, false);
        *need_live_out = nl;
        if sift_pg_map_force_agg()
            || !mr.dim_ctx.has_mem_filter
            || dgen == 0
            || stored.plan_layout.ncubes <= 0
            || !sift_pg_map_record_covers_offer(stored_arg, rec, o)
            || (cer.derived_gen == dgen && cer.part_gen_cached != dgen)
        {
            return false;
        }
        if cer.part_gen_cached != dgen {
            part_cache_drop_derived_rs(ce);
            sift_pg_map_mcxt_reset(cer.cx.cast(), false);
            let old = sift_r3_pg_mcxt_switch(cer.cx.cast());
            let part =
                sift_pg_map_part_open_desc(stored.index, ptr::addr_of!((*rec).part).cast(), err);
            let counts = if !err_failed(err) {
                sift_pg_map_cell_counts_read(stored.index, part.cast(), err)
            } else {
                ptr::null_mut()
            };
            sift_r3_pg_mcxt_switch(old);
            return_on_error!(err, false);
            cer.part = part;
            cer.counts = counts;
            cer.part_gen_cached = dgen;
            cer.derived_gen = 0;
            cer.pb.pp = ptr::null();
        }
        if !cer.counts.is_null() {
            let hdr = &*cer.counts.cast::<CMapCellCountsHdr>();
            if c_int::from(hdr.ncubes) == stored.plan_layout.ncubes {
                let slot = map_stored_slot(rec, or.g);
                if slot < hdr.ngranules {
                    *slot_out = slot;
                    *cubes_out = stored.plan_layout.cube.as_ptr();
                    *ncubes_out = stored.plan_layout.ncubes;
                    return true;
                }
            }
        }
        false
    }
}
pub(crate) unsafe fn map_plan_calendar_ok_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        if mr.range_dim < 0 || or.gd.is_null() {
            return true;
        }
        let rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
        if rdim.is_null() || sift_agg_preagg_range_month_aligned(rdim.cast()) {
            return true;
        }
        let rmd = sift_agg_preagg_find_cal_dim(
            o,
            cd,
            mr.range_leaf,
            or.offer_leaf(mr.range_leaf),
            SIFT_DATEBIN_MONTH,
            0,
            true,
        );
        if rmd >= 0 && map_date_day_dim((*cd).dim_kind[rmd as usize]) {
            return true;
        }
        map_ensure_part_exc(&mut *m, o, err);
        return_on_error!(err, false);
        let mut nmatch = 0u32;
        let rpay = if mr.has_count_rows {
            mr.dist_rpay.as_ptr()
        } else {
            mr.rpay.as_ptr()
        };
        sift_agg_preagg_range_match_month(SiftAggPreaggRangeMatchMonthArgs {
            o,
            pcx: mr.pcx.cast(),
            dim: rdim.cast(),
            range_leaf: mr.range_leaf,
            cd,
            month_dim: rmd,
            pb: ptr::addr_of_mut!(mr.part_preds).cast(),
            distinct_pay: mr.has_count_rows,
            rpay,
            nkeys: (*mr.spec).nkeys,
            use_month_cells: ptr::null_mut(),
            match_rows: &mut mr.match_rows,
            match_cap: &mut mr.match_cap,
            nmatch: &mut nmatch,
        })
    }
}
pub(crate) unsafe fn map_plan_layout_preds_ok_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    layout: *const crate::map::abi::CMapBindLayout,
    implied: *const sift_abi::PgBitmapset,
    want_kind: c_int,
    reject_all_uncovered_without_zones: bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if layout.is_null() || (*layout).ncubes <= 0 {
            return false;
        }
        let mr = &mut *m;
        let q = CMapPlanPredQuery {
            layout,
            offer: o,
            _pad0: [0; 8],
            preds: (*mr.u).ps.pred,
            npred: (*mr.u).ps.npred,
            _pad1: [0; 4],
            implied,
            psets: mr.psets,
            want_kind,
            reject_all_uncovered_without_zones,
            _pad2: [0; 3],
            cube_ok: None,
            cube_arg: ptr::null_mut(),
        };
        let nc = (*layout).ncubes.min(48);
        for c in 0..nc {
            let cd = ptr::addr_of!((*layout).cube[c as usize]);
            if !map_plan_calendar_ok_rs(m, o, cd, err) {
                return_on_error!(err, false);
                continue;
            }
            if sift_rs_preagg_layout_cube_preds_ok(ptr::addr_of!(q).cast(), c) {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn map_stored_plan_preds_ok_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored_v: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let stored = &*stored_v.cast::<CMapPreaggStored>();
        if stored.plan_layout.ncubes <= 0 {
            return false;
        }
        let want_kind = if sift_agg_preagg_fn_map((*(*mr.spec).ext).elem.r#fn) {
            c_int::from(SIFT_PCUBE_ELEMENTS)
        } else {
            c_int::from(SIFT_PCUBE_KIND)
        };
        let (npred, preds) = ((*mr.u).ps.npred, (*mr.u).ps.pred);
        let mut implied: *mut sift_abi::PgBitmapset = ptr::null_mut();
        if npred > 0 && !or.rows_pass && sift_pg_map_index_has_pred(stored.index) {
            implied = sift_pg_map_stored_implied_preds(
                stored_v,
                or.rel,
                or.schema.cast(),
                preds.cast(),
                npred,
                err,
            );
            return_on_error!(err, false);
        }
        let ok =
            map_plan_layout_preds_ok_rs(m, o, &stored.plan_layout, implied, want_kind, false, err);
        if !implied.is_null() {
            sift_pg_map_bms_free(implied);
        }
        ok
    }
}
pub(crate) unsafe fn map_part_cache_at_rs(
    m: *mut CMapPreagg,
    stored: *mut c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> *mut CMapStoredPartCache {
    unsafe {
        let mr = &mut *m;
        if mr.part_cache.is_null() || idx < 0 || idx >= mr.part_cache_n {
            return ptr::null_mut();
        }
        let ce = mr.part_cache.add(idx as usize);
        if (*ce).cx.is_null() {
            let old = sift_r3_pg_mcxt_switch(mr.pcx.cast());
            (*ce).stored = stored;
            (*ce).rej_cube = -1;
            (*ce).cx =
                sift_f2agg_mcxt_create(mr.pcx.cast(), c"sift agg map stored part".as_ptr(), err)
                    .cast();
            sift_r3_pg_mcxt_switch(old);
        } else if (*ce).stored != stored {
            let cx = (*ce).cx;
            part_cache_drop_derived_rs(ce);
            sift_pg_map_mcxt_reset(cx.cast(), false);
            ptr::write_bytes(ce, 0, 1);
            (*ce).cx = cx;
            (*ce).stored = stored;
            (*ce).rej_cube = -1;
        }
        ce
    }
}
pub(crate) unsafe fn map_sort_stored_rs(
    m: *mut CMapPreagg,
    heap: *mut HostRel,
    base: *mut u8,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mr = &*m;
        let mut req_leaves = [0i32; SIFT_AGG_MAX_KEYS * 2 + 2];
        let mut req_is_str = [false; SIFT_AGG_MAX_KEYS * 2 + 2];
        let mut req_month_inv = [false; SIFT_AGG_MAX_KEYS * 2 + 2];
        let mut nreq = 0usize;
        for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
            req_leaves[nreq] = mr.dim_ctx.req[i].raw_leaf;
            req_is_str[nreq] = mr.dim_ctx.req[i].is_str;
            req_month_inv[nreq] = mr.dim_ctx.req[i].month_inv;
            nreq += 1;
        }
        let u = &*mr.u;
        if !(*mr.spec).scope_weights.is_null() && u.scope_col >= 0 {
            let scol = u.scope_col as usize;
            let leaf = (*u.cols.add(scol)).leaf;
            if leaf >= 0 {
                req_leaves[nreq] = leaf;
                req_is_str[nreq] = *(*u.pipe).r#type.add(scol) == SVEC_STRVIEW;
                req_month_inv[nreq] = false;
                nreq += 1;
            }
        }
        let rdim = if mr.range_dim >= 0 {
            (*u.pipe).dim[mr.range_dim as usize]
        } else {
            ptr::null()
        };
        let req = CMapCovReq {
            preds: u.ps.pred,
            npred: u.ps.npred,
            _pad0: [0; 4],
            req_leaves: req_leaves.as_ptr(),
            req_is_str: req_is_str.as_ptr(),
            req_month_inv: req_month_inv.as_ptr(),
            nreq: nreq as i32,
            range_leaf: mr.range_leaf,
            range_month_aligned: sift_agg_preagg_range_month_aligned(rdim.cast()),
            _pad1: [0; 3],
            month_leaf: mr.month_leaf,
            cal_stride: mr.cal_stride,
            cal_date_source: mr.cal_date_source,
            _pad2: [0; 7],
        };
        sift_pg_map_stored_sort(
            mr.stored.cast(),
            map_preagg_preferred(mr.spec),
            heap,
            base,
            &req,
            err,
        );
    }
}
pub(crate) unsafe fn map_bind_part_rs(
    mr: &mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let nstored =
            sift_pg_map_list_len(mr.stored.cast()) + sift_pg_map_list_len(mr.lazy_stored.cast());
        sift_pg_map_mcxt_reset(mr.pcx.cast(), true);
        sift_pg_map_mcxt_reset(mr.bcx, false);
        if nstored > 0 {
            let bytes = (nstored as usize) * core::mem::size_of::<CMapStoredPartCache>();
            mr.part_cache =
                host_alloc_in(mr.pcx.cast(), bytes, 8, true).cast::<CMapStoredPartCache>();
            if mr.part_cache.is_null() {
                let _ = err;
                return;
            }
            mr.part_cache_n = nstored;
        } else {
            mr.part_cache = ptr::null_mut();
            mr.part_cache_n = 0;
        }
        mr.cur_cache = ptr::null_mut();
        mr.match_rows = ptr::null_mut();
        mr.match_cap = 0;
        mr.part_bound = true;
        mr.part_exc_loaded = false;
        for i in 0..mr.zone_cache.len() {
            mr.zone_cache[i] = ptr::null();
            mr.zone_cache_leaf[i] = -1;
            mr.zone_cache_loaded[i] = false;
        }
        mr.bound = false;
        mr.part_rejected_mask = 0;
        mr.part_no_cube = false;
        mr.emb_checked = false;
        mr.emb_unusable = false;
        mr.part_gen = (*(*o).desc).part_gen;
        mr.part_preds = FromZeros::new_zeroed();
        mr.part_preds.nf_dim = -1;
        mr.part_preds.nf_want = 2;
    }
}
pub(crate) unsafe fn map_note_miss_rs(
    mr: &mut CMapPreagg,
    or: &CSiftF2GranOffer,
    miss_reason: *const c_char,
    miss_fixable: bool,
) {
    unsafe {
        let mut why = if !miss_reason.is_null() {
            miss_reason
        } else if !or.patch.is_null() {
            SLUG_COL_DELTA.as_ptr().cast::<c_char>()
        } else {
            SLUG_NO_MATCHING_CUBE.as_ptr().cast::<c_char>()
        };
        let fixable = if !miss_reason.is_null() {
            miss_fixable
        } else {
            or.patch.is_null()
        };
        let has_stored =
            !mr.stored.is_null() || !mr.lazy_stored.is_null() || (*mr.spec).derived_preagg != 0;
        if miss_reason.is_null()
            && mr.stored.is_null()
            && mr.lazy_stored.is_null()
            && !(*mr.spec).derived_list_veto.is_null()
            && sift_pg_map_veto_has_cost_exceeds((*mr.spec).derived_list_veto.cast())
        {
            why = SLUG_COST_EXCEEDS.as_ptr().cast::<c_char>();
        }
        crate::preagg::core::sift_preagg_note_miss(
            mr.misses.as_mut_ptr().cast(),
            or.rel.cast(),
            why,
            fixable,
        );
        let cov = &mut (*(*mr.u).stats).coverage;
        if has_stored {
            cov.residual += 1;
        }
        let is_cost = CStr::from_ptr(why).to_bytes() == b"cube_cost_exceeds_raw";
        if (has_stored || is_cost) && cov.reason[0] == 0 {
            let src = CStr::from_ptr(why).to_bytes();
            let n = src.len().min(cov.reason.len() - 1);
            for (i, &b) in src[..n].iter().enumerate() {
                cov.reason[i] = b as c_char;
            }
            cov.reason[n] = 0;
        }
    }
}
