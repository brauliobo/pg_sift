use crate::am::index_maintenance::{cm_peek_format, sift_r3_lock_rel_name_try};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED,
    attribute_info, cm_pstrdup, cm_rel_info, option_text,
};
use crate::host::table::sift_rs_col_ops_of_major;
use crate::host::types::{CJrnlCoversInfo, CServingCandInfo, CSiftConnSpec, CSiftConnSpecs};
use crate::leaves::access;
use crate::scope::journal::SiftConnStampC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::server::index_open;
use sift_pg_base::pg::server::table_open;
use sift_pg_sys::pg::get_attnum;
use sift_pg_sys::pg::pfree;

pub fn cm_in_service_major(idx: &HostRel) -> Result<u16, SiftError> {
    unsafe {
        let info = crate::am::relation_access::rel_info(idx);
        if !info.is_col || crate::host::agg::sift_index_quarantined(idx.as_ptr()) {
            return Ok(0);
        }
        let (status, major, flags) = cm_peek_format(idx)?;
        Ok(if status == SIFT_FMT_KNOWN as u64 && (flags & u64::from(SIFT_META_QUARANTINED)) == 0 { major } else { 0 })
    }
}

pub fn cm_col_ops(idx: &HostRel) -> Result<*const c_void, SiftError> {
    unsafe {
        let info = crate::am::relation_access::rel_info(idx);
        if !info.cache.is_null() {
            return Ok(*(info.cache.cast::<*const c_void>()));
        }
        crate::common::col_ops_for_index(idx)
    }
}

pub fn sift_r3_conn_jrnl_covers_info_try(heap: &HostRel, index: &HostRel) -> Result<CJrnlCoversInfo, SiftError> {
    unsafe {
        let mut out = CJrnlCoversInfo::default();
        let info = crate::am::relation_access::rel_info(index);
        out.index_ready = info.ready_and_live;
        out.indisvalid = info.valid;
        out.indislive = info.ready_and_live;
        out.is_col_index = info.is_col;
        if !(info.ready_and_live && info.valid && info.is_col) {
            return Ok(out);
        }
        out.is_partial = host_out(false, |o, eb| access::sift_cm_has_predicate(index.as_ptr().cast(), o, eb))?;
        if out.is_partial {
            return Ok(out);
        }
        out.jrnl_on = host_out(false, |o, eb| sift_r3_conn_jrnl_on_try(index.as_ptr(), o, eb))?;
        if !out.jrnl_on {
            return Ok(out);
        }
        let ops = cm_col_ops(index)?;
        let flags = access::sift_cm_format_flags(ops.cast_mut());
        let major = flags.major as u16;
        let rk = option_text(index, 21).0.unwrap_or(c"auto");
        let tctid = crate::host::agg::sift_rs_col_track_ctid(flags.tracks_addresses, rk);
        out.format_major = major;
        out.track_ctid = tctid;
        if major != COL_FORMAT2_MAJOR && !tctid {
            let key = crate::host::f1::row_key_attno_impl(index, heap)?;
            if key > 0 && attribute_info(crate::am::relation_access::rel_info(heap).desc, key).not_null {
                out.key_not_null_validated =
                    host_out(false, |o, eb| access::sift_cm_not_null(u64::from(heap.oid()), i64::from(key), o, eb))?;
            }
        }
        Ok(out)
    }
}

/// `None` stands for the active snapshot.
pub fn sift_r3_conn_snap_xmin(snap: Option<&HostSnap>) -> u32 {
    crate::leaves::safe::snapshot(snap).xmin as u32
}

pub fn sift_r3_conn_rel_is_f1_index_try(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        if rel.kind() != b'i' {
            return Ok(false);
        }
        let ops = cm_col_ops(rel)?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16 != COL_FORMAT2_MAJOR)
    }
}

