pub use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_META_QUARANTINED,
};
use crate::admin::CSiftIxScan;
pub use crate::am::connection_journal::{
    cm_col_ops, cm_in_service_major, sift_r3_conn_collect_serving_cands_try, sift_r3_conn_format_major_try,
    sift_r3_conn_journal_alter_try, sift_r3_conn_jrnl_changed_try, sift_r3_conn_jrnl_covers_info_try,
    sift_r3_conn_jrnl_inserted_rows_try, sift_r3_conn_jrnl_on_try, sift_r3_conn_jrnl_take_try,
    sift_r3_conn_jrnl_unchanged_try, sift_r3_conn_jrnl_vouches_try, sift_r3_conn_major_of_try,
    sift_r3_conn_rel_is_f1_index_try, sift_r3_conn_rel_name_try, sift_r3_conn_resolve_parent_rel_try,
    sift_r3_conn_route_format1_precheck_try, sift_r3_conn_snap_xmin, sift_r3_conn_specs_try,
};
pub use crate::am::index_maintenance::{
    cm_peek_format, sift_r3_col_ambeginscan_run_try, sift_r3_col_ambulkdelete_run_try, sift_r3_col_amcanreturn_run_try,
    sift_r3_col_aminsert_run_try, sift_r3_col_amvacuumcleanup_run_try, sift_r3_col_default_opclass_present_try,
    sift_r3_col_ops_buildphasename_try, sift_r3_col_ops_first_build_phase, sift_r3_col_vacuum_stats_try,
    sift_r3_lock_build_ops_info_try, sift_r3_lock_build_option_try, sift_r3_lock_child_relid_try,
    sift_r3_lock_collect_auto_parents_try, sift_r3_lock_collect_named_parents_try, sift_r3_lock_conditional_oid_try,
    sift_r3_lock_db_has_extension_try, sift_r3_lock_evtrig_parsetree, sift_r3_lock_get_conflicts_try,
    sift_r3_lock_held_by_me, sift_r3_lock_is_plain_heap_am_try, sift_r3_lock_is_plain_heap_try,
    sift_r3_lock_log_waiting_try, sift_r3_lock_prelock_parent_try, sift_r3_lock_rel_name_try,
    sift_r3_lock_unlock_oid_try, sift_r3_lock_wait_for_lockers_try,
};
pub use crate::host::types::{EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR};
use crate::leaves::access;
use crate::pg_prim::text_datum_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftColFormatOps, SiftColOptions};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::table_open;
use sift_pg_sys::pg::{IndexBuildResult, ScanKeyData};
pub const COL_FORMAT2_MAJOR: u16 = 2;
pub use crate::host::table::sift_r3_raise_err_try;
pub use crate::pg_prim::sift_cpg_mcxt_create;
pub use crate::pg_prim::{sift_cpg_arg_cstr, sift_cpg_rel_must_exist, sift_cpg_result_row, sift_cpg_srf_put};
#[inline]
pub(crate) fn create_cur_mcxt(name: &core::ffi::CStr) -> Result<*mut HostMemCtx, SiftError> {
    host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_cpg_mcxt_create(sift_cpg_mcxt_current().as_ref(), name.as_ptr(), true, o, eb)
    })
}
pub use sift_pg_base::pg::mcxt::{mcxt_current as sift_cpg_mcxt_current, mcxt_switch as sift_cpg_mcxt_switch};
#[repr(C)]
#[derive(Debug)]
pub struct SiftColOptionsC {
    pub maintenance: sift_pg_base::abi::sift_types::CSiftMaintOptions,
    pub compact_l0_threshold: c_int,
    pub dead_scale_factor: f64,
    pub write_buffer_limit: c_int,
    pub paths: c_int,
    pub compression: c_int,
    pub preagg: c_int,
    pub buckets: c_int,
    pub rollup: c_int,
    pub rollup_leaves: c_int,
    pub calendar_columns: c_int,
    pub rollup_dims: c_int,
    pub rollup_columns: c_int,
    pub rollup_on_demand: bool,
    pub return_columns: c_int,
    pub key_columns: c_int,
    pub key_cut: c_int,
    pub key_cut_rows: c_int,
    pub order_columns: c_int,
    pub hll_columns: c_int,
    pub sketches: c_int,
    pub skip_index: c_int,
    pub time_slice: c_int,
    pub point_columns: c_int,
    pub count_columns: c_int,
    pub point_tid_columns: c_int,
    pub track_changes: c_int,
    pub connect: c_int,
    pub scope: c_int,
    pub list_lookup: c_int,
    pub projection: c_int,
    pub array_lengths: c_int,
    pub dict_lookup: c_int,
    pub order_layout: c_int,
    pub order_array_group: c_int,
    pub order_array_columns: c_int,
    pub key_order: c_int,
    pub ko_lead: c_int,
    pub ko_last: c_int,
    pub ko_group: c_int,
    pub ko_auto: bool,
    pub ko_n: c_int,
    pub ko_name: [c_int; sift_abi::format::SIFT_KEY_ORDER_MAX],
    pub ko_flags: [u8; sift_abi::format::SIFT_KEY_ORDER_MAX],
    pub ko_key: c_int,
    pub cube_minmax: bool,
    pub key_table: bool,
    pub superunit: c_int,
    pub dead_rewrite_pct: c_int,
    pub vacuum_truncate: bool,
    pub cluster_advice: bool,
}

