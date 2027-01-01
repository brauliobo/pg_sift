pub use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_META_QUARANTINED,
};
use crate::admin::{CR3ShmNote, CSiftIxScan};
pub use crate::am::connection_journal::{
    cm_col_ops, cm_in_service_major, sift_r3_conn_collect_serving_cands_try, sift_r3_conn_format_major_try,
    sift_r3_conn_journal_alter_try, sift_r3_conn_jrnl_changed_try, sift_r3_conn_jrnl_covers_info_try,
    sift_r3_conn_jrnl_inserted_rows_try, sift_r3_conn_jrnl_on_try, sift_r3_conn_jrnl_take_try,
    sift_r3_conn_jrnl_unchanged_try, sift_r3_conn_jrnl_vouches_try, sift_r3_conn_major_of_try,
    sift_r3_conn_rel_is_f1_index_try, sift_r3_conn_rel_name_try, sift_r3_conn_resolve_parent_rel_try,
    sift_r3_conn_route_format1_precheck_try, sift_r3_conn_snap_xmin, sift_r3_conn_specs_try,
    sift_r3_conn_table_close_nolock_try,
};
pub use crate::am::index_maintenance::{
    CostEstimateOut, cm_peek_format, sift_r3_col_ambeginscan_run_try, sift_r3_col_ambulkdelete_run_try,
    sift_r3_col_amcanreturn_run_try, sift_r3_col_amcostestimate_run_try, sift_r3_col_aminsert_run_try,
    sift_r3_col_amvacuumcleanup_run_try, sift_r3_col_default_opclass_present_try, sift_r3_col_ops_buildphasename_try,
    sift_r3_col_ops_first_build_phase, sift_r3_col_vacuum_stats_try, sift_r3_lock_build_ops_info_try,
    sift_r3_lock_build_option_try, sift_r3_lock_child_relid_try, sift_r3_lock_collect_auto_parents_try,
    sift_r3_lock_collect_named_parents_try, sift_r3_lock_conditional_oid_try, sift_r3_lock_db_has_extension_try,
    sift_r3_lock_evtrig_parsetree, sift_r3_lock_get_conflicts_try, sift_r3_lock_held_by_me,
    sift_r3_lock_is_plain_heap_am_try, sift_r3_lock_is_plain_heap_try, sift_r3_lock_log_waiting_try,
    sift_r3_lock_ordinary_col_index, sift_r3_lock_prelock_parent_try, sift_r3_lock_rel_name_try,
    sift_r3_lock_stmt_idxname, sift_r3_lock_unlock_oid_try, sift_r3_lock_wait_for_lockers_try,
};
pub use crate::host::types::{EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR};
use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftColFormatOps, SiftColOptions};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_sys::pg::{IndexBuildResult, ScanKeyData};
pub const COL_FORMAT2_MAJOR: u16 = 2;
pub use crate::host::table::sift_r3_raise_err_try;
pub use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_cstr_to_text,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_pfree, sift_cpg_rel_close,
    sift_cpg_rel_kind, sift_cpg_rel_must_exist, sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_rel_open, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close,
    sift_cpg_table_open,
};
#[inline]
pub unsafe fn sift_cpg_palloc(
    cx: *mut sift_abi::HostMemCtx,
    sz: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg_prim::sift_cpg_palloc(cx, sz, zero, out, err) }
}
pub use crate::pg_prim::sift_cpg_mcxt_create;
#[inline]
pub(crate) fn create_cur_mcxt(name: &core::ffi::CStr) -> Result<*mut HostMemCtx, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_cpg_mcxt_create(sift_cpg_mcxt_current(), name.as_ptr(), true, o, eb)
    })
}
pub use sift_pg_base::pg::mcxt::{mcxt_current as sift_cpg_mcxt_current, mcxt_switch as sift_cpg_mcxt_switch};
unsafe extern "C" {
    pub fn sift_col_options(index: *mut HostRel) -> *const SiftColOptions;
}
#[repr(C)]
pub(crate) struct RelationInfo {
    pub am: u32,
    pub heap_oid: u32,
    pub is_col: bool,
    pub file_number: u32,
    pub sift_am: u32,
    pub natts: i16,
    pub nkeys: i16,
    pub created_in_xact: bool,
    pub plain_heap: bool,
    pub valid: bool,
    pub ready_and_live: bool,
    pub partitioned: bool,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub keys: *const i16,
    pub cache: *mut c_void,
    pub index_context: *mut HostMemCtx,
}
unsafe extern "C" {
    pub(crate) fn cm_rel_info(rel: *mut HostRel) -> RelationInfo;
}
#[repr(C)]
pub(crate) struct AttributeInfo {
    pub raw: *mut u8,
    pub name: *const c_char,
    pub type_oid: u32,
    pub collation: u32,
    pub len: i16,
    pub typmod: i32,
    pub by_value: bool,
    pub not_null: bool,
}
unsafe extern "C" {
    pub(crate) fn attribute_info(desc: *mut sift_abi::PgTupleDesc, attno: i16) -> AttributeInfo;
}
#[inline]
pub unsafe fn cm_opt_str_raw(index: &HostRel, field_id: i64) -> (*const c_char, i64) {
    unsafe {
        let o = sift_col_options(index.as_ptr());
        let option_string = access::sift_cm_option_string((o as *mut u8).cast(), field_id);
        (option_string.value.cast(), option_string.offset)
    }
}
/// The field must name a string and the index options must stay unchanged while borrowed.
pub(super) unsafe fn option_text(index: &HostRel, field: i64) -> (Option<&core::ffi::CStr>, i64) {
    let (p, off) = unsafe { cm_opt_str_raw(index, field) };
    ((!p.is_null()).then(|| unsafe { core::ffi::CStr::from_ptr(p) }), off)
}
#[inline]
pub unsafe fn cm_pstrdup(s: *const c_char) -> Result<*mut c_char, SiftError> {
    unsafe {
        let len = sift_pg_base::cstr::cstr_bytes(s).len();
        let dst = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_palloc(sift_cpg_mcxt_current().cast(), len + 1, false, out, eb)
        })?;
        sift_pg_base::guard::copy_opt(s.cast::<u8>(), dst.cast::<u8>(), len + 1);
        Ok(dst.cast())
    }
}
pub unsafe fn sift_r3_cache_stats_init(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        crate::pg_prim::init_srf(fcinfo.as_ptr())?;
        host_result!(access::sift_cm_cache_stats_init(fcinfo.as_ptr().cast()))
    }
}
pub unsafe fn put_backend_cache_stats(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        for i in 0.. {
            let mut evicted = 0;
            let Some(kind) = crate::host::sys::sift_cache_kind_at(i, &mut evicted).as_ref() else { break };
            let counts = kind.counts.cast::<[u64; 2]>().as_ref().copied();
            let [hits, misses] = counts.unwrap_or_default();
            let used = kind.bytes.map(|bytes| bytes(kind.ctx));
            let budget = crate::host::sys::sift_cache_limit_bytes();
            let vals = [
                crate::pg_prim::cstr_to_text_z(c"backend".as_ptr())?,
                crate::pg_prim::cstr_to_text_z(kind.name)?,
                hits as usize,
                misses as usize,
                evicted as usize,
                used.unwrap_or_default() as usize,
                budget as usize,
                0,
            ];
            let nulls = [false, false, counts.is_none(), counts.is_none(), false, used.is_none(), false, true];
            let rsi = access::sift_cm_call_info(fcinfo.as_ptr().cast(), 0).result_info;
            host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_shm_put_row(
    fcinfo: &HostCallInfo,
    name: &[u8],
    size: Option<u64>,
    reason: Option<&[u8]>,
) -> Result<(), SiftError> {
    unsafe {
        let text =
            |s: &[u8]| host_out(0usize, |out, eb| sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as i32, out, eb));
        let mut vals = [0usize; 8];
        let nulls = [false, true, size.is_none(), true, true, true, false, reason.is_none()];
        vals[0] = text(name)?;
        vals[2] = size.unwrap_or_default() as usize;
        vals[6] = usize::from(size.is_some());
        if let Some(reason) = reason {
            vals[7] = text(reason)?;
        }
        let rsi = access::sift_cm_call_info(fcinfo.as_ptr().cast(), 0).result_info;
        host_result!(sift_cpg_srf_put(rsi.cast(), vals.as_ptr(), nulls.as_ptr()))
    }
}
pub unsafe fn sift_r3_proj_filter_served_pg(
    heap_oid: u32,
    filter: *const c_char,
    index_oid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let h_oid = host_out(0u32, |o, eb| sift_cpg_rel_must_exist(heap_oid, o, eb))?;
        let i_oid = host_out(0u32, |o, eb| sift_cpg_rel_must_exist(index_oid, o, eb))?;
        let heap = host_out(ptr::null_mut(), |o, eb| sift_cpg_rel_open(h_oid, ACCESS_SHARE_LOCK, o, eb))?;
        let idx = match host_out(ptr::null_mut(), |o, eb| sift_cpg_rel_open(i_oid, ACCESS_SHARE_LOCK, o, eb)) {
            Ok(v) => v,
            Err(e) => {
                sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
                return Err(e);
            }
        };
        let info = cm_rel_info(idx);
        let res = if (*idx).kind() != b'i' || !info.is_col || info.heap_oid != (*heap).oid() {
            let iname = (*idx).name();
            let hname = (*heap).name();
            let msg =
                sift_pg_base::cstr::cstring_lossy(std::format!("\"{iname}\" is not a sift_col index of \"{hname}\""));
            host_result!(sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null())).map(|()| false)
        } else {
            host_out(false, |o, eb| {
                access::sift_cm_proj_filter_served_pg(heap.cast(), idx.cast(), filter as *mut _, o, eb)
            })
        };
        sift_cpg_rel_close(idx, ACCESS_SHARE_LOCK);
        sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
        res
    }
}
pub unsafe fn sift_r3_proj_quote_ident(ident: *const c_char) -> Result<*const c_char, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        access::sift_cm_proj_quote_ident(false, 0, (ident as *mut u8).cast(), o, eb)
    })
    .map(|p| p.cast_const().cast())
}
pub fn sift_r3_proj_source_qualname(source: u32) -> Result<*mut c_char, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        access::sift_cm_proj_quote_ident(true, source as u64, ptr::null_mut(), o, eb)
    })
    .map(|p| p.cast())
}
pub fn sift_r3_ix_att_pos_pg(ix: &sift_abi::HostRel, att: i16) -> Result<c_int, SiftError> {
    let Some(shape) = ix.index() else { return Ok(0) };
    for i in 0..shape.columns {
        if ix.index_attno(i) == Some(att) {
            let ok = host_out(false, |o, eb| unsafe {
                access::sift_cm_ix_att_pos_pg(ix.as_ptr().cast(), (i + 1) as i64, o, eb)
            })?;
            return Ok(if ok { (i + 1) as c_int } else { 0 });
        }
    }
    Ok(0)
}
pub unsafe fn sift_r3_col_format1_only_try(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let hoid = cm_rel_info(index.as_ptr()).heap_oid;
        let heap = host_out(ptr::null_mut(), |o, eb| sift_cpg_table_open(hoid, ACCESS_SHARE_LOCK, o, eb))?;
        let res = host_out(false, |o, eb| crate::host::table::sift_rs_conn_route_format1(heap, index.as_ptr(), o, eb));
        sift_cpg_table_close(heap, NO_LOCK);
        res
    }
}
pub unsafe fn sift_r3_col_reset_test_workers() {
    unsafe { crate::am::relation_access::sift_cm_reset_workers() };
}
pub unsafe fn sift_r3_col_quarantine_skips_try(index: &HostRel, skip_kind: c_int, out_skip: &mut bool) {
    unsafe { *out_skip = crate::host::agg::sift_quarantine_skips(index.as_ptr(), skip_kind as u32) };
}
unsafe extern "C" {
    pub(crate) fn sift_cm_reset_workers();
}
sift_pg_base::pg_status! {
    pub fn sift_r3_require_stats_reader(what: *const c_char);
    pub fn sift_r3_proj_validate_stmt(sql: *const c_char, nleaves: c_int, with: bool, filtered: bool);
}
unsafe extern "C" {
    pub fn sift_r3_shm_notes_copy(copy: *mut CR3ShmNote) -> c_int;
    pub fn sift_r3_ix_rel_can_ios(rel: *mut HostRel, snap: *mut sift_abi::HostSnap) -> bool;
}
sift_pg_base::pg_status! {
    pub fn sift_r3_ixscan_open_and_rescan(s: *mut CSiftIxScan, keys: *mut ScanKeyData);
    pub fn sift_r3_ixscan_next_non_ios(s: *mut CSiftIxScan, slot_out: *mut *mut HostSlot);
    pub fn sift_r3_ixscan_next_tid(s: *mut CSiftIxScan, has_tid_out: *mut bool, blk_out: *mut u32);
    pub fn sift_r3_ixscan_vm_all_visible(s: *mut CSiftIxScan, blk: u32, vis_out: *mut bool);
    pub fn sift_r3_ixscan_index_row(s: *mut CSiftIxScan, blk: u32, slot_out: *mut *mut HostSlot);
    pub fn sift_r3_ixscan_fetch_heap(s: *mut CSiftIxScan, found_out: *mut bool);
    pub fn sift_r3_ixscan_slot_pair(slot: *mut HostSlot, att0: i16, att1: i16, a: *mut usize, na: *mut bool, b: *mut usize, nb: *mut bool);
    pub fn sift_r3_ixscan_end_pg(s: *mut CSiftIxScan);
    pub fn sift_r3_col_ops_flush_held_try(ops: *const SiftColFormatOps);
    pub fn sift_r3_col_ops_check_build_try(ops: *const SiftColFormatOps, heap: *mut HostRel, index: *mut HostRel);
    pub fn sift_r3_col_ambuild_run_try(ops: *const SiftColFormatOps, heap: *mut HostRel, index: *mut HostRel, info: *mut sift_abi::PgIndexInfo, out_res: *mut *mut IndexBuildResult);
    pub fn sift_r3_col_ambuildempty_run_try(ops: *const SiftColFormatOps, index: *mut HostRel);
}
