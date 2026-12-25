//! Ledger, baseline DV, and record access for `preagg_source.c` Rust cutover.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::pg::BLCKSZ;
use sift_f2_agg::preagg::source_rank::{
    StoredRankKey, cube_has_cal_leaf, cube_has_req_leaf, cube_time_grain, rank_stored_preaggs,
    whole_part_record_ok,
};

use super::abi::{
    ACCESS_SHARE_LOCK, CSiftDerivedBase, CSiftPreaggCovReq, CSiftPreaggStored, SEC_DELVEC,
    SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV,
    SIFT_DERIVED_READY, SIFT_PREAGG_GLOBAL,
};
use super::host::{
    has_err, pg_alloc_cur, pg_bms_free, pg_list_append_ptr, pg_list_len, pg_list_nth,
    pg_list_set_ptr, pg_mcxt_switch, pg_pred_implied, pg_rel_info, run_pg_ret,
    sift_derived_cursor_find, sift_derived_granule_record, sift_derived_part_id,
    sift_f2agg_mcxt_create, sift_f2e_pg_bms_is_member, sift_pg_pp_call_c, sift_pg_pp_derived_op,
    sift_pg_pp_note_stat, sift_pg_pp_rel_op, sift_pg_pp_rel_schema,
};
use super::source::{
    derived_granule_span, derived_is_slice, derived_payload_base_granule, derived_payload_slot,
    preagg_dv_current,
};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2c_preagg_derived_ffi::derived_abi::{SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::f2c_preagg_derived_ffi::derived_demand_ffi::sift_derived_same_base;
use crate::f2c_preagg_derived_ffi::derived_v4_api::sift_derived_quarantine_guard;
use crate::f2e_f2agg_ffi::abi_readers::gds_nrows;
use crate::f2e_f2agg_ffi::host_free_ptr;
use crate::f2e_f2agg_ffi::preagg_elem::preds::sift_agg_preagg_pred_on_dim;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_core_ffi::horizon::{sift_horizon_read_unguard, sift_rs_r3_horizon_read_guard};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dvd_deserialize;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_granule_dir;
use crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use crate::r3_f2as_ffi::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_note_open(stored: *mut CSiftPreaggStored) {
    if stored.is_null() {
        return;
    }
    // SAFETY: `stored` checked non-null.
    unsafe {
        let sr = &mut *stored;
        if sr.open_noted {
            return;
        }
        sr.open_noted = true;
        sift_pg_pp_note_stat(6);
    }
}

unsafe extern "C" fn ensure_ledger_cb(arg: *mut c_void) {
    // SAFETY: runs inside `sift_derived_quarantine_guard`; `arg` is valid `CSiftPreaggStored`.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let sr = &mut *arg.cast::<CSiftPreaggStored>();
            let mut id = SiftDerivedLinkHeader::default();
            sift_pg_pp_derived_op(
                3,
                ptr::null_mut(),
                sr.index,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sr.binding,
                ptr::null_mut(),
                &mut id,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return;
            }
            let mut guarded = false;
            sift_rs_r3_horizon_read_guard(sr.index, &mut guarded, err);
            if has_err(err) {
                return;
            }
            let mut meta = super::abi::CSiftColMetaPageData {
                _pad0: [0; 16],
                compat_flags: 0,
                _pad1: [0; 32],
                manifest_version: 0,
                _pad2: [0; 24],
                total_rows: 0,
                _pad3: [0; 8],
                total_bytes: 0,
                _pad4: [0; 320],
            };
            sift_pg_pp_call_c(
                19,
                sr.index,
                ptr::addr_of_mut!(meta).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
            if has_err(err) {
                sift_horizon_read_unguard(sr.index, guarded);
                return;
            }
            let has_dir = sift_pg_pp_call_c(
                41,
                ptr::addr_of_mut!(meta).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
            if sr.granularity != SIFT_PREAGG_GLOBAL && has_dir {
                let mut cur: *mut c_void = ptr::null_mut();
                sift_pg_pp_call_c(
                    20,
                    sr.index,
                    ptr::addr_of_mut!(meta).cast(),
                    ptr::addr_of_mut!(sr.ledger).cast(),
                    ptr::addr_of_mut!(cur).cast(),
                    0,
                    0,
                    err,
                );
                sr.cursor = cur;
            } else {
                sift_pg_pp_call_c(
                    21,
                    sr.index,
                    ptr::addr_of_mut!(meta).cast(),
                    ptr::addr_of_mut!(sr.ledger).cast(),
                    ptr::null_mut(),
                    0,
                    0,
                    err,
                );
            }
            if has_err(err) {
                sift_horizon_read_unguard(sr.index, guarded);
                return;
            }
            if sr.ledger.header.derived_state != SIFT_DERIVED_READY
                || !sift_derived_same_base(&id, &sr.ledger.header)
            {
                if !sr.cursor.is_null() {
                    host_free_ptr(sr.cursor);
                }
                sr.cursor = ptr::null_mut();
                sift_horizon_read_unguard(sr.index, guarded);
                sr.rejected = true;
                return;
            }
            sr.derived_bytes = sr.ledger.header.total_derived_bytes;
            sr.guarded = guarded;
            sr.cd_cx = sift_f2agg_mcxt_create(sr.open_cx, c"sift preagg cd stamps".as_ptr(), err);
            if has_err(err) {
                return;
            }
            sr.ledger_ready = true;
            sift_preagg_stored_note_open(sr);
        });
    }
}

