use super::abi::{
    ACCESS_SHARE_LOCK, CSiftDerivedBase, CSiftPreaggCovReq, CSiftPreaggStored, SEC_DELVEC, SIFT_DATEBIN_DAY,
    SIFT_DATEBIN_MONTH, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_READY, SIFT_PREAGG_GLOBAL,
};
use super::host::{
    list_replace, pg_alloc_cur, pg_bms_free, pg_lappend, pg_list_len, pp_derived_bound, pp_derived_cursor_open,
    pp_derived_identity, pp_derived_ledger_read, pp_derived_meta_has_dir, pp_derived_plan_base_oid,
    pp_dvd_horizon_open, pp_expr_predicate_implied_by, pp_index_close, pp_preagg_cd_read,
    pp_preagg_cost_synopsis_read_meta_2, pp_preagg_packed_dv, rel_info, rel_schema, run_pg_res,
    sift_derived_cursor_find, sift_derived_granule_record, sift_derived_part_id, sift_f2agg_mcxt_create,
    sift_f2e_pg_bms_is_member, sift_pg_pp_note_stat,
};
use super::source::{
    derived_granule_span, derived_is_slice, derived_payload_base_granule, derived_payload_slot, preagg_dv_current,
};
use crate::common::{call_eb, host_free_ptr};
use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::elem::preds::sift_agg_preagg_pred_on_dim;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BLCKSZ;
use sift_f2_agg::preagg::source_rank::{
    StoredRankKey, cube_has_cal_leaf, cube_has_req_leaf, cube_time_grain, rank_stored_preaggs, whole_part_record_ok,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_f2_scope::preagg::derived::abi::{SiftDerivedLinkHeader, SiftDerivedRecord};
use sift_pg_f2_scope::preagg::derived::demand::sift_derived_same_base;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use sift_pg_f2_storage::storage::l0::delvec::dv_delta_exports::{SiftR3DvdDeserializeArgs, sift_r3_dvd_deserialize};
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
use sift_pg_f2_storage::storage::part::base::api::sift_r3_part_read_section;
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_table::col::api::SiftColSchema;
pub(crate) fn sift_preagg_stored_note_open(sr: &mut CSiftPreaggStored) {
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
            pp_derived_identity(ptr::from_mut(&mut sr.binding).cast(), sr.index.cast(), ptr::from_mut(&mut id).cast())?;
            let mut guarded = false;
            call_eb(|eb| {
                (crate::host().sift_rs_r3_horizon_read_guard)(&*sr.index, &mut guarded, eb);
            })?;
            let body = (|| -> Result<(), SiftError> {
                let mut meta: super::abi::CSiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
                pp_preagg_cost_synopsis_read_meta_2(sr.index.cast(), ptr::addr_of_mut!(meta).cast())?;
                let has_dir = pp_derived_meta_has_dir(ptr::addr_of_mut!(meta).cast())?;
                if sr.granularity != SIFT_PREAGG_GLOBAL as u32 && has_dir {
                    sr.cursor = pp_derived_cursor_open(
                        sr.index.cast(),
                        ptr::addr_of_mut!(meta).cast(),
                        ptr::addr_of_mut!(sr.ledger).cast(),
                    )?
                    .cast_mut()
                    .cast();
                } else {
                    pp_derived_ledger_read(
                        sr.index.cast(),
                        ptr::addr_of_mut!(meta).cast(),
                        ptr::addr_of_mut!(sr.ledger).cast(),
                    )?;
                }
                Ok(())
            })();
            if let Err(e) = body {
                (crate::host().sift_horizon_read_unguard)(sr.index, guarded);
                return Err(e);
            }
            if sr.ledger.header.derived_state != SIFT_DERIVED_READY || !sift_derived_same_base(&id, &sr.ledger.header) {
                host_free_ptr(sr.cursor);
                sr.cursor = ptr::null_mut();
                (crate::host().sift_horizon_read_unguard)(sr.index, guarded);
                sr.rejected = true;
                return Ok(());
            }
            sr.derived_bytes = sr.ledger.header.total_derived_bytes;
            sr.guarded = guarded;
            sr.cd_cx = call_eb(|eb| sift_f2agg_mcxt_create(sr.open_cx, c"sift preagg cd stamps".as_ptr(), eb))?;
            sr.ledger_ready = true;
            sift_preagg_stored_note_open(sr);
            Ok(())
        });
    }
}
pub(crate) unsafe fn stored_ensure_ledger_inner(sr: &mut CSiftPreaggStored) -> Result<bool, SiftError> {
    unsafe {
        if sr.index.is_null() || sr.rejected {
            return Ok(false);
        }
        if sr.ledger_loaded {
            return Ok(sr.ledger_ready);
        }
        sr.ledger_loaded = true;
        let ix_oid = sr.index.as_ref().map_or(0, RelFields::oid);
        let base_oid = sr.binding.rel.as_ref().map_or(0, RelFields::oid);
        let plan_base_res = pp_derived_plan_base_oid(sr.heap.cast(), ix_oid);
        if !plan_base_res.as_ref().is_ok_and(|&pb| pb == base_oid) {
            sr.rejected = true;
            return plan_base_res.map(|_| false);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.open_cx);
        let mut full = CSiftDerivedBase::default();
        let bound_res =
            pp_derived_bound(sr.heap.cast(), sr.index.cast(), sr.binding.rel.cast(), ptr::from_mut(&mut full).cast());
        drop(_old_mcxt);
        if bound_res.is_err() || full.rel.is_null() {
            sr.rejected = true;
            return bound_res.map(|_| false);
        }
        sr.binding = full;
        let mut gr = crate::leaf::pg_req::expr::F2AsQuarantineGuard {
            relation: sr.index.cast(),
            callback: crate::common::host_arg(ensure_ledger_cb as *const ()),
            state: ptr::from_mut(sr).cast(),
            message: c"could not be opened during execution".as_ptr().cast_mut().cast(),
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
pub unsafe fn sift_preagg_stored_ensure_ledger(stored: Option<&mut CSiftPreaggStored>) -> Result<bool, SiftError> {
    unsafe { stored.map_or(Ok(false), |st| stored_ensure_ledger_inner(st)) }
}
unsafe fn stored_cov_misses(
    s: &CSiftPreaggStored,
    base: Option<&HostRel>,
    schema: Option<&SiftColSchema>,
    col_types: &[u8],
    rr: &CSiftPreaggCovReq,
) -> Result<(c_int, u8), SiftError> {
    unsafe {
        let (Some(sc), Some(base)) = (schema, base) else {
            return Ok((0, 255));
        };
        if s.plan_layout.ncubes <= 0 {
            return Ok((0, 255));
        }
        let mut best = rr.npred + rr.nreq + c_int::from(rr.range_leaf >= 0) + c_int::from(rr.month_leaf >= 0);
        let (mut best_grain, mut implied) = (255u8, ptr::null_mut());
        if rr.npred > 0 {
            implied = sift_r3_pg_preagg_stored_implied_preds(
                ptr::from_ref(s).cast(),
                base.as_ptr().cast(),
                sc.cols(),
                sift_pg_base::guard::opt_slice(rr.preds, rr.npred as usize),
            )?;
        }
        let cols = sc.cols_ptr();
        for c in 0..(s.plan_layout.ncubes as usize) {
            let cd = &s.plan_layout.cube[c];
            let nd = usize::from(cd.ndims);
            let g = cube_time_grain(&cd.dim_leaf[..nd], &cd.dim_kind[..nd], col_types);
            let mut miss: c_int = 0;
            for k in 0..(rr.npred.max(0) as usize) {
                let mut covered = sift_f2e_pg_bms_is_member(k as c_int, implied);
                let p = &*rr.preds.add(k);
                let pcol = p.col;
                for d in 0..nd {
                    if covered {
                        break;
                    }
                    if c_int::from(cd.dim_leaf[d]) == pcol
                        && sift_agg_preagg_pred_on_dim(&*cols.add(pcol as usize), p, u32::from(cd.dim_kind[d]))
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
                let stride = if rr.range_month_aligned { SIFT_DATEBIN_MONTH } else { SIFT_DATEBIN_DAY };
                if !cube_has_cal_leaf(&cd.dim_leaf[..nd], &cd.dim_kind[..nd], rr.range_leaf, stride, true) {
                    miss += 1;
                }
            }
            if rr.month_leaf >= 0 {
                let (stride, ds) =
                    if rr.cal_stride != 0 { (rr.cal_stride, rr.cal_date_source) } else { (SIFT_DATEBIN_MONTH, true) };
                if !cube_has_cal_leaf(&cd.dim_leaf[..nd], &cd.dim_kind[..nd], rr.month_leaf, stride, ds) {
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
/// Puts the stored cubes that serve `req` best first.
///
/// # Safety
/// `stored` is a list of open `CSiftPreaggStored`, `heap` and `base` are open, and the arrays of `req` hold what it says.
pub(crate) unsafe fn stored_sort(
    stored: Option<&mut sift_abi::PgList>,
    preferred: u32,
    heap: Option<&HostRel>,
    base: Option<&HostRel>,
    req: &CSiftPreaggCovReq,
) -> Result<(), SiftError> {
    unsafe {
        let Some(stored) = stored else { return Ok(()) };
        let n = pg_list_len(Some(stored));
        let stored = ptr::from_mut(stored);
        if n < 2 {
            return Ok(());
        }
        let schema = if let Some(base) = base { rel_schema(heap, base)?.schema } else { None };
        let mut col_types = Vec::new();
        if let Some(sc) = schema
            && sc.ncols_raw() > 0
        {
            let ncols = sc.ncols();
            col_types.reserve(ncols);
            for col in sift_pg_base::guard::opt_slice(sc.cols_ptr(), ncols) {
                col_types.push(col.col_type);
            }
        }
        let nu = n as usize;
        let mut orig = Vec::with_capacity(nu);
        let mut arr = Vec::with_capacity(nu);
        for (i, s_ptr) in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()).take(nu).enumerate()
        {
            let s = &*s_ptr;
            let (cov_miss, grain) = stored_cov_misses(s, base, schema, &col_types, req)?;
            let oid = rel_info(s.index.as_ref(), false)?.oid;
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
            list_replace(stored.cast(), i as i64, orig[k.orig_idx].cast());
        }
        Ok(())
    }
}
pub(crate) unsafe fn stored_residual_inner<'a>(
    stored: &CSiftPreaggStored,
    sr: &'a CSiftAggSpec,
) -> Result<&'a CSiftAggSpec, SiftError> {
    unsafe {
        let ri = rel_info(stored.index.as_ref(), false)?;
        if ri.indpred.is_null() || sr.vqual.is_null() {
            return Ok(sr);
        }
        let residual = &mut *pg_alloc_cur(size_of::<CSiftAggSpec>(), false)?.cast::<CSiftAggSpec>();
        *residual = *sr;
        residual.vqual = ptr::null_mut();
        residual.vqual_prune_n = 0;
        for (i, clause) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sr.vqual.cast()).enumerate() {
            if !pp_expr_predicate_implied_by(true, clause, ri.indpred.cast())? {
                residual.vqual = pg_lappend(residual.vqual.cast(), clause.cast())?.cast();
                if (i as c_int) < sr.vqual_prune_n {
                    residual.vqual_prune_n += 1;
                }
            }
        }
        Ok(residual)
    }
}
pub(crate) unsafe fn stored_close_inner(sr: &mut CSiftPreaggStored) -> Result<(), SiftError> {
    unsafe {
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
                && let Err(e) = host_mcxt_delete(cx)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        (crate::host().sift_horizon_read_unguard)(index, sr.guarded);
        let close_res = pp_index_close(index, ACCESS_SHARE_LOCK);
        match first_err {
            Some(e) => Err(e),
            None => close_res,
        }
    }
}
pub unsafe extern "C" fn sift_preagg_stored_close(stored: *mut CSiftPreaggStored) {
    unsafe { run_pg_res((), || stored.as_mut().map_or(Ok(()), |st| stored_close_inner(st))) }
}
pub(crate) unsafe fn stored_close_list_inner(stored: Option<&sift_abi::PgList>) -> Result<(), SiftError> {
    let Some(stored) = stored.map(ptr::from_ref) else { return Ok(()) };
    unsafe {
        let mut first_err = None;
        for st in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()) {
            if let Some(st) = st.as_mut()
                && let Err(e) = stored_close_inner(st)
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
    unsafe { run_pg_res((), || stored_close_list_inner(stored.as_ref())) }
}
use core::ptr::NonNull;
use sift_pg_f2_storage::storage::l0::delvec::{CDv, CDvGran};
pub(crate) unsafe fn stored_record(
    stored: &mut CSiftPreaggStored,
    r#gen: u64,
    granule: u32,
    baseline: bool,
) -> Result<Option<NonNull<SiftDerivedRecord>>, SiftError> {
    unsafe {
        if !stored_ensure_ledger_inner(stored)? {
            return Ok(None);
        }
        let record = if !stored.cursor.is_null() {
            sift_derived_cursor_find(stored.cursor.cast(), &stored.ledger, r#gen, granule, baseline)
        } else {
            sift_derived_granule_record(&stored.ledger, r#gen, granule)
        };
        Ok(NonNull::new(record.cast_mut()))
    }
}
#[inline]
pub(crate) fn whole_part_ok(stored: &CSiftPreaggStored, record: &SiftDerivedRecord, desc: &SiftPartDesc) -> bool {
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
    stored: &mut CSiftPreaggStored,
    dr: &SiftPartDesc,
) -> Result<Option<NonNull<SiftDerivedRecord>>, SiftError> {
    unsafe {
        let rec = stored_record(stored, dr.part_gen, 0, false)?;
        let Some(rr) = rec.map(|r| r.as_ref()) else {
            return Ok(None);
        };
        if rr.link.derived_gen == 0
            || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            || !preagg_dv_current(rr, dr)
            || !whole_part_ok(stored, rr, dr)
        {
            return Ok(None);
        }
        Ok(rec)
    }
}
pub unsafe extern "C" fn sift_preagg_stored_part(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
) -> *const SiftDerivedRecord {
    unsafe {
        run_pg_res(ptr::null(), || {
            let Some((stored, desc)) = stored.as_mut().zip(desc.as_ref()) else { return Ok(ptr::null()) };
            Ok(stored_part_inner(stored, desc)?.map_or(ptr::null(), |r| r.as_ptr()))
        })
    }
}
pub(crate) unsafe fn open_derived_part(
    index: &HostRel,
    desc: &SiftPartDesc,
) -> Result<Option<NonNull<sift_pg_f2_storage::host::CPart>>, SiftError> {
    unsafe {
        let pid = sift_derived_part_id(index.as_ptr());
        let part = sift_r3_part_open_desc(index, &*ptr::from_ref(desc).cast(), pid)?.into_raw();
        Ok(NonNull::new(part.cast()))
    }
}
pub(crate) unsafe fn stored_cd_inner<'a>(
    stored: &'a mut CSiftPreaggStored,
    rr: &SiftDerivedRecord,
) -> Result<Option<sift_pg_f2_storage::storage::part::granule_state::GranuleStates<'a>>, SiftError> {
    unsafe {
        if rr.link.flags & SIFT_DERIVED_BATCH_CD == 0 {
            return Ok(None);
        }
        load_stored_cd(stored, rr)?;
        Ok(sift_pg_f2_storage::storage::part::granule_state::GranuleStates::from_section(stored.cd))
    }
}
pub(crate) unsafe fn load_stored_cd(stored: &mut CSiftPreaggStored, rr: &SiftDerivedRecord) -> Result<(), SiftError> {
    unsafe {
        if stored.cd_part_gen != rr.link.derived_gen {
            host_mcxt_reset(stored.cd_cx)?;
            stored.cd = ptr::null();
            stored.cd_part_gen = 0;
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(stored.cd_cx);
            if let Some(part) = open_derived_part(&*stored.index, &rr.part)? {
                stored.cd =
                    pp_preagg_cd_read(stored.index.cast(), ptr::from_ref(rr).cast(), part.as_ptr().cast())?.cast();
            }
            stored.cd_part_gen = rr.link.derived_gen;
        }
        Ok(())
    }
}
unsafe fn stored_dv(
    stored: &mut CSiftPreaggStored,
    rr: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<Option<NonNull<CDv>>, SiftError> {
    unsafe {
        if stored.dv_part_gen == rr.link.derived_gen {
            return Ok(NonNull::new(stored.dv.cast_mut().cast()));
        }
        let reader = sift_pg_col::host::types::PartReader::borrow(&*o.rel(), o.part().cast())?;
        let dir = sift_r3_part_granule_dir(reader)?.into_raw().cast_const().cast::<c_void>();
        if stored.dv_cx.is_null() {
            stored.dv_cx =
                call_eb(|eb| sift_f2agg_mcxt_create(stored.open_cx, c"sift packed preagg delete vector".as_ptr(), eb))?;
        } else {
            host_mcxt_reset(stored.dv_cx)?;
            stored.dv = ptr::null();
            stored.dv_part_gen = 0;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(stored.dv_cx);
        let dv_res = (|| -> Result<*const c_void, SiftError> {
            let Some(part) = open_derived_part(&*stored.index, &rr.part)? else { return Ok(ptr::null()) };
            let part = part.as_ptr();
            let batch_dv = (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
            let ph = &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
            let oh = &*o.part().cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
            let (ng, nrows) = if batch_dv { (ph.ngranules, ph.nrows) } else { (oh.ngranules, oh.nrows) };
            let dptr = if batch_dv {
                dir.cast::<sift_abi::ffi::CSiftGranuleDesc>().add(derived_payload_base_granule(rr) as usize).cast()
            } else {
                dir
            };
            Ok(pp_preagg_packed_dv(
                stored.index.cast(),
                ptr::from_ref(rr).cast(),
                part.cast(),
                dptr.cast(),
                u64::from(ng),
                nrows,
            )?
            .cast())
        })();
        drop(_old_mcxt);
        let dv_io = dv_res?;
        stored.dv = dv_io;
        stored.dv_part_gen = rr.link.derived_gen;
        Ok(NonNull::new(stored.dv.cast_mut().cast()))
    }
}
pub(crate) unsafe fn part_baseline_inner(
    stored: &CSiftPreaggStored,
    rr: &SiftDerivedRecord,
    dir: &[sift_abi::ffi::CSiftGranuleDesc],
) -> Result<Option<NonNull<CDv>>, SiftError> {
    unsafe {
        sift_pg_pp_note_stat(106);
        let ng = dir.len() as u32;
        let Some(part) = open_derived_part(&*stored.index, &rr.part)? else { return Ok(None) };
        let part = part.as_ptr();
        let ph = &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>();
        if (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
            if ph.ngranules != ng {
                return Ok(None);
            }
            return Ok(NonNull::new(
                pp_preagg_packed_dv(
                    stored.index.cast(),
                    ptr::from_ref(rr).cast(),
                    part.cast(),
                    dir.as_ptr().cast(),
                    u64::from(ng),
                    ph.nrows,
                )?
                .cast_mut()
                .cast(),
            ));
        }
        let section = sift_r3_part_read_section(
            sift_pg_col::host::types::PartReader::borrow(&*stored.index, part.cast())?,
            SEC_DELVEC,
        )?;
        let len = section.as_ref().map_or(0, |bytes| bytes.len() as u64);
        let hdr_p = section.map_or(ptr::null_mut::<c_void>(), |bytes| bytes.into_raw().cast());
        use sift_pg_f2_storage::storage::l0::delvec::CDvHeaderData;
        if hdr_p.is_null() || len < size_of::<CDvHeaderData>() as u64 || len > u64::from(u32::MAX) {
            return Ok(None);
        }
        let hdr = &*hdr_p.cast::<CDvHeaderData>();
        if hdr.ngranules != ng
            || hdr.part_gen != rr.link.src_gen
            || hdr.dv_gen == 0
            || hdr.dv_gen > rr.link.src_dv_gen
            || hdr.ndead_total != u64::from(rr.link.src_ndead)
        {
            return Ok(None);
        }
        let rows = pg_alloc_cur((ng as usize) * size_of::<u16>(), false)?.cast::<u16>();
        for g in 0..ng {
            *rows.add(g as usize) = dir[g as usize].nrows as u16;
        }
        let mut hz: sift_pg_f2_storage::storage::l0::delvec::CDvHorizon = sift_pg_base::zero::FromZeros::new_zeroed();
        pp_dvd_horizon_open(&mut hz)?;
        let mut why = ptr::null();
        let mut dv_out: *mut c_void = ptr::null_mut();
        sift_r3_dvd_deserialize(SiftR3DvdDeserializeArgs {
            bytes: hdr_p.cast(),
            len: len as u32,
            part_gen: rr.link.src_gen,
            dv_gen: hdr.dv_gen,
            granule_rows: rows,
            ops: &hz.ops,
            why: &mut why,
            out: ptr::addr_of_mut!(dv_out).cast(),
        })?;
        if !why.is_null() {
            let reason = sift_pg_base::guard::opt_cstr(why).unwrap_or("damaged");
            return Err(sift_pg_f2_storage::storage::common::corrupt_err(format!(
                "The baseline deletion vector is damaged: {reason}."
            )));
        }
        Ok(NonNull::new(dv_out.cast()))
    }
}
pub(crate) enum GranuleBaseline {
    Unavailable,
    Available(Option<NonNull<CDvGran>>),
}
pub(crate) unsafe fn gran_baseline_inner(
    stored: &mut CSiftPreaggStored,
    rr: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<GranuleBaseline, SiftError> {
    unsafe {
        let (record, g) = if rr.link.flags & SIFT_DERIVED_BATCH_DV != 0 {
            (rr, derived_payload_slot(rr, o.g()))
        } else {
            let Some(r) = stored_record(stored, rr.link.src_gen, 0, true)? else {
                return Ok(GranuleBaseline::Unavailable);
            };
            (r.as_ref(), o.g())
        };
        let Some(dv) = stored_dv(stored, record, o)? else { return Ok(GranuleBaseline::Unavailable) };
        Ok(GranuleBaseline::Available(NonNull::new(sift_dv_granule(dv.as_ptr(), g).cast_mut())))
    }
}