pub fn sift_r3_conn_jrnl_changed_try(
    heap: &HostRel,
    index: &HostRel,
    stamp: Option<&sift_abi::ffi::CSiftConnStamp>,
    snap: Option<&HostSnap>,
    cap: u32,
    heap_rows: bool,
    out_keys: Option<&mut core::mem::MaybeUninit<crate::scope::journal::SiftConnKeysC>>,
) -> Result<c_int, SiftError> {
    let c_res = unsafe {
        host_out(0i64, |res_out, eb| {
            access::sift_cm_journal_changed(
                index.as_ptr().cast(),
                heap.as_ptr().cast(),
                stamp.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast()),
                snap.map_or(ptr::null_mut(), HostSnap::as_ptr).cast(),
                u64::from(cap),
                heap_rows,
                out_keys.map_or(ptr::null_mut(), |k| k.as_mut_ptr().cast()),
                res_out,
                eb,
            )
        })
    }?;
    Ok(c_res as c_int)
}

pub fn sift_r3_conn_jrnl_unchanged_try(
    heap: &HostRel,
    index: &HostRel,
    stamp: &sift_abi::ffi::CSiftConnStamp,
    snap: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    let snap = snap.map_or(ptr::null_mut(), HostSnap::as_ptr);
    unsafe {
        let (mut has_fn, mut unchanged) = (false, false);
        host_result!(access::sift_cm_unchanged(
            index.as_ptr().cast(),
            heap.as_ptr().cast(),
            stamp,
            snap.cast(),
            &mut has_fn,
            &mut unchanged
        ))?;
        if has_fn {
            return Ok(unchanged);
        }
        let cx = crate::am::relation_access::create_cur_mcxt(c"sift dimension journal")?;
        let res = (|| -> Result<bool, SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut why = 0;
            crate::host::table::sift_rs_jrnl_vouches(heap, index, stamp, snap.as_ref(), &mut why)?;
            if why != SIFT_CONN_OK {
                return Ok(false);
            }
            let mut ins = 0u64;
            crate::host::table::sift_rs_jrnl_inserted_rows(heap, index, stamp, snap.as_ref(), &mut ins)?;
            if ins != 0 {
                return Ok(false);
            }
            let mut keys = crate::scope::journal::SiftConnKeysC::default();
            crate::host::table::sift_rs_jrnl_changed(
                heap,
                index,
                stamp,
                snap.as_ref(),
                0,
                true,
                (&raw mut keys).cast(),
                &mut why,
            )?;
            Ok(why == SIFT_CONN_OK)
        })();
        pg_mcxt_delete(cx);
        res
    }
}

