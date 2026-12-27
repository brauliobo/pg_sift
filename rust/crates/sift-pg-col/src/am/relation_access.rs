//! Host bridge for col admin, AM router, locks, and connections.
//!
//! Wraps the flat `sift_cm_a_q` / `sift_cm_a_op` C leaves in
//! `src/host_pg/col_misc_pg_access.c` and shared primitives in `col_pg_prim.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::admin::{CR3CacheRow, CR3ShmNote, CSiftIxScan};
use crate::pg_prim::CpgCall;
use sift_abi::{SiftErrBuf, SiftStatus};

pub use crate::am::connection_journal::{
    cm_col_ops, cm_in_service_major, sift_r3_conn_collect_serving_cands_try,
    sift_r3_conn_format_major_try, sift_r3_conn_journal_alter_try, sift_r3_conn_jrnl_changed_try,
    sift_r3_conn_jrnl_covers_info_try, sift_r3_conn_jrnl_inserted_rows_try,
    sift_r3_conn_jrnl_on_try, sift_r3_conn_jrnl_take_try, sift_r3_conn_jrnl_unchanged_try,
    sift_r3_conn_jrnl_vouches_try, sift_r3_conn_major_of_try, sift_r3_conn_rel_is_f1_index_try,
    sift_r3_conn_rel_name_try, sift_r3_conn_resolve_parent_rel_try,
    sift_r3_conn_route_format1_precheck_try, sift_r3_conn_snap_xmin, sift_r3_conn_specs_try,
    sift_r3_conn_table_close_nolock_try,
};
pub use crate::am::index_maintenance::{
    cm_peek_format, sift_r3_col_ambeginscan_run_try, sift_r3_col_ambulkdelete_run_try,
    sift_r3_col_amcanreturn_run_try, sift_r3_col_amcostestimate_run_try,
    sift_r3_col_aminsert_run_try, sift_r3_col_amvacuumcleanup_run_try,
    sift_r3_col_default_opclass_present_try, sift_r3_col_ops_buildphasename_try,
    sift_r3_col_ops_first_build_phase, sift_r3_col_vacuum_stats_try,
    sift_r3_lock_build_ops_info_try, sift_r3_lock_build_option_try, sift_r3_lock_child_relid_try,
    sift_r3_lock_collect_auto_parents_try, sift_r3_lock_collect_named_parents_try,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_db_has_extension_try,
    sift_r3_lock_evtrig_parsetree, sift_r3_lock_get_conflicts_try, sift_r3_lock_held_by_me,
    sift_r3_lock_is_plain_heap_am_try, sift_r3_lock_is_plain_heap_try,
    sift_r3_lock_log_waiting_try, sift_r3_lock_ordinary_col_index, sift_r3_lock_prelock_parent_try,
    sift_r3_lock_rel_name_try, sift_r3_lock_stmt_idxname, sift_r3_lock_unlock_oid_try,
    sift_r3_lock_wait_for_lockers_try,
};

pub use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, SHARE_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SIFT_FMT_KNOWN,
    SIFT_META_QUARANTINED,
};
pub use crate::host::types::{EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR};

pub const COL_FORMAT2_MAJOR: u16 = 2;

pub use crate::host::table::sift_r3_raise_err_try;
pub use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_cstr_to_text, sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open,
    sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_kind, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_rel_open,
    sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close,
    sift_cpg_table_open,
};

#[inline]
pub unsafe fn sift_cpg_palloc(
    cx: *mut c_void,
    sz: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg_prim::sift_cpg_palloc(cx.cast(), sz, zero, out, err) }
}

#[inline]
pub unsafe fn sift_cpg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    small: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg_prim::sift_cpg_mcxt_create(parent.cast(), name, small, out.cast(), err) }
}

#[inline]
pub unsafe fn sift_cpg_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { crate::pg_prim::sift_cpg_mcxt_switch(cx.cast()) }.cast()
}

#[inline]
pub unsafe fn sift_cpg_mcxt_current() -> *mut c_void {
    unsafe { crate::pg_prim::sift_cpg_mcxt_current() }.cast()
}

unsafe extern "C" {
    pub fn sift_cm_a_q(op: i32, c: *mut CpgCall);
    pub fn sift_cm_a_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_col_options(index: *mut c_void) -> *const c_void;
}

#[inline]
pub unsafe fn cm_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_a_q(op, c) };
}

#[inline]
pub unsafe fn cm_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_a_op(op, c, err) }
}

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
    pub desc: *mut c_void,
    pub keys: *const i16,
    pub cache: *mut c_void,
    pub index_context: *mut sift_abi::HostMemCtx,
}

