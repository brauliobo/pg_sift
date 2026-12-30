use super::abi::{
    ACCESS_SHARE_LOCK, CSiftDerivedBase, CSiftPreaggCovReq, CSiftPreaggStored, SEC_DELVEC,
    SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV,
    SIFT_DERIVED_READY, SIFT_PREAGG_GLOBAL,
};
use super::host::{
    pg_alloc_cur, pg_bms_free, pg_list_append_ptr, pg_list_len, pg_list_set_ptr,
    pp_derived_bound, pp_derived_cursor_open, pp_derived_identity, pp_derived_ledger_read,
    pp_derived_meta_has_dir, pp_derived_plan_base_oid, pp_dvd_horizon_open, pp_index_close,
    pp_preagg_cd_read, pp_preagg_cost_synopsis_read_meta_2, pp_preagg_packed_dv, pred_implied,
    rel_info, rel_schema, run_pg_res, sift_derived_cursor_find, sift_derived_granule_record,
    sift_derived_part_id, sift_f2agg_mcxt_create, sift_f2e_pg_bms_is_member, sift_pg_pp_note_stat,
};
use super::source::{
    derived_granule_span, derived_is_slice, derived_payload_base_granule, derived_payload_slot,
    preagg_dv_current,
};
use crate::abi_readers::gds_nrows;
use crate::common::{call_eb, host_free_ptr, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use crate::preagg::elem::preds::sift_agg_preagg_pred_on_dim;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BLCKSZ;
use sift_f2_agg::preagg::source_rank::{
    StoredRankKey, cube_has_cal_leaf, cube_has_req_leaf, cube_time_grain, rank_stored_preaggs,
    whole_part_record_ok,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::derived::abi::{SiftDerivedLinkHeader, SiftDerivedRecord};
use sift_pg_f2_scope::preagg::derived::demand::sift_derived_same_base;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use sift_pg_f2_storage::storage::l0::delvec::dv_delta_exports::{
    SiftR3DvdDeserializeArgs, sift_r3_dvd_deserialize,
};
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_f2_storage::storage::part::base::read::sift_r3_part_read_section;
use sift_pg_table::col::api::SiftColSchema;
pub unsafe extern "C" fn sift_preagg_stored_note_open(stored: *mut CSiftPreaggStored) {
    let Some(sr) = (unsafe { stored.as_mut() }) else {
        return;
    };
    if !sr.open_noted {
        sr.open_noted = true;
        sift_pg_pp_note_stat(6);
    }
}
unsafe extern "C" fn ensure_ledger_cb(arg: *mut c_void) {
    unsafe {
        run_pg_res((), || {
            let sr = &mut *arg.cast::<CSiftPreaggStored>();
            let mut id = SiftDerivedLinkHeader::default();
            call_eb(|eb| {
                pp_derived_identity(
                    ptr::from_mut(&mut sr.binding).cast(),
                    sr.index.cast(),
                    ptr::from_mut(&mut id).cast(),
                    eb,
                )
            })?;
            let mut guarded = false;
            call_eb(|eb| {
                (crate::host().sift_rs_r3_horizon_read_guard)(sr.index, &mut guarded, eb);
            })?;
            let body = (|| -> Result<(), SiftError> {
                let mut meta: super::abi::CSiftColMetaPageData =
                    sift_pg_base::zero::FromZeros::new_zeroed();
                call_eb(|eb| {
                    pp_preagg_cost_synopsis_read_meta_2(
                        sr.index.cast(),
                        ptr::addr_of_mut!(meta).cast(),
                        eb,
                    )
                })?;
                let has_dir =
                    call_eb(|eb| pp_derived_meta_has_dir(ptr::addr_of_mut!(meta).cast(), eb))?;
                if sr.granularity != SIFT_PREAGG_GLOBAL as u32 && has_dir {
                    sr.cursor = call_eb(|eb| {
                        pp_derived_cursor_open(
                            sr.index.cast(),
                            ptr::addr_of_mut!(meta).cast(),
                            ptr::addr_of_mut!(sr.ledger).cast(),
                            eb,
                        )
                    })?
                    .map_or(ptr::null_mut(), |p| p.cast_mut().cast());
                } else {
                    call_eb(|eb| {
                        pp_derived_ledger_read(
                            sr.index.cast(),
                            ptr::addr_of_mut!(meta).cast(),
                            ptr::addr_of_mut!(sr.ledger).cast(),
                            eb,
                        )
                    })?;
                }
                Ok(())
            })();
            if let Err(e) = body {
                (crate::host().sift_horizon_read_unguard)(sr.index, guarded);
                return Err(e);
            }
            if sr.ledger.header.derived_state != SIFT_DERIVED_READY
                || !sift_derived_same_base(&id, &sr.ledger.header)
            {
                host_free_ptr(sr.cursor);
                sr.cursor = ptr::null_mut();
                (crate::host().sift_horizon_read_unguard)(sr.index, guarded);
                sr.rejected = true;
                return Ok(());
            }
            sr.derived_bytes = sr.ledger.header.total_derived_bytes;
            sr.guarded = guarded;
            sr.cd_cx = call_eb(|eb| {
                sift_f2agg_mcxt_create(sr.open_cx, c"sift preagg cd stamps".as_ptr(), eb)
            })?;
            sr.ledger_ready = true;
            sift_preagg_stored_note_open(sr);
            Ok(())
        });
    }
}
pub(crate) unsafe fn stored_ensure_ledger_inner(
    stored: *mut CSiftPreaggStored,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(sr) = stored.as_mut() else {
            return Ok(false);
        };
        if sr.index.is_null() || sr.rejected {
            return Ok(false);
        }
        if sr.ledger_loaded {
            return Ok(sr.ledger_ready);
        }
        sr.ledger_loaded = true;
        let ix_oid = rel_info(sr.index, false)?.oid;
        let base_oid = rel_info(sr.binding.rel, false)?.oid;
        let mut plan_base = ix_oid;
        let plan_base_res =
            call_eb(|eb| pp_derived_plan_base_oid(sr.heap.cast(), &mut plan_base, eb));
        if plan_base_res.is_err() || plan_base != base_oid {
            sr.rejected = true;
            return plan_base_res.map(|_| false);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.open_cx);
        let mut full = CSiftDerivedBase::default();
        let bound_res = call_eb(|eb| {
            pp_derived_bound(
                sr.heap.cast(),
                sr.index.cast(),
                sr.binding.rel.cast(),
                ptr::from_mut(&mut full).cast(),
                eb,
            )
        });
        drop(_old_mcxt);
        if bound_res.is_err() || full.rel.is_null() {
            sr.rejected = true;
            return bound_res.map(|_| false);
        }
        sr.binding = full;
        let mut gr = crate::leaf::pg_req::expr::F2AsQuarantineGuard {
            relation: sr.index.cast(),
            callback: (ensure_ledger_cb as *const ()).cast_mut().cast(),
            state: stored.cast(),
            message: c"could not be opened during execution"
                .as_ptr()
                .cast_mut()
                .cast(),
            ..Default::default()
        };
        let _old_g_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.open_cx);
        let gres = pg_try(|eb| crate::leaf::pg_req::sift_f2as_quarantine_guard(&mut gr, eb));
        drop(_old_g_mcxt);
        if gres.is_err() || !gr.allowed {
            sr.cursor = ptr::null_mut();
            sr.guarded = false;
            sr.rejected = true;
            return gres.map(|_| false);
        }
        Ok(sr.ledger_ready)
    }
}
pub unsafe fn sift_preagg_stored_ensure_ledger(stored: *mut CSiftPreaggStored) -> bool {
    unsafe { run_pg_res(false, || stored_ensure_ledger_inner(stored)) }
}
unsafe fn stored_cov_misses(
    s: &CSiftPreaggStored,
    base: *mut u8,
    schema: *const SiftColSchema,
    col_types: &[u8],
    req: *const CSiftPreaggCovReq,
) -> Result<(c_int, u8), SiftError> {
    unsafe {
        let (Some(rr), Some(sc)) = (req.as_ref(), schema.as_ref()) else {
            return Ok((0, 255));
        };
        if s.plan_layout.ncubes <= 0 {
            return Ok((0, 255));
        }
        let mut best =
            rr.npred + rr.nreq + c_int::from(rr.range_leaf >= 0) + c_int::from(rr.month_leaf >= 0);
        let (mut best_grain, mut implied) = (255u8, ptr::null_mut());
        if rr.npred > 0 {
            call_eb(|eb| {
                sift_r3_rs_preagg_stored_implied_preds(
                    ptr::from_ref(s).cast(),
                    base.cast(),
                    schema.cast(),
                    rr.preds.cast(),
                    rr.npred,
                    &mut implied,
                    &mut *eb,
                )
            })?;
        }
        let cols = sc.cols;
        for c in 0..(s.plan_layout.ncubes as usize) {
            let cd = &s.plan_layout.cube[c];
            let nd = usize::from(cd.ndims);
            let g = cube_time_grain(&cd.dim_leaf[..nd], &cd.dim_kind[..nd], col_types);
            let mut miss: c_int = 0;
            for k in 0..(rr.npred.max(0) as usize) {
                let mut covered = sift_f2e_pg_bms_is_member(k as c_int, implied);
                let p = rr.preds.add(k);
                let pcol = (*p).col;
                for d in 0..nd {
                    if covered {
                        break;
                    }
                    if c_int::from(cd.dim_leaf[d]) == pcol
                        && sift_agg_preagg_pred_on_dim(
                            cols.add(pcol as usize),
                            p,
                            u32::from(cd.dim_kind[d]),
                        )
                    {
                        covered = true;
                    }
                }
                if !covered {
                    miss += 1;
                }
            }
            for i in 0..(rr.nreq.max(0) as usize) {
                if !cube_has_req_leaf(
                    &cd.dim_leaf[..nd],
                    &cd.dim_kind[..nd],
                    col_types,
                    *rr.req_leaves.add(i),
                    !rr.req_is_str.is_null() && *rr.req_is_str.add(i),
                    !rr.req_month_inv.is_null() && *rr.req_month_inv.add(i),
                ) {
                    miss += 1;
                }
            }
            if rr.range_leaf >= 0 {
                let stride = if rr.range_month_aligned {
                    SIFT_DATEBIN_MONTH
                } else {
                    SIFT_DATEBIN_DAY
                };
                if !cube_has_cal_leaf(
                    &cd.dim_leaf[..nd],
                    &cd.dim_kind[..nd],
                    rr.range_leaf,
                    stride,
                    true,
                ) {
                    miss += 1;
                }
            }
            if rr.month_leaf >= 0 {
                let (stride, ds) = if rr.cal_stride != 0 {
                    (rr.cal_stride, rr.cal_date_source)
                } else {
                    (SIFT_DATEBIN_MONTH, true)
                };
                if !cube_has_cal_leaf(
                    &cd.dim_leaf[..nd],
                    &cd.dim_kind[..nd],
                    rr.month_leaf,
                    stride,
                    ds,
                ) {
                    miss += 1;
                }
            }
            if miss < best || (miss == best && g < best_grain) {
                best = miss;
                best_grain = g;
            }
        }
        pg_bms_free(implied);
        Ok((best, best_grain))
    }
}
pub unsafe extern "C" fn sift_preagg_stored_sort(
    stored: *mut sift_abi::PgList,
    preferred: u32,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    req: *const CSiftPreaggCovReq,
) {
    unsafe {
        run_pg_res((), || {
            let n = pg_list_len(stored.cast());
            if n < 2 {
                return Ok(());
            }
            let schema = if !base.is_null() {
                rel_schema(heap, base.cast())?.0
            } else {
                ptr::null()
            };
            let mut col_types = Vec::new();
            if let Some(sc) = schema.as_ref()
                && sc.ncols > 0
            {
                let ncols = sc.ncols as usize;
                col_types.reserve(ncols);
                for col in sift_pg_base::guard::opt_slice(sc.cols, ncols) {
                    col_types.push(col.col_type);
                }
            }
            let nu = n as usize;
            let mut orig = Vec::with_capacity(nu);
            let mut arr = Vec::with_capacity(nu);
            for (i, s_ptr) in
                sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast())
                    .take(nu)
                    .enumerate()
            {
                let s = &*s_ptr;
                let (cov_miss, grain) = stored_cov_misses(s, base.cast(), schema, &col_types, req)?;
                let oid = rel_info(s.index, false)?.oid;
                orig.push(s_ptr);
                arr.push(StoredRankKey {
                    orig_idx: i,
                    oid,
                    cov_miss,
                    nblocks: s.nblocks,
                    cell_size: s.cell_size,
                    time_grain: grain,
                    ndims: s.ndims,
                    derived_bytes: s.derived_bytes,
                });
            }
            rank_stored_preaggs(&mut arr, preferred, BLCKSZ as u64);
            for (i, k) in arr.iter().enumerate() {
                pg_list_set_ptr(stored.cast(), i as c_int, orig[k.orig_idx].cast());
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn stored_residual_inner(
    stored: &CSiftPreaggStored,
    spec: *const CSiftAggSpec,
) -> Result<*const CSiftAggSpec, SiftError> {
    unsafe {
        let sr = &*spec;
        let ri = rel_info(stored.index, false)?;
        if ri.indpred.is_null() || sr.vqual.is_null() {
            return Ok(spec);
        }
        let residual = &mut *pg_alloc_cur(size_of::<CSiftAggSpec>(), false).cast::<CSiftAggSpec>();
        *residual = *sr;
        residual.vqual = ptr::null_mut();
        residual.vqual_prune_n = 0;
        for (i, clause) in
            sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sr.vqual.cast()).enumerate()
        {
            if !pred_implied(clause, ri.indpred.cast(), true)? {
                residual.vqual = pg_list_append_ptr(residual.vqual.cast(), clause).cast();
                if (i as c_int) < sr.vqual_prune_n {
                    residual.vqual_prune_n += 1;
                }
            }
        }
        Ok(ptr::from_ref(residual))
    }
}
pub unsafe fn sift_preagg_stored_residual(
    stored: *const CSiftPreaggStored,
    spec: *const CSiftAggSpec,
) -> *const CSiftAggSpec {
    unsafe { run_pg_res(spec, || stored_residual_inner(&*stored, spec)) }
}
pub(crate) unsafe fn stored_close_inner(stored: *mut CSiftPreaggStored) -> Result<(), SiftError> {
    unsafe {
        let Some(sr) = stored.as_mut() else {
            return Ok(());
        };
        let index = sr.index;
        if index.is_null() {
            return Ok(());
        }
        let cursor = sr.cursor;
        let dv_cx = sr.dv_cx;
        let cd_cx = sr.cd_cx;
        sr.index = ptr::null_mut();
        sr.cursor = ptr::null_mut();
        sr.dv_cx = ptr::null_mut();
        sr.cd_cx = ptr::null_mut();
        host_free_ptr(cursor);
        let mut first_err = None;
        for cx in [dv_cx, cd_cx] {
            if !cx.is_null()
                && let Err(e) = pg_try(|eb| sift_host_pg_mcxt_delete(cx, eb))
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        (crate::host().sift_horizon_read_unguard)(index, sr.guarded);
        let close_res = call_eb(|eb| pp_index_close(index, ACCESS_SHARE_LOCK, eb));
        match first_err {
            Some(e) => Err(e),
            None => close_res,
        }
    }
}
pub unsafe extern "C" fn sift_preagg_stored_close(stored: *mut CSiftPreaggStored) {
    unsafe { run_pg_res((), || stored_close_inner(stored)) }
}
pub(crate) unsafe fn stored_close_list_inner(
    stored: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    unsafe {
        let mut first_err = None;
        for st in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()) {
            if let Err(e) = stored_close_inner(st)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
pub unsafe extern "C" fn sift_preagg_stored_close_list(stored: *mut sift_abi::PgList) {
    unsafe { run_pg_res((), || stored_close_list_inner(stored)) }
}
pub(crate) unsafe fn stored_record(
    stored: *mut CSiftPreaggStored,
    r#gen: u64,
    granule: u32,
    baseline: bool,
) -> Result<*const SiftDerivedRecord, SiftError> {
    unsafe {
        if !stored_ensure_ledger_inner(stored)? {
            return Ok(ptr::null());
        }
        let sr = &*stored;
        Ok(if !sr.cursor.is_null() {
            sift_derived_cursor_find(sr.cursor.cast(), &sr.ledger, r#gen, granule, baseline)
        } else {
            sift_derived_granule_record(&sr.ledger, r#gen, granule)
        })
    }
}
#[inline]
pub(crate) fn whole_part_ok(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    desc: &SiftPartDesc,
) -> bool {
    whole_part_record_ok(
        stored.has_lookup,
        stored.ledger.header.link_mode,
        derived_is_slice(record),
        record.granule,
        derived_granule_span(record),
        desc.ngranules,
        record.link.flags,
    )
}
pub(crate) unsafe fn stored_part_inner(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
) -> Result<*const SiftDerivedRecord, SiftError> {
    unsafe {
        let dr = &*desc;
        let rec = stored_record(stored, dr.part_gen, 0, false)?;
        let Some(rr) = rec.as_ref() else {
            return Ok(ptr::null());
        };
        if rr.link.derived_gen == 0
            || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            || !preagg_dv_current(rr, dr)
            || !whole_part_ok(&*stored, rr, dr)
        {
            return Ok(ptr::null());
        }
        Ok(rec)
    }
}
pub unsafe extern "C" fn sift_preagg_stored_part(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
) -> *const SiftDerivedRecord {
    unsafe { run_pg_res(ptr::null(), || stored_part_inner(stored, desc)) }
}
pub(crate) unsafe fn open_derived_part(
    index: *mut HostRel,
    desc: *const SiftPartDesc,
) -> Result<*const c_void, SiftError> {
    unsafe {
        let pid = sift_derived_part_id(index);
        let mut part = ptr::null_mut();
        call_eb(|eb| {
            let _ = sift_r3_part_open_desc(index, desc.cast(), pid, &mut part, eb);
        })?;
        Ok(part.cast_const().cast())
    }
}
pub(crate) unsafe fn stored_cd_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
) -> Result<*const c_void, SiftError> {
    unsafe {
        let Some(rr) = record.as_ref() else {
            return Ok(ptr::null());
        };
        let sr = &mut *stored;
        if (rr.link.flags & SIFT_DERIVED_BATCH_CD) == 0 {
            return Ok(ptr::null());
        }
        if sr.cd_part_gen == rr.link.derived_gen {
            return Ok(sr.cd);
        }
        pg_try(|eb| sift_host_pg_mcxt_reset(sr.cd_cx, eb))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.cd_cx);
        let cd_res = (|| -> Result<*const c_void, SiftError> {
            let part = open_derived_part(sr.index, &rr.part)?;
            if part.is_null() {
                return Ok(ptr::null());
            }
            Ok(call_eb(|eb| {
                pp_preagg_cd_read(
                    sr.index.cast(),
                    record.cast_mut().cast(),
                    part.cast_mut().cast(),
                    eb,
                )
            })?
            .map_or(ptr::null(), |p| p.cast()))
        })();
        drop(_old_mcxt);
        let cd = cd_res?;
        sr.cd = cd;
        sr.cd_part_gen = rr.link.derived_gen;
        Ok(sr.cd)
    }
}
unsafe fn stored_dv(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> Result<*const c_void, SiftError> {
    unsafe {
        let Some(rr) = record.as_ref() else {
            return Ok(ptr::null());
        };
        let sr = &mut *stored;
        if sr.dv_part_gen == rr.link.derived_gen {
            return Ok(sr.dv);
        }
        let or = &*o;
        let mut dir: *const c_void = ptr::null();
        call_eb(|eb| {
            let _ = sift_r3_part_granule_dir(or.rel, or.part, ptr::addr_of_mut!(dir).cast(), eb);
        })?;
        if sr.dv_cx.is_null() {
            sr.dv_cx = call_eb(|eb| {
                sift_f2agg_mcxt_create(sr.open_cx, c"sift packed preagg delete vector".as_ptr(), eb)
            })?;
        } else {
            pg_try(|eb| sift_host_pg_mcxt_reset(sr.dv_cx, eb))?;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.dv_cx);
        let dv_res = (|| -> Result<*const c_void, SiftError> {
            let part = open_derived_part(sr.index, &rr.part)?;
            if part.is_null() {
                return Ok(ptr::null());
            }
            let batch_dv = (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
            let ph = &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
            let oh = &*or
                .part
                .cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
            let (ng, nrows) = if batch_dv {
                (ph.ngranules, ph.nrows)
            } else {
                (oh.ngranules, oh.nrows)
            };
            let dptr = if batch_dv {
                dir.cast::<sift_abi::ffi::CSiftGranuleDesc>()
                    .add(derived_payload_base_granule(rr) as usize)
                    .cast()
            } else {
                dir
            };
            Ok(call_eb(|eb| {
                pp_preagg_packed_dv(
                    sr.index.cast(),
                    record.cast_mut().cast(),
                    part.cast_mut().cast(),
                    dptr.cast_mut().cast(),
                    u64::from(ng),
                    nrows,
                    eb,
                )
            })?
            .map_or(dptr, |p| p.cast()))
        })();
        drop(_old_mcxt);
        let dv_io = dv_res?;
        sr.dv = dv_io;
        sr.dv_part_gen = rr.link.derived_gen;
        Ok(sr.dv)
    }
}
pub(crate) unsafe fn part_baseline_inner(
    stored: &CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    dir: *const c_void,
    ng: u32,
) -> Result<*const c_void, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(106);
        let rr = &*record;
        let part = open_derived_part(stored.index, &rr.part)?;
        if part.is_null() {
            return Ok(ptr::null());
        }
        let ph = &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
        if (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
            if ph.ngranules != ng {
                return Ok(ptr::null());
            }
            return Ok(call_eb(|eb| {
                pp_preagg_packed_dv(
                    stored.index.cast(),
                    record.cast_mut().cast(),
                    part.cast_mut().cast(),
                    dir.cast_mut().cast(),
                    u64::from(ng),
                    ph.nrows,
                    eb,
                )
            })?
            .map_or(dir, |p| p.cast()));
        }
        let (mut len, mut hdr_p) = (0u64, ptr::null_mut());
        call_eb(|eb| {
            let _ = sift_r3_part_read_section(
                stored.index,
                part.cast(),
                SEC_DELVEC,
                &mut len,
                &mut hdr_p,
                eb,
            );
        })?;
        use sift_pg_f2_storage::storage::l0::delvec::CDvHeaderData;
        if hdr_p.is_null() || len < size_of::<CDvHeaderData>() as u64 || len > u64::from(u32::MAX) {
            return Ok(ptr::null());
        }
        let hdr = &*hdr_p.cast::<CDvHeaderData>();
        if hdr.ngranules != ng
            || hdr.part_gen != rr.link.src_gen
            || hdr.dv_gen == 0
            || hdr.dv_gen > rr.link.src_dv_gen
            || hdr.ndead_total != u64::from(rr.link.src_ndead)
        {
            return Ok(ptr::null());
        }
        let rows = pg_alloc_cur((ng as usize) * size_of::<u16>(), false).cast::<u16>();
        for g in 0..ng {
            *rows.add(g as usize) = gds_nrows(dir.cast(), g) as u16;
        }
        let mut hz = [0u8; 552];
        call_eb(|eb| pp_dvd_horizon_open(hz.as_mut_ptr().cast(), eb))?;
        let mut why = ptr::null();
        let mut dv_out: *mut c_void = ptr::null_mut();
        sift_r3_dvd_deserialize(SiftR3DvdDeserializeArgs {
            bytes: hdr_p.cast(),
            len: len as u32,
            part_gen: rr.link.src_gen,
            dv_gen: hdr.dv_gen,
            granule_rows: rows,
            ops: hz.as_ptr().cast(),
            why: &mut why,
            out: ptr::addr_of_mut!(dv_out).cast(),
        })?;
        Ok(dv_out)
    }
}
pub(crate) unsafe fn gran_baseline_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> Result<Option<*const c_void>, SiftError> {
    unsafe {
        let (rr, or) = (&*record, &*o);
        let (dv_rec, g) = if (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
            (record, derived_payload_slot(rr, or.g))
        } else {
            (stored_record(stored, rr.link.src_gen, 0, true)?, or.g)
        };
        if dv_rec.is_null() {
            return Ok(None);
        }
        let dv = stored_dv(stored, dv_rec, o)?;
        Ok((!dv.is_null()).then(|| sift_dv_granule(dv.cast(), g).cast()))
    }
}