pub(crate) unsafe fn stored_ensure_ledger_inner(
    stored: *mut CSiftPreaggStored,
    err: *mut SiftErrBuf,
) -> bool {
    if stored.is_null() {
        return false;
    }
    // SAFETY: `stored` is valid.
    unsafe {
        let sr = &mut *stored;
        if sr.index.is_null() || sr.rejected {
            return false;
        }
        if sr.ledger_loaded {
            return sr.ledger_ready;
        }
        sr.ledger_loaded = true;
        let ix_oid = pg_rel_info(sr.index, false, err).oid;
        let base_oid = pg_rel_info(sr.binding.rel, false, err).oid;
        if has_err(err) {
            return false;
        }
        let mut plan_base = ix_oid;
        sift_pg_pp_derived_op(
            4,
            sr.heap,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut plan_base,
            ptr::null_mut(),
            err,
        );
        if has_err(err) || plan_base != base_oid {
            sr.rejected = true;
            return false;
        }
        let old = pg_mcxt_switch(sr.open_cx);
        let mut full = CSiftDerivedBase::default();
        sift_pg_pp_derived_op(
            1,
            sr.heap,
            sr.index,
            sr.binding.rel,
            ptr::null_mut(),
            &mut full,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        pg_mcxt_switch(old);
        if has_err(err) || full.rel.is_null() {
            sr.rejected = true;
            return false;
        }
        sr.binding = full;
        let mut gr = crate::r3_f2as_ffi::pg_req::SiftF2AsPgReq::sub(19)
            .p(0, sr.index)
            .p(1, (ensure_ledger_cb as *const ()).cast_mut().cast())
            .p(2, stored.cast())
            .p(
                3,
                c"could not be opened during execution"
                    .as_ptr()
                    .cast_mut()
                    .cast(),
            );
        let old_g = pg_mcxt_switch(sr.open_cx);
        let gst = crate::r3_f2as_ffi::pg_req::f2_ext_err(9, &mut gr, err);
        pg_mcxt_switch(old_g);
        if gst != sift_abi::SiftStatus::Ok || !gr.b[0] {
            sr.cursor = ptr::null_mut();
            sr.guarded = false;
            sr.rejected = true;
            return false;
        }
        sr.ledger_ready
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_ensure_ledger(stored: *mut CSiftPreaggStored) -> bool {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            stored_ensure_ledger_inner(stored, eb)
        })
    }
}