#[inline]
pub(crate) unsafe fn cm_rel_info(rel: *mut c_void) -> RelationInfo {
    let mut c = CpgCall::default().p(0, rel);
    unsafe { cm_q(18, &mut c) };
    RelationInfo {
        am: c.u[0] as u32,
        heap_oid: c.u[1] as u32,
        is_col: c.u[0] == c.u[2],
        file_number: c.u[3] as u32,
        sift_am: c.u[4] as u32,
        natts: c.i[0] as i16,
        nkeys: c.i[1] as i16,
        created_in_xact: c.i[2] != 0,
        plain_heap: c.b[0],
        valid: c.b[1],
        ready_and_live: c.b[2],
        partitioned: c.b[3],
        desc: c.p[1],
        keys: c.p[2].cast(),
        cache: c.p[3],
        index_context: c.p[5].cast(),
    }
}

pub(crate) struct AttributeInfo {
    pub raw: *mut c_void,
    pub name: *const c_char,
    pub type_oid: u32,
    pub collation: u32,
    pub len: i16,
    pub typmod: i32,
    pub by_value: bool,
    pub not_null: bool,
}

#[inline]
pub(crate) unsafe fn attribute_info(desc: *mut c_void, attno: i16) -> AttributeInfo {
    let mut c = CpgCall::default().p(0, desc).i(0, i64::from(attno));
    unsafe { cm_q(20, &mut c) };
    AttributeInfo {
        raw: c.p[1],
        name: c.p[2].cast(),
        type_oid: c.u[0] as u32,
        collation: c.u[1] as u32,
        len: c.i[1] as i16,
        typmod: c.i[2] as i32,
        by_value: c.b[0],
        not_null: c.b[1],
    }
}

#[inline]
pub unsafe fn cm_opt_str_raw(index: *mut c_void, field_id: i64) -> (*const c_char, i64) {
    let o = unsafe { sift_col_options(index) };
    let mut c = CpgCall::default()
        .p(0, o as *mut c_void)
        .i(0, 0)
        .i(1, field_id);
    unsafe { cm_q(14, &mut c) };
    (c.p[1].cast(), c.i[2])
}

#[inline]
pub unsafe fn cm_pstrdup(
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut c_char, SiftStatus> {
    let len = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes().len();
    let mut dst = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(sift_cpg_mcxt_current(), len + 1, false, &mut dst, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), dst.cast::<u8>(), len + 1) };
    Ok(dst.cast())
}

// ---- col_admin.rs host helpers ----

pub unsafe fn sift_r3_require_stats_reader(
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = what as *mut c_void;
    unsafe { cm_op(1, &mut c, err) }
}

pub unsafe fn sift_r3_cache_stats_init(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) });
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    unsafe { cm_op(2, &mut c, err) }
}

pub unsafe fn sift_r3_cache_kind_next(
    idx: c_int,
    row_out: *mut CR3CacheRow,
    found_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *found_out = false };
    let mut ev = 0u64;
    let k = unsafe { crate::host::sys::sift_cache_kind_at(idx, &mut ev) };
    if !k.is_null() {
        let kr = unsafe { &*k };
        let (counted, hits, misses) = if !kr.counts.is_null() {
            let cnt = unsafe { &*kr.counts.cast::<[u64; 2]>() };
            (true, cnt[0], cnt[1])
        } else {
            (false, 0, 0)
        };
        let (sized, bytes_used) = match kr.bytes {
            Some(f) => (true, unsafe { f(kr.ctx) } as u64),
            None => (false, 0),
        };
        unsafe {
            *found_out = true;
            (*row_out).name = kr.name;
            (*row_out).counted = counted;
            (*row_out).hits = hits;
            (*row_out).misses = misses;
            (*row_out).evictions = ev;
            (*row_out).sized = sized;
            (*row_out).bytes_used = bytes_used;
            (*row_out).bytes_budget = crate::host::sys::sift_cache_limit_bytes() as u64;
            (*row_out).standby = false;
            (*row_out).standby_bypassed = 0;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_cache_stats_put(
    fcinfo: *mut c_void,
    row: *const CR3CacheRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &*row };
    // ReturnSetInfo is fcinfo->resultinfo; fetch via srf_put helper by reading it through srf_init?
    // Actually sift_cpg_srf_put expects rsi = ((FunctionCallInfo)fcinfo)->resultinfo; grab via cstr_to_text + op.
    let mut s_scope = 0usize;
    crate::try_status!(unsafe { crate::pg_prim::cstr_to_text_z(r.scope, &mut s_scope, err) });
    let mut s_name = 0usize;
    crate::try_status!(unsafe { crate::pg_prim::cstr_to_text_z(r.name, &mut s_name, err) });
    let vals: [usize; 8] = [
        s_scope,
        s_name,
        r.hits as usize,
        r.misses as usize,
        r.evictions as usize,
        r.bytes_used as usize,
        r.bytes_budget as usize,
        r.standby_bypassed as usize,
    ];
    let nulls: [bool; 8] = [
        false, false, !r.counted, !r.counted, false, !r.sized, false, !r.standby,
    ];
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    unsafe { cm_q(23, &mut c) };
    let rsi = c.p[1];
    unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), err) }
}