thread_local! {
    static DEFAULT_COL_OPTS: core::cell::UnsafeCell<SiftColOptionsC> = const {
        core::cell::UnsafeCell::new(SiftColOptionsC {
            maintenance: sift_pg_base::abi::sift_types::CSiftMaintOptions {
                vl_len: 0,
                enabled: false,
                delay: 0,
                wal_rate: 0,
            },
            compact_l0_threshold: -1,
            dead_scale_factor: -1.0,
            write_buffer_limit: sift_col_am::SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
            paths: 0,
            compression: 0,
            preagg: 0,
            buckets: 0,
            rollup: 0,
            rollup_leaves: 0,
            calendar_columns: 0,
            rollup_dims: 0,
            rollup_columns: 0,
            rollup_on_demand: true,
            return_columns: 0,
            key_columns: 0,
            key_cut: 0,
            key_cut_rows: 0,
            order_columns: 0,
            hll_columns: 0,
            sketches: 0,
            skip_index: 0,
            time_slice: 0,
            point_columns: 0,
            count_columns: 0,
            point_tid_columns: 0,
            track_changes: 0,
            connect: 0,
            scope: 0,
            list_lookup: 0,
            projection: 0,
            array_lengths: 0,
            dict_lookup: 0,
            order_layout: 0,
            order_array_group: 0,
            order_array_columns: 0,
            key_order: 0,
            ko_lead: 0,
            ko_last: 0,
            ko_group: 0,
            ko_auto: false,
            ko_n: 0,
            ko_name: [0; sift_abi::format::SIFT_KEY_ORDER_MAX],
            ko_flags: [0; sift_abi::format::SIFT_KEY_ORDER_MAX],
            ko_key: 0,
            cube_minmax: true,
            key_table: true,
            superunit: sift_col_am::SIFT_SUPER_DEFAULT_FAN,
            dead_rewrite_pct: sift_col_am::SIFT_COL_DEAD_AUTO,
            vacuum_truncate: true,
            cluster_advice: true,
        })
    };
}

/// Returns the parsed `SiftColOptions` attached to `index`, or backend-local defaults.
///
/// # Safety
/// `index` must be a live open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options(index: *mut HostRel) -> *const SiftColOptions {
    // SAFETY: `index` is a valid PostgreSQL `RelationData` pointer.
    unsafe {
        let rel = index.cast::<sift_pg_sys::pg::RelationData>();
        if !(*rel).rd_options.is_null() && (*(*rel).rd_rel).relam == crate::am::index_api::sift_col_am_oid() {
            return (*rel).rd_options.cast();
        }
        DEFAULT_COL_OPTS.with(|cell| {
            (*cell.get()).write_buffer_limit =
                sift_pg_base::c::limit_of(c"write_buffer_kb", i64::from(sift_col_am::SIFT_DEFAULT_WRITE_BUFFER_LIMIT))
                    as c_int;
            cell.get().cast()
        })
    }
}