unsafe fn stored_cov_misses(
    s: *const CSiftPreaggStored,
    base: *mut c_void,
    schema: *const SiftColSchema,
    col_types: &[u8],
    req: *const CSiftPreaggCovReq,
    grain_out: &mut u8,
    err: *mut SiftErrBuf,
) -> c_int {
    *grain_out = 255;
    if req.is_null() || schema.is_null() {
        return 0;
    }
    // SAFETY: `s`, `req`, `schema` are valid.
    unsafe {
        let sr = &*s;
        let rr = &*req;
        if sr.plan_layout.ncubes <= 0 {
            return 0;
        }
        let mut best =
            rr.npred + rr.nreq + c_int::from(rr.range_leaf >= 0) + c_int::from(rr.month_leaf >= 0);
        let mut best_grain = 255u8;
        let mut implied: *mut c_void = ptr::null_mut();
        if rr.npred > 0 {
            sift_r3_rs_preagg_stored_implied_preds(
                s.cast(),
                base,
                schema.cast(),
                rr.preds.cast(),
                rr.npred,
                &mut implied,
                err,
            );
            if has_err(err) {
                return best;
            }
        }
        let cols = (*schema).cols.cast::<SiftColDef>();
        for c in 0..(sr.plan_layout.ncubes as usize) {
            let cd = &sr.plan_layout.cube[c];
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
                let ok = cube_has_req_leaf(
                    &cd.dim_leaf[..nd],
                    &cd.dim_kind[..nd],
                    col_types,
                    *rr.req_leaves.add(i),
                    !rr.req_is_str.is_null() && *rr.req_is_str.add(i),
                    !rr.req_month_inv.is_null() && *rr.req_month_inv.add(i),
                );
                if !ok {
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
        *grain_out = best_grain;
        best
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_sort(
    stored: *mut c_void,
    preferred: u32,
    heap: *mut c_void,
    base: *mut c_void,
    req: *const CSiftPreaggCovReq,
) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let n = pg_list_len(stored);
            if n < 2 {
                return;
            }
            let mut schema: *const SiftColSchema = ptr::null();
            if !base.is_null() {
                sift_pg_pp_rel_schema(
                    heap,
                    base,
                    &mut schema,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                );
                if has_err(err) {
                    return;
                }
            }
            let mut col_types = Vec::new();
            if !schema.is_null() && (*schema).ncols > 0 {
                let ncols = (*schema).ncols as usize;
                let cols = (*schema).cols.cast::<SiftColDef>();
                col_types.reserve(ncols);
                for i in 0..ncols {
                    col_types.push((*cols.add(i)).col_type);
                }
            }
            let nu = n as usize;
            let mut orig = Vec::with_capacity(nu);
            let mut arr = Vec::with_capacity(nu);
            for i in 0..nu {
                let s = pg_list_nth(stored, i as c_int).cast::<CSiftPreaggStored>();
                let mut grain = 255u8;
                let cov_miss = stored_cov_misses(s, base, schema, &col_types, req, &mut grain, err);
                let oid = pg_rel_info((*s).index, false, err).oid;
                if has_err(err) {
                    return;
                }
                orig.push(s);
                arr.push(StoredRankKey {
                    orig_idx: i,
                    oid,
                    cov_miss,
                    nblocks: (*s).nblocks,
                    cell_size: (*s).cell_size,
                    time_grain: grain,
                    ndims: (*s).ndims,
                    derived_bytes: (*s).derived_bytes,
                });
            }
            rank_stored_preaggs(&mut arr, preferred, BLCKSZ as u64);
            for (i, k) in arr.iter().enumerate() {
                pg_list_set_ptr(stored, i as c_int, orig[k.orig_idx].cast());
            }
        });
    }
}