pub unsafe fn sift_r3_shm_notes_copy(copy: *mut CR3ShmNote) -> c_int {
    let mut c = CpgCall::default();
    c.p[0] = copy.cast();
    unsafe { cm_q(1, &mut c) };
    c.i[0] as c_int
}

pub unsafe fn sift_r3_shm_put_row(
    fcinfo: *mut c_void,
    name: *const c_char,
    has_size: bool,
    size: u64,
    shared: bool,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vals = [0usize; 8];
    let nulls = [
        false,
        true,
        !has_size,
        true,
        true,
        true,
        false,
        reason.is_null(),
    ];
    crate::try_status!(unsafe { crate::pg_prim::cstr_to_text_z(name, &mut vals[0], err) });
    if has_size {
        vals[2] = size as usize;
    }
    vals[6] = shared as usize;
    if !reason.is_null() {
        crate::try_status!(unsafe { crate::pg_prim::cstr_to_text_z(reason, &mut vals[7], err) });
    }
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    unsafe { cm_q(23, &mut c) };
    unsafe { sift_cpg_srf_put(c.p[1], vals.as_ptr(), nulls.as_ptr(), err) }
}

pub unsafe fn sift_r3_proj_filter_served_pg(
    heap_oid: u32,
    filter: *const c_char,
    index_oid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = false };
    let (mut h_oid, mut i_oid) = (0u32, 0u32);
    crate::try_status!(unsafe { sift_cpg_rel_must_exist(heap_oid, &mut h_oid, err) });
    crate::try_status!(unsafe { sift_cpg_rel_must_exist(index_oid, &mut i_oid, err) });
    let (mut heap, mut idx) = (ptr::null_mut(), ptr::null_mut());
    crate::try_status!(unsafe { sift_cpg_rel_open(h_oid, ACCESS_SHARE_LOCK, &mut heap, err) });
    let st = unsafe { sift_cpg_rel_open(i_oid, ACCESS_SHARE_LOCK, &mut idx, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK) };
        return st;
    }
    let info = unsafe { cm_rel_info(idx) };
    let rkind = unsafe { sift_cpg_rel_kind(idx) } as u8;
    if rkind != b'i' || !info.is_col || info.heap_oid != unsafe { sift_cpg_rel_oid(heap) } {
        let iname = unsafe { core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx)) }.to_string_lossy();
        let hname = unsafe { core::ffi::CStr::from_ptr(sift_cpg_rel_name(heap)) }.to_string_lossy();
        let msg = std::ffi::CString::new(std::format!(
            "\"{iname}\" is not a sift_col index of \"{hname}\""
        ))
        .unwrap();
        unsafe {
            sift_cpg_rel_close(idx, ACCESS_SHARE_LOCK);
            sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
        }
        return unsafe { sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null(), err) };
    }
    let mut c = CpgCall::default()
        .p(0, heap)
        .p(1, idx)
        .p(2, filter as *mut c_void);
    let st = unsafe { cm_op(5, &mut c, err) };
    unsafe {
        sift_cpg_rel_close(idx, ACCESS_SHARE_LOCK);
        sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
    }
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

pub unsafe fn sift_r3_proj_validate_stmt(
    sql: *const c_char,
    nleaves: c_int,
    with: bool,
    filtered: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, sql as *mut c_void)
        .i(0, nleaves as i64)
        .b(0, with)
        .b(1, filtered);
    unsafe { cm_op(6, &mut c, err) }
}