/// Safe typed accessor for `SiftColOptionsC` on an open `HostRel`.
#[inline]
pub fn sift_col_options_c(index: &HostRel) -> &SiftColOptionsC {
    // SAFETY: `sift_col_options` always returns a valid `SiftColOptionsC` pointer for a live `HostRel`.
    unsafe { &*sift_col_options(index.as_ptr()).cast::<SiftColOptionsC>() }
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
pub(crate) use crate::am::pg_port::{
    attribute_info, cm_rel_info, sift_r3_ix_rel_can_ios, sift_r3_proj_validate_stmt, sift_r3_shm_notes_copy,
};
pub(crate) fn rel_info(rel: &HostRel) -> RelationInfo {
    // SAFETY: `rel` is a live open PostgreSQL relation handle.
    unsafe { cm_rel_info(rel.as_ptr()) }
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
#[inline]
pub fn cm_opt_str_raw(index: &HostRel, field_id: i64) -> (*const c_char, i64) {
    unsafe {
        let o = sift_col_options(index.as_ptr());
        let option_string = access::sift_cm_option_string((o as *mut u8).cast(), field_id);
        (option_string.value.cast(), option_string.offset)
    }
}
/// The field must name a string and the index options must stay unchanged while borrowed.
pub(crate) fn option_text(index: &HostRel, field: i64) -> (Option<&core::ffi::CStr>, i64) {
    let (p, off) = cm_opt_str_raw(index, field);
    ((!p.is_null()).then(|| unsafe { core::ffi::CStr::from_ptr(p) }), off)
}
#[inline]
pub fn cm_pstrdup(s: &core::ffi::CStr) -> Result<*mut c_char, SiftError> {
    let bytes = s.to_bytes_with_nul();
    let dst = sift_pg_base::pg::mcxt::pg_alloc_cur(bytes.len(), false)?;
    unsafe { sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst, bytes.len()) };
    Ok(dst.cast())
}
pub fn sift_r3_cache_stats_init(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    crate::pg_prim::init_srf(fcinfo)?;
    crate::leaves::safe::cache_stats_init(fcinfo)
}
pub fn put_backend_cache_stats(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        for i in 0.. {
            let mut evicted = 0;
            let Some(kind) = crate::host::sys::sift_cache_kind_at(i, &mut evicted).as_ref() else { break };
            let counts = kind.counts.cast::<[u64; 2]>().as_ref().copied();
            let [hits, misses] = counts.unwrap_or_default();
            let used = kind.bytes.map(|bytes| bytes(kind.ctx));
            let budget = crate::host::sys::sift_cache_limit_bytes();
            let vals = [
                crate::pg_prim::text_datum_bytes(b"backend")?,
                crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(kind.name))?,
                hits as usize,
                misses as usize,
                evicted as usize,
                used.unwrap_or_default() as usize,
                budget as usize,
                0,
            ];
            let nulls = [false, false, counts.is_none(), counts.is_none(), false, used.is_none(), false, true];
            let rsi = access::sift_cm_call_info(fcinfo.as_ptr().cast(), 0).result_info;
            sift_cpg_srf_put(&*rsi.cast(), &vals, &nulls)?;
        }
        Ok(())
    }
}
pub fn sift_r3_shm_put_row(
    fcinfo: &HostCallInfo,
    name: &[u8],
    size: Option<u64>,
    reason: Option<&[u8]>,
) -> Result<(), SiftError> {
    unsafe {
        let text = |s: &[u8]| text_datum_bytes(s);
        let mut vals = [0usize; 8];
        let nulls = [false, true, size.is_none(), true, true, true, false, reason.is_none()];
        vals[0] = text(name)?;
        vals[2] = size.unwrap_or_default() as usize;
        vals[6] = usize::from(size.is_some());
        if let Some(reason) = reason {
            vals[7] = text(reason)?;
        }
        let rsi = access::sift_cm_call_info(fcinfo.as_ptr().cast(), 0).result_info;
        sift_cpg_srf_put(&*rsi.cast(), &vals, &nulls)
    }
}
pub fn sift_r3_proj_filter_served_pg(
    heap_oid: u32,
    filter: Option<&core::ffi::CStr>,
    index_oid: u32,
) -> Result<bool, SiftError> {
    use sift_pg_base::pg::{LockMode, OpenRel};
    let h_oid = crate::leaves::safe::rel_must_exist(heap_oid)?;
    let i_oid = crate::leaves::safe::rel_must_exist(index_oid)?;
    let heap = OpenRel::<HostRel>::open(h_oid, LockMode::ACCESS_SHARE)?;
    let idx = OpenRel::<HostRel>::open(i_oid, LockMode::ACCESS_SHARE)?;
    let info = rel_info(&idx);
    if idx.kind() != b'i' || !info.is_col || info.heap_oid != heap.oid() {
        let (iname, hname) = (idx.name(), heap.name());
        let msg = sift_pg_base::cstr::cstring_lossy(std::format!("\"{iname}\" is not a sift_col index of \"{hname}\""));
        crate::leaves::safe::raise_err_cstr(8, &msg, None, None).map(|()| false)
    } else {
        host_out(false, |o, eb| unsafe {
            access::sift_cm_proj_filter_served_pg(
                heap.as_ptr().cast(),
                idx.as_ptr().cast(),
                filter.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
                o,
                eb,
            )
        })
    }
}
pub fn sift_r3_proj_quote_ident(ident: &core::ffi::CStr) -> Result<std::ffi::CString, SiftError> {
    // quote_identifier can return either the input or a context allocation.
    unsafe {
        let raw = host_out(ptr::null_mut(), |o, eb| access::sift_cm_proj_quote_ident(false, 0, ident.as_ptr(), o, eb))?;
        Ok(if raw.is_null() { ident.to_owned() } else { core::ffi::CStr::from_ptr(raw.cast()).to_owned() })
    }
}
pub fn sift_r3_proj_source_qualname(source: u32) -> Result<String, SiftError> {
    unsafe {
        let raw = host_out(ptr::null_mut(), |o, eb| {
            access::sift_cm_proj_quote_ident(true, source as u64, ptr::null_mut(), o, eb)
        })?;
        let name = sift_pg_base::cstr::cstr_lossy(raw.cast()).into_owned();
        sift_pg_core::c::sift_host_free(raw);
        Ok(name)
    }
}
pub fn sift_r3_ix_att_pos_pg(ix: &sift_abi::HostRel, att: i16) -> Result<c_int, SiftError> {
    let Some(shape) = ix.index() else { return Ok(0) };
    for i in 0..shape.columns {
        if ix.index_attno(i) == Some(att) {
            return Ok(if crate::leaves::safe::ix_att_pos_pg(ix, (i + 1) as i64)? { (i + 1) as c_int } else { 0 });
        }
    }
    Ok(0)
}
pub fn sift_r3_col_format1_only_try(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let hoid = cm_rel_info(index.as_ptr()).heap_oid;
        let heap = guard(|| table_open(hoid, ACCESS_SHARE_LOCK))?;
        let res = host_out(false, |o, eb| crate::host::table::sift_rs_conn_route_format1(&*heap, index, o, eb));
        table_close(heap, NO_LOCK);
        res
    }
}
pub fn sift_r3_col_reset_test_workers() {
    crate::leaves::safe::reset_workers();
}
pub fn sift_r3_col_quarantine_skips_try(index: &HostRel, skip_kind: c_int, out_skip: &mut bool) {
    *out_skip = crate::leaves::safe::quarantine_skips(index, skip_kind as u32);
}
#[repr(C)]
#[derive(Debug)]
pub struct ColFormatOpsVtbl {
    pub major: u16,
    pub name: *const c_char,
    pub first_build_phase: i64,
    pub max_leaves: sift_pg_base::host_type!(c_unsafe, (), c_int),
    pub infer_paths: bool,
    pub derived_leaves: Option<
        sift_pg_base::host_type!(
            c_unsafe,
            (*mut HostRel, *mut sift_abi::handles::SiftColRel, *mut sift_abi::ffi::CSiftColDef, c_int, c_int),
            c_int
        ),
    >,
    pub init_rel: sift_pg_base::host_type!(
        c_unsafe,
        (*mut HostRel, *mut sift_abi::handles::SiftColRel, *const sift_abi::ffi::CSiftColDef, *mut *mut c_char),
        ()
    ),
    pub stored_layout: sift_pg_base::host_type!(c_unsafe, (*mut HostRel, *mut u32, *mut u32), bool),
    pub rekey_layout: sift_pg_base::host_type!(
        c_unsafe,
        (*mut HostRel, *const sift_abi::handles::SiftColSchema, u32, c_int, *const c_char, *const c_char),
        bool
    ),
    pub take_leaves: Option<sift_pg_base::host_type!(c_unsafe, (*mut HostRel), bool)>,
    pub alter_check: sift_pg_base::host_type!(c_unsafe, (*mut HostRel, usize), ()),
    pub check_build_features: Option<sift_pg_base::host_type!(c_unsafe, (*mut HostRel, *mut HostRel), ())>,
    pub ambuild: sift_pg_base::host_type!(
        c_unsafe,
        (*mut HostRel, *mut HostRel, *mut sift_abi::PgIndexInfo),
        *mut IndexBuildResult
    ),
    pub ambuildempty: sift_pg_base::host_type!(c_unsafe, (*mut HostRel), ()),
    pub ambuildphasename: sift_pg_base::host_type!(c_unsafe, (i64), *mut c_char),
    pub aminsert: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut HostRel,
            *mut u64,
            *mut bool,
            *mut sift_abi::ffi::CItemPointerData,
            *mut HostRel,
            c_int,
            bool,
            *mut sift_abi::PgIndexInfo
        ),
        bool
    ),
    pub ambulkdelete: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_pg_sys::pg::IndexVacuumInfo, *mut sift_pg_sys::pg::IndexBulkDeleteResult, *mut u8, *mut u8),
        *mut sift_pg_sys::pg::IndexBulkDeleteResult
    ),
    pub amvacuumcleanup: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_pg_sys::pg::IndexVacuumInfo, *mut sift_pg_sys::pg::IndexBulkDeleteResult),
        *mut sift_pg_sys::pg::IndexBulkDeleteResult
    ),
    pub amcostestimate: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_abi::HostPlannerInfo,
            *mut sift_pg_sys::pg::IndexPath,
            f64,
            *mut f64,
            *mut f64,
            *mut f64,
            *mut f64,
            *mut f64
        ),
        ()
    ),
    pub ambeginscan: sift_pg_base::host_type!(c_unsafe, (*mut HostRel, c_int, c_int), *mut sift_abi::HostIndexScan),
    pub amrescan: *const u8,
    pub amgetbitmap: *const u8,
    pub amgettuple: *const u8,
    pub amendscan: *const u8,
    pub amcanreturn: sift_pg_base::host_type!(c_unsafe, (*mut HostRel, c_int), bool),
    pub ammarkpos: *const u8,
    pub amrestrpos: *const u8,
    pub flush_held: sift_pg_base::host_type!(c_unsafe, (), ()),
    pub track_trigger: sift_pg_base::host_type!(c_unsafe, (*mut HostCallInfo), u64),
    pub track_reconcile: sift_pg_base::host_type!(c_unsafe, (*mut HostRel), ()),
    pub tracks_addresses: bool,
    pub deletes_heard: *const u8,
    pub sql: *const u8,
    pub journal: *const crate::scope::journal::SiftColJournalOps,
    pub check: *const u8,
}
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_test_col_workers: c_int;
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_cm_reset_workers() -> () => { #[cfg(feature = "testing")] { sift_test_col_workers = 0; } };
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_ixscan_next_non_ios(s: *mut CSiftIxScan, slot_out: *mut *mut HostSlot) => {
        let sc = &mut *s;
        *slot_out = if sift_pg_sys::pg::index_getnext_slot(sc.scan.cast(), sift_pg_sys::pg::ScanDirection::ForwardScanDirection, sc.slot.cast()) { sc.slot } else { ptr::null_mut() };
    };
    pub sift_r3_ixscan_next_tid(s: *mut CSiftIxScan, has_tid_out: *mut bool, blk_out: *mut u32) => {
        let tid = sift_pg_sys::pg::index_getnext_tid((*s).scan.cast(), sift_pg_sys::pg::ScanDirection::ForwardScanDirection).cast::<sift_abi::ffi::CItemPointerData>();
        (*has_tid_out, *blk_out) = (!tid.is_null(), if tid.is_null() { u32::MAX } else { (*tid).block() });
    };
    pub sift_r3_ixscan_vm_all_visible(s: *mut CSiftIxScan, blk: u32, vis_out: *mut bool) => {
        let sc = &mut *s;
        *vis_out = (sift_pg_sys::pg::visibilitymap_get_status(sc.rel.cast(), blk, &mut sc.vmbuf) & (sift_pg_sys::pg::VISIBILITYMAP_ALL_VISIBLE as u8)) != 0;
    };
    pub sift_r3_ixscan_slot_pair(slot: *mut HostSlot, att0: i16, att1: i16, a: *mut usize, na: *mut bool, b: *mut usize, nb: *mut bool) => {
        *a = sift_pg_sys::pg::slot_getattr(slot.cast(), c_int::from(att0), &mut *na);
        *b = sift_pg_sys::pg::slot_getattr(slot.cast(), c_int::from(att1), &mut *nb);
    };
    pub sift_r3_ixscan_end_pg(s: *mut CSiftIxScan) => {
        let sc = &mut *s;
        if sc.vmbuf != 0 { sift_pg_sys::pg::ReleaseBuffer(sc.vmbuf); }
        if !sc.islot.is_null() { sift_pg_sys::pg::ExecDropSingleTupleTableSlot(sc.islot.cast()); }
        if !sc.slot.is_null() { sift_pg_sys::pg::ExecDropSingleTupleTableSlot(sc.slot.cast()); }
        if !sc.scan.is_null() { sift_pg_sys::pg::index_endscan(sc.scan.cast()); }
    };
    pub sift_r3_col_ops_flush_held_try(ops: *const SiftColFormatOps) => ((*ops.cast::<ColFormatOpsVtbl>()).flush_held)();
    pub sift_r3_col_ops_check_build_try(ops: *const SiftColFormatOps, heap: *mut HostRel, index: *mut HostRel) => {
        if let Some(f) = (*ops.cast::<ColFormatOpsVtbl>()).check_build_features { f(heap, index); }
    };
    pub sift_r3_col_ambuildempty_run_try(ops: *const SiftColFormatOps, index: *mut HostRel) => ((*ops.cast::<ColFormatOpsVtbl>()).ambuildempty)(index);
    pub sift_r3_require_stats_reader(what: *const c_char) => crate::host::sys::sift_require_stats_reader(what);
}
sift_pg_base::pg_status! {}
sift_pg_base::pg_status! {
    pub fn sift_r3_ixscan_open_and_rescan(s: *mut CSiftIxScan, keys: *mut ScanKeyData);
    pub fn sift_r3_ixscan_index_row(s: *mut CSiftIxScan, blk: u32, slot_out: *mut *mut HostSlot);
    pub fn sift_r3_ixscan_fetch_heap(s: *mut CSiftIxScan, found_out: *mut bool);
}
