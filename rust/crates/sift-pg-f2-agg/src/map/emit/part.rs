use crate::common::call_eb;
use crate::consts::SIFT_DATEBIN_MONTH;
pub(crate) use crate::leaf::ops::{
    sift_pg_map_cell_counts_read, sift_pg_map_force_agg, sift_pg_map_gran_live_dirty, sift_pg_map_index_has_pred,
    sift_pg_map_list_len, sift_pg_map_part_open_desc, sift_pg_map_record_covers_offer,
    sift_pg_map_stored_implied_preds, sift_pg_map_veto_has_cost_exceeds,
};
use crate::map::abi::BoundAggs;
use crate::map::abi::{CMapCellCountsHdr, CMapPreagg, CMapStoredPartCache, CSiftPreaggStored, SIFT_AGG_MAX_KEYS};
use crate::map::bound::map_cd_filter_rs;
use crate::map_helpers::{map_date_day_dim, map_ensure_part_exc, map_preagg_preferred, map_stored_slot};
use crate::preagg::core::abi::CSiftPreaggCovReq;
use crate::preagg::core::misses::Miss;
use crate::preagg::core::source_ledger::stored_sort;
use crate::preagg::dist::bind::sift_agg_preagg_find_cal_dim;
use crate::preagg::elem::dicts::sift_agg_preagg_fn_map;
use crate::preagg::elem::range::{MatchRows, match_periods, whole_months};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::source_preds::PlanPredQuery;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_agg::map_preagg::contract_emit::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND};
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{SLUG_COL_DELTA, SLUG_COST_EXCEEDS, SLUG_NO_MATCHING_CUBE};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::host::SiftDerivedListPart;
unsafe extern "C" {
    pub(crate) fn MemoryContextDeleteChildren(cx: *mut sift_abi::HostMemCtx);
}
pub(crate) use crate::common::sift_f2agg_mcxt_create;
pub(crate) use crate::leaf::pg_context::bms_free;
pub(crate) use sift_pg_base::pg::externs::{MemoryContextDelete, MemoryContextReset};
#[inline]
pub(crate) unsafe fn sift_derived_list_unlock(derived: *mut SiftDerivedListPart) {
    unsafe { sift_pg_f2_scope::preagg::lookup::orch::sift_derived_list_unlock(derived.cast_const().cast()) };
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
pub(crate) unsafe fn sift_pg_map_derived_list_release(derived_ptr: &mut *mut SiftDerivedListPart) {
    unsafe {
        let d = *derived_ptr;
        if !d.is_null() {
            sift_derived_list_unlock(d);
            sift_derived_list_close(d);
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
pub(super) unsafe fn preopen_prep_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    stored_arg: *mut CSiftPreaggStored,
    ce: *mut CMapStoredPartCache,
    rec: *const SiftDerivedRecord,
    need_live_out: &mut bool,
    slot_out: &mut u32,
    cubes_out: &mut *const CSiftPreaggCubeDesc,
    ncubes_out: &mut c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let stored = &mut *stored_arg;
        let cer = &mut *ce;
        let dgen = (*rec).link.derived_gen;
        let (cd_bloom, cd_inputs) =
            if !or.has_patch() { (stored.att_bloom, stored.inputs) } else { map_cd_filter_rs(mr, or, stored, None)? };
        let nl = sift_pg_map_gran_live_dirty(stored_arg, rec, or, cd_bloom, cd_inputs)?;
        if cd_inputs != stored.inputs {
            sift_pg_map_bms_free(cd_inputs.cast_mut());
        }
        *need_live_out = nl;
        if sift_pg_map_force_agg()
            || !mr.dim_ctx.has_mem_filter
            || dgen == 0
            || stored.plan_layout.ncubes <= 0
            || !sift_pg_map_record_covers_offer(stored_arg, rec, or)
            || (cer.derived_gen == dgen && cer.part_gen_cached != dgen)
        {
            return Ok(false);
        }
        if cer.part_gen_cached != dgen {
            part_cache_drop_derived_rs(ce);
            sift_pg_map_mcxt_reset(cer.cx.cast(), false);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cer.cx.cast());
            let part = sift_pg_map_part_open_desc(stored.index, ptr::addr_of!((*rec).part).cast())?;
            let counts = sift_pg_map_cell_counts_read(stored.index, part.cast())?;
            drop(_old_mcxt);
            cer.part = part;
            cer.counts = counts;
            cer.part_gen_cached = dgen;
            cer.derived_gen = 0;
            cer.pb.pp = ptr::null();
        }
        if !cer.counts.is_null() {
            let hdr = &*cer.counts.cast::<CMapCellCountsHdr>();
            if c_int::from(hdr.ncubes) == stored.plan_layout.ncubes {
                let slot = map_stored_slot(rec.as_ref(), or.g());
                if slot < hdr.ngranules {
                    *slot_out = slot;
                    *cubes_out = stored.plan_layout.cube.as_ptr();
                    *ncubes_out = stored.plan_layout.ncubes;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn map_plan_calendar_ok_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if mr.range_dim < 0 || !or.gd().is_some() {
            return Ok(true);
        }
        let rdim = mr.run.dim(mr.range_dim);
        if whole_months(rdim) {
            return Ok(true);
        }
        let rmd =
            sift_agg_preagg_find_cal_dim(or, cd, mr.range_leaf, or.leaf(mr.range_leaf), SIFT_DATEBIN_MONTH, 0, true);
        if rmd >= 0 && map_date_day_dim(cd.dim_kind[rmd as usize]) {
            return Ok(true);
        }
        map_ensure_part_exc(mr, or)?;
        let distinct = mr.has_count_rows.then(|| &mr.dist_rpay[..mr.run.nkeys()]);
        let (cx, pb, rows) = (mr.pcx.cast(), &mut mr.part_preds, &mut mr.match_rows);
        Ok(match_periods(or, cx, rdim, mr.range_leaf, cd, rmd, pb, distinct, rows)?.is_some())
    }
}
pub(crate) unsafe fn map_plan_layout_preds_ok_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    layout: *const crate::map::abi::CSiftPreaggBindLayout,
    implied: *const sift_abi::PgBitmapset,
    want_kind: c_int,
    reject_all_uncovered_without_zones: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(lay) = layout.as_ref() else {
            return Ok(false);
        };
        if lay.ncubes <= 0 {
            return Ok(false);
        }
        let preds = mr.run.preds();
        let q = PlanPredQuery {
            offer: Some(o),
            columns: &[],
            preds,
            implied,
            psets: mr.psets.cast(),
            want_kind: u8::try_from(want_kind).ok(),
            reject_all_uncovered_without_zones,
        };
        for cd in crate::map_helpers::layout_cubes(lay) {
            if !map_plan_calendar_ok_rs(mr, o, cd)? {
                continue;
            }
            if q.answers(cd) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn map_stored_plan_preds_ok_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    stored_v: *const CSiftPreaggStored,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let stored = &*stored_v;
        if stored.plan_layout.ncubes <= 0 {
            return Ok(false);
        }
        let want_kind = if sift_agg_preagg_fn_map((*mr.run.spec().ext).elem.r#fn) {
            c_int::from(SIFT_PCUBE_ELEMENTS)
        } else {
            c_int::from(SIFT_PCUBE_KIND)
        };
        let (npred, preds) = (mr.run.npred(), mr.run.preds().as_ptr());
        let mut implied: *mut sift_abi::PgBitmapset = ptr::null_mut();
        if npred > 0 && !or.rows_pass() && sift_pg_map_index_has_pred(stored.index) {
            implied = sift_pg_map_stored_implied_preds(stored_v, or.rel(), or.schema_ptr(), preds.cast(), npred)?;
        }
        let ok = map_plan_layout_preds_ok_rs(mr, or, &stored.plan_layout, implied, want_kind, false)?;
        if !implied.is_null() {
            sift_pg_map_bms_free(implied);
        }
        Ok(ok)
    }
}
pub(crate) unsafe fn map_part_cache_at_rs(
    mr: &mut CMapPreagg<'_>,
    stored: *mut CSiftPreaggStored,
    idx: c_int,
) -> Result<*mut CMapStoredPartCache, sift_host::SiftError> {
    unsafe {
        if mr.part_cache.is_null() || idx < 0 || idx >= mr.part_cache_n {
            return Ok(ptr::null_mut());
        }
        let ce = mr.part_cache.add(idx as usize);
        let cer = &mut *ce;
        if cer.cx.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mr.pcx.cast());
            cer.stored = stored;
            cer.rej_cube = -1;
            cer.cx =
                call_eb(|eb| sift_f2agg_mcxt_create(mr.pcx.cast(), c"sift agg map stored part".as_ptr(), eb))?.cast();
            drop(_old_mcxt);
        } else if cer.stored != stored {
            let cx = cer.cx;
            part_cache_drop_derived_rs(ce);
            sift_pg_map_mcxt_reset(cx.cast(), false);
            sift_pg_base::guard::opt_slice_mut(ce.cast::<u8>(), size_of::<CMapStoredPartCache>()).fill(0);
            let cer = &mut *ce;
            cer.cx = cx;
            cer.stored = stored;
            cer.rej_cube = -1;
        }
        Ok(ce)
    }
}
pub(crate) unsafe fn map_sort_stored_rs(
    mr: &mut CMapPreagg<'_>,
    heap: *mut HostRel,
    base: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
        let u = mr.run;
        if !mr.run.spec().scope_weights.is_null() && u.scope_leaf() >= 0 {
            req_leaves[nreq] = u.scope_leaf();
            req_is_str[nreq] = u.scope_is_text();
            nreq += 1;
        }
        let req = CSiftPreaggCovReq {
            preds: u.preds().as_ptr(),
            npred: u.npred(),
            _pad0: 0,
            req_leaves: req_leaves.as_ptr(),
            req_is_str: req_is_str.as_ptr(),
            req_month_inv: req_month_inv.as_ptr(),
            nreq: nreq as i32,
            range_leaf: mr.range_leaf,
            range_month_aligned: mr.range_dim < 0 || whole_months(u.dim(mr.range_dim)),
            _pad1: [0; 3],
            month_leaf: mr.month_leaf,
            cal_stride: mr.cal_stride,
            cal_date_source: mr.cal_date_source,
            _pad2: [0; 7],
        };
        stored_sort(mr.stored.cast(), map_preagg_preferred(mr.run.spec()), heap, base.cast(), &req)
    }
}
pub(crate) unsafe fn map_bind_part_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nstored = sift_pg_map_list_len(mr.stored.cast::<sift_abi::PgList>().as_ref())
            + sift_pg_map_list_len(mr.lazy_stored.cast::<sift_abi::PgList>().as_ref());
        sift_pg_map_mcxt_reset(mr.pcx.cast(), true);
        sift_pg_map_mcxt_reset(mr.bcx, false);
        if nstored > 0 {
            let bytes = (nstored as usize) * core::mem::size_of::<CMapStoredPartCache>();
            mr.part_cache = palloc_aligned_in_checked(mr.pcx.cast(), bytes, 8, true)?.cast::<CMapStoredPartCache>();

            mr.part_cache_n = nstored;
        } else {
            mr.part_cache = ptr::null_mut();
            mr.part_cache_n = 0;
        }
        mr.cur_cache = ptr::null_mut();
        mr.match_rows = MatchRows::EMPTY;
        mr.pb.aggs = BoundAggs::EMPTY;
        mr.part_bound = true;
        mr.part_exc_loaded = false;
        mr.zones.clear();
        mr.bound = false;
        mr.part_rejected_mask = 0;
        mr.part_no_cube = false;
        mr.emb_checked = false;
        mr.emb_unusable = false;
        mr.part_gen = o.read_gen();
        mr.part_preds = FromZeros::new_zeroed();
        mr.part_preds.nf_dim = -1;
        mr.part_preds.nf_want = 2;
        Ok(())
    }
}
pub(crate) unsafe fn map_note_miss_rs(mr: &mut CMapPreagg<'_>, or: &GranuleOffer<'_>, miss: Option<Miss>) {
    unsafe {
        let patched = or.has_patch();
        let spec = mr.run.spec();
        let no_stored = mr.stored.is_null() && mr.lazy_stored.is_null();
        let miss = miss.unwrap_or_else(|| {
            let veto = spec.derived_list_veto;
            let slug = if no_stored && !veto.is_null() && sift_pg_map_veto_has_cost_exceeds(veto.cast()) {
                SLUG_COST_EXCEEDS
            } else if patched {
                SLUG_COL_DELTA
            } else {
                SLUG_NO_MATCHING_CUBE
            };
            Miss { slug, fixable: !patched }
        });
        mr.misses.note(or.rel().cast::<HostRel>().as_ref(), miss);
        let has_stored = !no_stored || spec.derived_preagg != 0;
        if has_stored {
            mr.run.note_residual();
        }
        if has_stored || miss.slug == SLUG_COST_EXCEEDS {
            mr.run.note_reason(miss.slug);
        }
    }
}