pub(crate) unsafe fn stored_residual_inner(
    stored: *const CSiftPreaggStored,
    spec: *const CSiftAggSpec,
    err: *mut SiftErrBuf,
) -> *const CSiftAggSpec {
    // SAFETY: `stored` and `spec` are valid.
    unsafe {
        let ri = pg_rel_info((*stored).index, false, err);
        if has_err(err) || ri.indpred.is_null() || (*spec).vqual.is_null() {
            return spec;
        }
        let residual = pg_alloc_cur(size_of::<CSiftAggSpec>(), false).cast::<CSiftAggSpec>();
        *residual = *spec;
        (*residual).vqual = ptr::null_mut();
        (*residual).vqual_prune_n = 0;
        let n = pg_list_len((*spec).vqual);
        for i in 0..n {
            let clause = pg_list_nth((*spec).vqual, i);
            let imp = pg_pred_implied(clause, ri.indpred, true, err);
            if has_err(err) {
                return spec;
            }
            if !imp {
                (*residual).vqual = pg_list_append_ptr((*residual).vqual, clause, err);
                if has_err(err) {
                    return spec;
                }
                if i < (*spec).vqual_prune_n {
                    (*residual).vqual_prune_n += 1;
                }
            }
        }
        residual
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_residual(
    stored: *const CSiftPreaggStored,
    spec: *const CSiftAggSpec,
) -> *const CSiftAggSpec {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), spec, |eb| {
            stored_residual_inner(stored, spec, eb)
        })
    }
}