pub fn sift_r3_conn_collect_serving_cands_try(
    parent: &HostRel,
    key: i16,
) -> Result<(*mut CServingCandInfo, c_int), SiftError> {
    unsafe {
        let oids = crate::common::rel_index_oids(parent)?;
        let n = oids.len();
        let cands = if n > 0 { crate::common::palloc_array::<CServingCandInfo>(n, true)? } else { ptr::null_mut() };
        let cand_s = sift_pg_base::view::counted_mut(cands, n);
        let deaf = crate::track::swap::sift_rs_col_track_deaf(parent)?.is_some();
        for (i, ioid) in oids.into_iter().enumerate() {
            let idx = guard(|| index_open(ioid, ACCESS_SHARE_LOCK))?;
            let per_idx = (|| -> Result<(), SiftError> {
                let info = cm_rel_info(idx);
                let cand = &mut cand_s[i];
                cand.index_oid = ioid;
                cand.is_sift_col = info.is_col;
                cand.is_ready = info.ready_and_live;
                cand.is_valid = info.valid;
                cand.parent_track_deaf = deaf;
                if !(cand.is_sift_col && cand.is_ready && cand.is_valid) {
                    return Ok(());
                }
                let rk = option_text(&*idx, 21).0.unwrap_or(c"auto");
                let auto_or_off = sift_col_am::am_orch::conn_rk_is_auto_or_off(rk.to_str().unwrap_or(""));
                cand.track_changes = cm_pstrdup(rk)?;
                if !auto_or_off {
                    let keys = sift_pg_base::view::slice_i32(info.keys, info.nkeys as i32);
                    for (k, &attkey) in keys.iter().enumerate() {
                        let aq = attribute_info(info.desc, (k + 1) as i16);
                        if sift_pg_base::cstr::cstr_bytes(aq.name) == rk.to_bytes() {
                            cand.tracks_key = attkey == key;
                            break;
                        }
                    }
                }
                let mut ic_res = i64::from(key);
                host_result!(access::sift_cm_index_column(idx.cast(), &mut ic_res))?;
                cand.covers_key_col = ic_res != 0;
                if auto_or_off && !deaf {
                    cand.f2_jid_uninspected_ok =
                        crate::host::f2_store::resolve_identity(parent, &*idx, key, false)?.status == 0;
                }
                if sift_col_am::am_orch::conn_cand_wants_service_major(
                    auto_or_off,
                    cand.f2_jid_uninspected_ok,
                    rk.to_str().unwrap_or(""),
                    cand.covers_key_col,
                    cand.tracks_key,
                ) {
                    let maj = cm_in_service_major(&*idx)?;
                    cand.in_service_major = maj;
                    if maj != 0 {
                        let ops = host_out(ptr::null(), |o, eb| sift_rs_col_ops_of_major(maj, o, eb))?;
                        cand.accepts_auto_key = access::sift_cm_format_flags(ops.cast_mut()).auto_key;
                        if maj == COL_FORMAT2_MAJOR {
                            cand.f2_jid_inspected_ok =
                                crate::host::f2_store::resolve_identity(parent, &*idx, key, true)?.status == 0;
                        }
                    }
                }
                Ok(())
            })();
            index_close(idx, ACCESS_SHARE_LOCK);
            per_idx?;
        }
        Ok((cands, n as c_int))
    }
}

pub fn sift_r3_conn_resolve_parent_rel_try(
    heap: &HostRel,
    index: &HostRel,
    spec: &CSiftConnSpec,
) -> Result<(c_int, Option<sift_pg_base::pg::OpenRel>, i16), SiftError> {
    unsafe {
        let hoid = heap.oid();
        let poid = crate::common::resolve_scope_rel(
            hoid,
            (!spec.parent_schema.is_null()).then(|| core::ffi::CStr::from_ptr(spec.parent_schema)),
            core::ffi::CStr::from_ptr(spec.parent_table),
            ACCESS_SHARE_LOCK,
            false,
        )?;
        let fk = get_attnum(hoid, spec.fk);
        let fk_ok = if fk != 0 {
            let mut ic_res = i64::from(fk);
            host_result!(access::sift_cm_index_column(index.as_ptr().cast(), &mut ic_res))?;
            ic_res != 0
        } else {
            false
        };
        let fk_int = fk_ok
            && crate::host::f1::sift_conn_integer_type(
                attribute_info(crate::am::relation_access::rel_info(heap).desc, fk).type_oid,
            );
        let err = crate::host::agg::sift_rs_col_conn_parent_err(fk_ok, fk_int, poid == hoid, true, true);
        if err != 0 {
            return Ok((err, None, 0));
        }
        let raw = guard(|| table_open(poid, ACCESS_SHARE_LOCK))?;
        let parent =
            sift_pg_base::pg::OpenRel::from_open(raw).ok_or_else(|| SiftError::invariant("missing parent table"))?;
        let plain = crate::am::relation_access::cm_rel_info(parent.as_ptr().cast()).plain_heap;
        let key = if plain { get_attnum(poid, spec.parent_key) } else { 0 };
        let err = crate::host::agg::sift_rs_col_conn_parent_err(true, true, false, plain, key != 0);
        Ok((err, Some(parent), key))
    }
}

pub fn sift_r3_conn_major_of_try(indexoid: u32) -> Result<u16, SiftError> {
    let idx = sift_pg_base::pg::OpenRel::<sift_pg_base::pg::IndexRel>::open(
        indexoid,
        sift_pg_base::pg::LockMode::ACCESS_SHARE,
    )?;
    let (status, major, _) = cm_peek_format(&idx)?;
    Ok(if status == SIFT_FMT_KNOWN as u64 { major } else { 0 })
}