pub unsafe fn sift_r3_proj_quote_ident(
    ident: *const c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null() };
    let mut c = CpgCall::default().p(0, ident as *mut c_void).b(0, false);
    let st = unsafe { cm_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_proj_source_qualname(
    source: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut c = CpgCall::default().u(0, source as u64).b(0, true);
    let st = unsafe { cm_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_ix_att_pos_pg(
    ix: *mut c_void,
    att: i16,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = 0 };
    let info = unsafe { cm_rel_info(ix) };
    let natts = info.natts as usize;
    let keys = info.keys;
    for i in 0..natts {
        if unsafe { *keys.add(i) } == att {
            let mut c = CpgCall::default().p(0, ix).i(0, (i + 1) as i64);
            crate::try_status!(unsafe { cm_op(9, &mut c, err) });
            if c.b[0] {
                unsafe { *out = (i + 1) as c_int };
            }
            return SiftStatus::Ok;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_ix_rel_can_ios(rel: *mut c_void, snap: *mut c_void) -> bool {
    let mut c = CpgCall::default().p(0, rel).p(1, snap);
    unsafe { cm_q(2, &mut c) };
    c.b[0]
}

pub unsafe fn sift_r3_ixscan_open_and_rescan(
    s: *mut CSiftIxScan,
    keys: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).p(0, s.cast()).p(1, keys);
    unsafe { cm_op(10, &mut c, err) }
}

pub unsafe fn sift_r3_ixscan_next_non_ios(
    s: *mut CSiftIxScan,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *slot_out = ptr::null_mut() };
    let mut c = CpgCall::default().i(0, 1).p(0, s.cast());
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = c.p[1] };
    }
    st
}

pub unsafe fn sift_r3_ixscan_next_tid(
    s: *mut CSiftIxScan,
    has_tid_out: *mut bool,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_tid_out = false;
        *blk_out = u32::MAX;
    }
    let mut c = CpgCall::default().i(0, 2).p(0, s.cast());
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *has_tid_out = c.b[0];
            *blk_out = c.u[0] as u32;
        }
    }
    st
}

pub unsafe fn sift_r3_ixscan_vm_all_visible(
    s: *mut CSiftIxScan,
    blk: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *vis_out = false };
    let mut c = CpgCall::default().i(0, 3).p(0, s.cast()).u(0, blk as u64);
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *vis_out = c.b[0] };
    }
    st
}

pub unsafe fn sift_r3_ixscan_index_row(
    s: *mut CSiftIxScan,
    blk: u32,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *slot_out = ptr::null_mut() };
    let mut c = CpgCall::default().i(0, 4).p(0, s.cast()).u(0, blk as u64);
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = c.p[1] };
    }
    st
}

pub unsafe fn sift_r3_ixscan_fetch_heap(
    s: *mut CSiftIxScan,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *found_out = false };
    let mut c = CpgCall::default().i(0, 5).p(0, s.cast());
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *found_out = c.b[0] };
    }
    st
}

pub unsafe fn sift_r3_ixscan_slot_pair(
    slot: *mut c_void,
    att0: i16,
    att1: i16,
    a: *mut usize,
    na: *mut bool,
    b: *mut usize,
    nb: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 6)
        .p(0, slot)
        .i(1, att0 as i64)
        .i(2, att1 as i64);
    let st = unsafe { cm_op(10, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *a = c.u[0] as usize;
            *na = c.b[0];
            *b = c.u[1] as usize;
            *nb = c.b[1];
        }
    }
    st
}

pub unsafe fn sift_r3_ixscan_end_pg(s: *mut CSiftIxScan, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 7).p(0, s.cast());
    unsafe { cm_op(10, &mut c, err) }
}

// ---- col_am_router.rs host helpers ----

pub unsafe fn sift_r3_col_ops_flush_held_try(
    ops: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).p(0, ops as *mut c_void);
    unsafe { cm_op(11, &mut c, err) }
}

pub unsafe fn sift_r3_col_format1_only_try(
    index: *mut c_void,
    out_only: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hoid = unsafe { cm_rel_info(index) }.heap_oid;
    let mut heap = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE_LOCK, &mut heap, err) });
    let st = unsafe { crate::host::table::sift_rs_conn_route_format1(heap, index, out_only, err) };
    unsafe { sift_cpg_table_close(heap, NO_LOCK) };
    st
}

pub unsafe fn sift_r3_col_ops_check_build_try(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .p(0, ops as *mut c_void)
        .p(1, heap)
        .p(2, index);
    unsafe { cm_op(11, &mut c, err) }
}

pub unsafe fn sift_r3_col_reset_test_workers() {
    let mut c = CpgCall::default();
    c.b[3] = true;
    unsafe { cm_q(2, &mut c) };
}

pub unsafe fn sift_r3_col_ambuild_run_try(
    ops: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    out_res: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 3)
        .p(0, ops as *mut c_void)
        .p(1, heap)
        .p(2, index)
        .p(3, info);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_res = c.p[4] };
    }
    st
}

pub unsafe fn sift_r3_col_ambuildempty_run_try(
    ops: *const c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 4)
        .p(0, ops as *mut c_void)
        .p(1, index);
    unsafe { cm_op(11, &mut c, err) }
}

pub unsafe fn sift_r3_col_quarantine_skips_try(
    index: *mut c_void,
    skip_kind: c_int,
    out_skip: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_skip = crate::host::agg::sift_quarantine_skips(index, skip_kind as u32);
    }
    SiftStatus::Ok
}