pub(crate) unsafe fn stored_close_inner(stored: *mut CSiftPreaggStored, err: *mut SiftErrBuf) {
    if stored.is_null() {
        return;
    }
    // SAFETY: `stored` is valid.
    unsafe {
        let sr = &mut *stored;
        if !sr.index.is_null() {
            if !sr.cursor.is_null() {
                host_free_ptr(sr.cursor);
            }
            if !sr.dv_cx.is_null() {
                sift_host_pg_mcxt_delete(sr.dv_cx.cast(), err);
            }
            if !sr.cd_cx.is_null() {
                sift_host_pg_mcxt_delete(sr.cd_cx.cast(), err);
            }
            sift_horizon_read_unguard(sr.index, sr.guarded);
            sift_pg_pp_rel_op(
                3,
                0,
                sr.index,
                100 + ACCESS_SHARE_LOCK,
                ptr::null(),
                ptr::null(),
                err,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_close(stored: *mut CSiftPreaggStored) {
    // SAFETY: runs inside PG FFI frame.
    unsafe { run_pg_ret(ptr::null_mut(), (), |eb| stored_close_inner(stored, eb)) }
}

pub(crate) unsafe fn stored_close_list_inner(stored: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: iterates PG List of `CSiftPreaggStored`.
    unsafe {
        let n = pg_list_len(stored);
        for i in 0..n {
            stored_close_inner(pg_list_nth(stored, i).cast(), err);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_close_list(stored: *mut c_void) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |eb| {
            stored_close_list_inner(stored, eb)
        })
    }
}

pub(crate) unsafe fn stored_record(
    stored: *mut CSiftPreaggStored,
    r#gen: u64,
    granule: u32,
    baseline: bool,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    // SAFETY: `stored` is valid.
    unsafe {
        if !stored_ensure_ledger_inner(stored, err) || has_err(err) {
            return ptr::null();
        }
        if !(*stored).cursor.is_null() {
            sift_derived_cursor_find(
                (*stored).cursor,
                &(*stored).ledger,
                r#gen,
                granule,
                baseline,
            )
        } else {
            sift_derived_granule_record(&(*stored).ledger, r#gen, granule)
        }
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
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    // SAFETY: `stored` and `desc` are valid.
    unsafe {
        let dr = &*desc;
        let rec = stored_record(stored, dr.part_gen, 0, false, err);
        if rec.is_null() || has_err(err) {
            return ptr::null();
        }
        let rr = &*rec;
        if rr.link.derived_gen == 0
            || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            || !preagg_dv_current(rr, dr)
            || !whole_part_ok(&*stored, rr, dr)
        {
            return ptr::null();
        }
        rec
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_part(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
) -> *const SiftDerivedRecord {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null(), |eb| {
            stored_part_inner(stored, desc, eb)
        })
    }
}

pub(crate) unsafe fn open_derived_part(
    index: *mut c_void,
    desc: *const SiftPartDesc,
    err: *mut SiftErrBuf,
) -> *const c_void {
    // SAFETY: opens derived part via `sift_r3_part_open_desc`.
    unsafe {
        let pid = sift_derived_part_id(index);
        let mut part: *mut c_void = ptr::null_mut();
        sift_r3_part_open_desc(index, desc.cast(), pid, &mut part, err);
        if has_err(err) {
            ptr::null()
        } else {
            part.cast_const()
        }
    }
}

pub(crate) unsafe fn stored_cd_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> *const c_void {
    if record.is_null() {
        return ptr::null();
    }
    // SAFETY: `stored` and `record` are valid.
    unsafe {
        let sr = &mut *stored;
        let rr = &*record;
        if (rr.link.flags & SIFT_DERIVED_BATCH_CD) == 0 {
            return ptr::null();
        }
        if sr.cd_part_gen == rr.link.derived_gen {
            return sr.cd;
        }
        sift_host_pg_mcxt_reset(sr.cd_cx.cast(), err);
        if has_err(err) {
            return ptr::null();
        }
        let old = pg_mcxt_switch(sr.cd_cx);
        let part = open_derived_part(sr.index, &rr.part, err);
        let mut cd: *const c_void = ptr::null();
        if !has_err(err) && !part.is_null() {
            sift_pg_pp_call_c(
                12,
                sr.index,
                record.cast_mut().cast(),
                part.cast_mut().cast(),
                ptr::addr_of_mut!(cd).cast(),
                0,
                0,
                err,
            );
        }
        pg_mcxt_switch(old);
        if has_err(err) {
            return ptr::null();
        }
        sr.cd = cd;
        sr.cd_part_gen = rr.link.derived_gen;
        sr.cd
    }
}

unsafe fn stored_dv(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const c_void {
    if record.is_null() {
        return ptr::null();
    }
    // SAFETY: `stored`, `record`, `o` are valid.
    unsafe {
        let sr = &mut *stored;
        let rr = &*record;
        if sr.dv_part_gen == rr.link.derived_gen {
            return sr.dv;
        }
        let or = &*o;
        let mut dir: *const c_void = ptr::null();
        sift_r3_part_granule_dir(or.rel, or.part, ptr::addr_of_mut!(dir).cast(), err);
        if has_err(err) {
            return ptr::null();
        }
        if sr.dv_cx.is_null() {
            sr.dv_cx = sift_f2agg_mcxt_create(
                sr.open_cx,
                c"sift packed preagg delete vector".as_ptr(),
                err,
            );
        } else {
            sift_host_pg_mcxt_reset(sr.dv_cx.cast(), err);
        }
        if has_err(err) {
            return ptr::null();
        }
        let old = pg_mcxt_switch(sr.dv_cx);
        let part = open_derived_part(sr.index, &rr.part, err);
        let batch_dv = (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
        let mut dv_io: *const c_void = ptr::null();
        if !has_err(err) && !part.is_null() {
            let ph = &*part.cast::<crate::f2d_storage_ffi::abi::CPartHeaderData>();
            let oh = &*or
                .part
                .cast::<crate::f2d_storage_ffi::abi::CPartHeaderData>();
            let (ng, nrows) = if batch_dv {
                (ph.ngranules, ph.nrows)
            } else {
                (oh.ngranules, oh.nrows)
            };
            let dptr = if batch_dv {
                dir.cast::<sift_abi::ffi::CSiftGranuleDesc>()
                    .add(derived_payload_base_granule(rr) as usize)
                    .cast::<c_void>()
            } else {
                dir
            };
            dv_io = dptr;
            sift_pg_pp_call_c(
                14,
                sr.index,
                record.cast_mut().cast(),
                part.cast_mut().cast(),
                ptr::addr_of_mut!(dv_io).cast(),
                u64::from(ng),
                nrows,
                err,
            );
        }
        pg_mcxt_switch(old);
        if has_err(err) {
            return ptr::null();
        }
        sr.dv = dv_io;
        sr.dv_part_gen = rr.link.derived_gen;
        sr.dv
    }
}

pub(crate) unsafe fn part_baseline_inner(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    dir: *const c_void,
    ng: u32,
    err: *mut SiftErrBuf,
) -> *const c_void {
    // SAFETY: `stored`, `record`, `dir` are valid.
    unsafe {
        sift_pg_pp_note_stat(106);
        let sr = &*stored;
        let rr = &*record;
        let part = open_derived_part(sr.index, &rr.part, err);
        if has_err(err) || part.is_null() {
            return ptr::null();
        }
        let ph = &*part.cast::<crate::f2d_storage_ffi::abi::CPartHeaderData>();
        if (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
            if ph.ngranules != ng {
                return ptr::null();
            }
            let mut dv_io = dir;
            sift_pg_pp_call_c(
                14,
                sr.index,
                record.cast_mut().cast(),
                part.cast_mut().cast(),
                ptr::addr_of_mut!(dv_io).cast(),
                u64::from(ng),
                ph.nrows,
                err,
            );
            return if has_err(err) { ptr::null() } else { dv_io };
        }
        let mut len = 0u64;
        let mut hdr_p: *mut c_void = ptr::null_mut();
        sift_r3_part_read_section(sr.index, part, SEC_DELVEC, &mut len, &mut hdr_p, err);
        if has_err(err) || hdr_p.is_null() || len < 48 || len > u64::from(u32::MAX) {
            return ptr::null();
        }
        // SiftDvHeaderData: magic@0(u32), version@4(u16), flags@6(u16), ngranules@8(u32), ndead_total@12(u32), part_gen@16(u64), dv_gen@24(u64)
        #[repr(C)]
        struct DvHdr {
            _m: u32,
            _v: u16,
            _f: u16,
            ngranules: u32,
            ndead_total: u32,
            part_gen: u64,
            dv_gen: u64,
        }
        let hdr = &*hdr_p.cast::<DvHdr>();
        if hdr.ngranules != ng
            || hdr.part_gen != rr.link.src_gen
            || hdr.dv_gen == 0
            || hdr.dv_gen > rr.link.src_dv_gen
            || hdr.ndead_total != rr.link.src_ndead
        {
            return ptr::null();
        }
        let rows = pg_alloc_cur((ng as usize) * size_of::<u16>(), false).cast::<u16>();
        for g in 0..ng {
            *rows.add(g as usize) = gds_nrows(dir, g) as u16;
        }
        let mut hz = [0u8; 552];
        sift_pg_pp_call_c(
            40,
            hz.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            err,
        );
        if has_err(err) {
            return ptr::null();
        }
        let mut why: *const c_char = ptr::null();
        let mut dv_out: *mut c_void = ptr::null_mut();
        sift_r3_dvd_deserialize(
            hdr_p.cast(),
            len as u32,
            rr.link.src_gen,
            hdr.dv_gen,
            rows,
            hz.as_ptr().cast(),
            &mut why,
            ptr::addr_of_mut!(dv_out).cast(),
            err,
        );
        if has_err(err) { ptr::null() } else { dv_out }
    }
}

pub(crate) unsafe fn gran_baseline_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const c_void {
    // SAFETY: pointers valid.
    unsafe {
        let rr = &*record;
        let or = &*o;
        let (dv_rec, g) = if (rr.link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
            (record, derived_payload_slot(rr, or.g))
        } else {
            (stored_record(stored, rr.link.src_gen, 0, true, err), or.g)
        };
        if has_err(err) || dv_rec.is_null() {
            return ptr::null();
        }
        let dv = stored_dv(stored, dv_rec, o, err);
        if has_err(err) || dv.is_null() {
            ptr::null()
        } else {
            sift_dv_granule(dv.cast(), g).cast()
        }
    }
}