pub fn sift_r3_conn_rel_name_try(oid: u32) -> Result<*mut c_char, SiftError> {
    sift_r3_lock_rel_name_try(oid)
}

pub fn sift_r3_conn_format_major_try(index: &HostRel) -> Result<u16, SiftError> {
    unsafe {
        let ops = cm_col_ops(index)?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16)
    }
}

pub fn sift_r3_conn_route_format1_precheck_try(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let rk = option_text(index, 21).0.unwrap_or(c"auto");
        let cn = option_text(index, 8).0.unwrap_or(c"");
        if sift_col_am::am_orch::is_scope_journal_opts(rk.to_str().unwrap_or(""), cn.to_str().unwrap_or("")) {
            return Ok(true);
        }
        let (mut cc_i1, mut cc_p2, mut cc_u0) = (0i64, ptr::null_mut(), 0u64);
        host_result!(access::sift_cm_children(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            &mut cc_p2,
            &mut cc_i1,
            &mut cc_u0
        ))?;
        let (n, arr, origin) = (cc_i1 as usize, cc_p2.cast::<u32>(), cc_u0 as u32);
        let found = (|| -> Result<bool, SiftError> {
            for &child in sift_pg_base::view::slice_i32(arr, n as i32) {
                let rel = host_out(ptr::null_mut(), |o, eb| access::sift_cm_get_relation(u64::from(child), o, eb))?;
                let mut is_col = false;
                if !rel.is_null() {
                    let rinfo = cm_rel_info(rel.cast());
                    is_col = rinfo.am != rinfo.sift_am && rinfo.is_col;
                    let mut eb = SiftErrBuf::default();
                    let _ = access::sift_cm_close_relation(rel, &mut eb);
                }
                if is_col && sift_r3_conn_major_of_try(child)? == SIFT_FORMAT_MAJOR as u16 {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        if !arr.is_null() {
            pfree(arr.cast());
        }
        if found? {
            return Ok(true);
        }
        if n > 0 {
            let u = crate::scope::tramps::scope_users_vec(origin)?;
            return Ok(!u.is_empty());
        }
        Ok(false)
    }
}

sift_pg_base::pg_status! {
    pub fn sift_r3_conn_jrnl_on_try(index: *mut HostRel, out: *mut bool);
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_conn_specs_try(index: *mut HostRel, out_specs: *mut *mut CSiftConnSpecs) => *out_specs = crate::host::f1::sift_conn_specs(index.as_ref()).cast();
    pub sift_r3_conn_jrnl_inserted_rows_try(heap: *mut HostRel, index: *mut HostRel, from: *const SiftConnStampC, out_rows: *mut u64) => *out_rows = ((*(*crate::am::index_api::sift_col_ops(index.as_ref()).cast::<crate::am::relation_access::ColFormatOpsVtbl>()).journal).inserted_rows)(heap, index, from);
    pub sift_r3_conn_journal_alter_try(heap: *mut HostRel, index: *mut HostRel) => ((*(*crate::am::index_api::sift_col_ops(index.as_ref()).cast::<crate::am::relation_access::ColFormatOpsVtbl>()).journal).alter)(heap, index);
    pub sift_r3_conn_jrnl_take_try(heap: *mut HostRel, index: *mut HostRel, snap: *mut HostSnap, stamp: *mut SiftConnStampC, out_why: *mut c_int) => *out_why = ((*(*crate::am::index_api::sift_col_ops(index.as_ref()).cast::<crate::am::relation_access::ColFormatOpsVtbl>()).journal).take)(heap, index, snap, stamp);
    pub sift_r3_conn_jrnl_vouches_try(heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, out_why: *mut c_int) => *out_why = ((*(*crate::am::index_api::sift_col_ops(index.as_ref()).cast::<crate::am::relation_access::ColFormatOpsVtbl>()).journal).vouches)(heap, index, stamp, snap);
}
