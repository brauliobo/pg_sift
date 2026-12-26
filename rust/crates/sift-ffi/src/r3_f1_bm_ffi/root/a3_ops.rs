//! Typed Rust wrappers around `sift_f1a3_op` (`src/host_pg/f1_leaf_a3.c`) and the
//! C->Rust callback routers (`sift_rs_f1a3_cb` / `sift_rs_f1a3_cb_try`) for Cluster 3.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
pub(crate) use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, ERRCODE_OBJ_NOT_IN_PREREQ,
    ERRCODE_UNDEFINED_COLUMN, ERRCODE_WRONG_OBJECT_TYPE, SiftF1APgReq, f1a3_try,
};

pub(crate) use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK};

#[inline]
pub(crate) unsafe fn call3(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    // SAFETY: delegates to `f1a3_try` which wraps PG calls in `SIFT_HOST_TRY`.
    unsafe { f1a3_try(op, r) }
}

#[inline]
pub(crate) unsafe fn call3_infallible(op: u32, r: &mut SiftF1APgReq) {
    // SAFETY: used only for infallible PG read-only / cleanup leaf calls.
    let _ = unsafe { f1a3_try(op, r) };
}

pub(crate) fn cstr_of(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap_or_default())
}

unsafe fn pg_emit_msg(
    is_error: bool,
    code: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let cd = detail.map(cstr_of);
    let ch = hint.map(cstr_of);
    let mut r = SiftF1APgReq::sub(2)
        .i(2, code as i32)
        .p(0, cm.as_ptr().cast_mut().cast())
        .p(
            1,
            cd.as_ref()
                .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast()),
        )
        .p(
            2,
            ch.as_ref()
                .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast()),
        )
        .b(0, is_error);
    // SAFETY: `cm`/`cd`/`ch` live across `call3`.
    unsafe { call3(12, &mut r) }
}

pub(crate) unsafe fn pg_notice(
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    unsafe { pg_emit_msg(false, 0, msg, detail, hint) }
}

pub(crate) unsafe fn pg_error(
    code: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    unsafe { pg_emit_msg(true, code, msg, detail, hint) }
}

pub(crate) unsafe fn pg_corrupt(index: *mut c_void, msg: &str) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let mut r = SiftF1APgReq::sub(3)
        .p(0, index)
        .p(1, cm.as_ptr().cast_mut().cast())
        .b(0, true);
    // SAFETY: `index` and `cm` are valid.
    unsafe { call3(12, &mut r) }
}

pub(crate) unsafe fn pg_option_err(
    opt: *const c_char,
    val: *const c_char,
    msg: *const c_char,
) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(3)
        .p(0, opt.cast_mut().cast())
        .p(1, val.cast_mut().cast())
        .p(2, msg.cast_mut().cast())
        .b(0, false);
    // SAFETY: pointers are valid NUL-terminated C strings.
    unsafe { call3(12, &mut r) }
}

#[derive(Copy, Clone, Default)]
pub(crate) struct RelMetaInfo {
    pub oid: u32,
    pub relnum: u32,
    pub nsp: u32,
    pub syshash: u32,
    pub indrelid: u32,
    pub opcintype0: u32,
    pub relkind: i8,
    pub natts: i32,
    pub nkeyatts: i32,
    pub name: *const c_char,
    pub nspname: *const c_char,
    pub indkey: *const i16,
    pub opfamily: *const u32,
    pub indcollation: *const u32,
    pub known_out: bool,
    pub is_heap_am: bool,
    pub indisvalid: bool,
    pub indisunique: bool,
    pub is_col_index: bool,
    pub is_ready: bool,
    pub relam: u32,
}

pub(crate) unsafe fn rel_meta_info(rel: *mut c_void) -> Result<RelMetaInfo, SiftError> {
    let mut r = SiftF1APgReq::default().p(0, rel);
    // SAFETY: `rel` is a valid open `Relation`.
    unsafe { call3(1, &mut r)? };
    Ok(RelMetaInfo {
        oid: r.u32s[0],
        relnum: r.u32s[1],
        nsp: r.u32s[2],
        syshash: r.u32s[3],
        indrelid: r.u32s[4],
        opcintype0: r.u32s[5],
        relkind: r.i32s[1] as i8,
        natts: r.i32s[2],
        nkeyatts: r.i32s[3],
        name: r.p[1].cast(),
        nspname: r.p[2].cast(),
        indkey: r.p[3].cast(),
        opfamily: r.p[4].cast(),
        indcollation: r.p[5].cast(),
        known_out: r.b[0],
        is_heap_am: r.b[1],
        indisvalid: r.b[2],
        indisunique: r.b[3],
        is_col_index: r.b[4],
        is_ready: r.b[5],
        relam: r.u64s[0] as u32,
    })
}

pub(crate) unsafe fn rel_exists(oid: u32) -> bool {
    let mut r = SiftF1APgReq::sub(0).u(0, oid);
    // SAFETY: read-only syscache existence probe.
    unsafe { call3_infallible(0, &mut r) };
    r.b[0]
}

pub(crate) unsafe fn opt_str(rel: *mut c_void, which: i32) -> *const c_char {
    let mut r = SiftF1APgReq::sub(1).p(0, rel).i(2, which);
    // SAFETY: `rel` is a valid index relation.
    unsafe { call3_infallible(5, &mut r) };
    r.p[1].cast()
}

pub(crate) unsafe fn dir_read_snap(
    rel: *mut c_void,
    kind: i32,
    scope: bool,
    plain_segs: bool,
) -> Result<
    (
        *mut c_void,
        *const SiftSegEntry,
        c_int,
        u32,
        u32,
        u64,
        c_int,
        u32,
        *const c_void,
    ),
    SiftError,
> {
    let mut r = SiftF1APgReq::sub(kind)
        .p(0, rel)
        .b(0, scope)
        .b(1, plain_segs);
    // SAFETY: `rel` is a valid open relation.
    unsafe { call3(6, &mut r)? };
    Ok((
        r.p[1],
        r.p[2].cast(),
        r.i32s[2],
        r.u32s[0],
        r.u32s[1],
        r.u64s[0],
        r.i32s[3],
        r.u32s[2],
        r.p[5],
    ))
}

pub(crate) unsafe fn dir_version(index: *mut c_void) -> Result<u32, SiftError> {
    let mut r = SiftF1APgReq::sub(4).p(0, index).b(0, false);
    // SAFETY: `index` is valid.
    unsafe { call3(6, &mut r)? };
    Ok(r.u32s[0])
}

pub(crate) unsafe fn snap_version(snap: *const c_void) -> u32 {
    let mut r = SiftF1APgReq::sub(4).p(0, snap.cast_mut()).b(0, true);
    // SAFETY: `snap` is a valid `SiftDirSnapshot`.
    unsafe { call3_infallible(6, &mut r) };
    r.u32s[0]
}

pub(crate) unsafe fn f1_limit_get(name: *const c_char, def: i64) -> i64 {
    let mut r = SiftF1APgReq::sub(0)
        .p(0, name.cast_mut().cast())
        .i64v(0, def);
    // SAFETY: `name` is null or valid NUL-terminated string.
    unsafe { call3_infallible(12, &mut r) };
    r.i64s[1]
}

pub(crate) unsafe fn f1_log_string_overflow_rs(
    id: c_int,
    attno: c_int,
    path: *const c_char,
    budget: i64,
) {
    let p_str = if path.is_null() {
        ""
    } else {
        // SAFETY: `path` is valid NUL-terminated C string.
        unsafe { CStr::from_ptr(path) }.to_str().unwrap_or("")
    };
    let sep = if p_str.is_empty() { "" } else { " path " };
    let msg = format!(
        "sift_col: leaf {id} (attribute {attno}{sep}{p_str}) holds strings over {budget} bytes; the rest stay in the heap"
    );
    let hint = "Index an expression that keeps the part of the value that is used, such as left(column, 255).";
    // SAFETY: emits PG NOTICE under `SIFT_HOST_TRY`.
    let _ = unsafe { pg_notice(&msg, None, Some(hint)) };
}

pub(crate) unsafe fn cur_mcxt() -> *mut HostMemCtx {
    let mut r = SiftF1APgReq::sub(2).b(0, true);
    // SAFETY: reads `CurrentMemoryContext`.
    unsafe { call3_infallible(10, &mut r) };
    r.p[2].cast()
}

pub(crate) unsafe fn mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut r = SiftF1APgReq::sub(2).p(0, cx.cast()).b(0, false);
    // SAFETY: switches `CurrentMemoryContext`.
    unsafe { call3_infallible(10, &mut r) };
    r.p[2].cast()
}

pub(crate) unsafe fn mcxt_create(
    parent: *mut HostMemCtx,
    name: &'static CStr,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    let mut r = SiftF1APgReq::sub(0)
        .p(0, parent.cast())
        .p(1, name.as_ptr().cast_mut().cast())
        .b(0, small);
    // SAFETY: `name` is static NUL-terminated string.
    unsafe { call3(10, &mut r)? };
    Ok(r.p[2].cast())
}

pub(crate) unsafe fn mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut r = SiftF1APgReq::sub(5).p(0, cx.cast()).b(0, true);
        // SAFETY: `cx` is a valid `MemoryContext`.
        unsafe { call3_infallible(10, &mut r) };
    }
}

pub(crate) unsafe fn mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut r = SiftF1APgReq::sub(5).p(0, cx.cast()).b(0, false);
        // SAFETY: `cx` is a valid `MemoryContext`.
        unsafe { call3_infallible(10, &mut r) };
    }
}

pub(crate) unsafe fn mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> i64 {
    let mut r = SiftF1APgReq::sub(4).p(0, cx.cast()).b(0, recurse);
    // SAFETY: `cx` is a valid `MemoryContext`.
    unsafe { call3_infallible(10, &mut r) };
    r.i64s[0]
}

pub(crate) unsafe fn xid_op(which: i32) -> Result<u32, SiftError> {
    let mut r = SiftF1APgReq::sub(which);
    // SAFETY: calls PG xid/cid leaf under `SIFT_HOST_TRY`.
    unsafe { call3(14, &mut r)? };
    Ok(r.u32s[0])
}

pub(crate) unsafe fn xid_is_current(xid: u32) -> bool {
    let mut r = SiftF1APgReq::sub(5).u(0, xid);
    // SAFETY: pure PG transaction-id predicate.
    unsafe { call3_infallible(14, &mut r) };
    r.b[0]
}

pub(crate) unsafe fn list_len(lst: *mut c_void) -> i32 {
    let mut r = SiftF1APgReq::sub(11).p(0, lst);
    // SAFETY: `lst` is a PG `List *` or NULL.
    unsafe { call3_infallible(2, &mut r) };
    r.i32s[2]
}

pub(crate) unsafe fn list_nth_oid(lst: *mut c_void, idx: i32) -> u32 {
    let mut r = SiftF1APgReq::sub(15).p(0, lst).i(2, idx);
    // SAFETY: `idx < list_len(lst)`.
    unsafe { call3_infallible(2, &mut r) };
    r.u32s[1]
}

pub(crate) unsafe fn list_nth_ptr(lst: *mut c_void, idx: i32) -> *mut c_void {
    let mut r = SiftF1APgReq::sub(8).p(0, lst).i(2, idx);
    // SAFETY: `idx < list_len(lst)`.
    unsafe { call3_infallible(2, &mut r) };
    r.p[1]
}

pub(crate) unsafe fn list_member_oid(lst: *mut c_void, oid: u32) -> bool {
    let mut r = SiftF1APgReq::sub(8).p(0, lst).u(0, oid);
    // SAFETY: `lst` is a PG `List *` or NULL.
    unsafe { call3_infallible(0, &mut r) };
    r.b[0]
}

pub(crate) unsafe fn list_free(lst: *mut c_void) {
    if !lst.is_null() {
        let mut r = SiftF1APgReq::sub(18).p(0, lst);
        // SAFETY: `lst` is a valid PG `List *`.
        unsafe { call3_infallible(2, &mut r) };
    }
}

pub(crate) unsafe fn test_flag(which: i32) -> bool {
    let mut r = SiftF1APgReq::sub(12).i(2, which);
    // SAFETY: reads static testing bool flag.
    unsafe { call3_infallible(20, &mut r) };
    r.b[0]
}

pub(crate) unsafe fn table_open(oid: u32, lock: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(2).u(0, oid).i(2, lock);
    // SAFETY: invokes `table_open` under `SIFT_HOST_TRY`.
    unsafe { call3(8, &mut r)? };
    Ok(r.p[0])
}

pub(crate) unsafe fn table_close(rel: *mut c_void, lock: i32) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(7).p(0, rel).i(2, lock);
    // SAFETY: invokes `table_close` under `SIFT_HOST_TRY`.
    unsafe { call3(8, &mut r) }
}

pub(crate) unsafe fn index_open(oid: u32, lock: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(3).u(0, oid).i(2, lock);
    // SAFETY: invokes `index_open` under `SIFT_HOST_TRY`.
    unsafe { call3(8, &mut r)? };
    Ok(r.p[0])
}

pub(crate) unsafe fn index_close(rel: *mut c_void, lock: i32) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(6).p(0, rel).i(2, lock);
    // SAFETY: invokes `index_close` under `SIFT_HOST_TRY`.
    unsafe { call3(8, &mut r) }
}

pub(crate) unsafe fn relation_close(rel: *mut c_void, lock: i32) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(5).p(0, rel).i(2, lock);
    // SAFETY: invokes `relation_close` under `SIFT_HOST_TRY`.
    unsafe { call3(8, &mut r) }
}

pub(crate) unsafe fn palloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` with null `cx` allocates in `CurrentMemoryContext` under `SIFT_HOST_TRY`.
    let p = unsafe {
        crate::c_host::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 0, zero, &mut eb)
    };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast())
}

pub(crate) unsafe fn repalloc(p: *mut c_void, bytes: usize) -> Result<*mut u8, SiftError> {
    let mut r = SiftF1APgReq::sub(3)
        .p(0, p)
        .u64v(0, bytes.max(1) as u64)
        .b(1, true);
    // SAFETY: invokes `repalloc` under `SIFT_HOST_TRY`.
    unsafe { call3(10, &mut r)? };
    Ok(r.p[2].cast())
}

pub(crate) unsafe fn pfree(p: *mut c_void) {
    if !p.is_null() {
        let mut r = SiftF1APgReq::sub(3).p(0, p);
        // SAFETY: invokes `pfree` under `SIFT_HOST_TRY`.
        unsafe { call3_infallible(10, &mut r) };
    }
}

pub(crate) unsafe fn pstrdup(s: *const c_char) -> Result<*mut c_char, SiftError> {
    let mut r = SiftF1APgReq::sub(3).p(0, s.cast_mut().cast()).b(0, true);
    // SAFETY: invokes `pstrdup` under `SIFT_HOST_TRY`.
    unsafe { call3(10, &mut r)? };
    Ok(r.p[2].cast())
}

/// Infallible C->Rust callback router for `f1_leaf_a3.c`.
///
/// # Safety
/// Arguments must match the contract of `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a3_cb(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    _c: *mut c_void,
    _d: *mut c_void,
    u: u64,
) -> u64 {
    // SAFETY: single-threaded PG backend callbacks; all targets are pure Rust state ops.
    unsafe {
        match id {
            2 => {
                super::am::stmt_done_impl(u);
                0
            }
            3 => {
                super::rel_cache::rc_leaf_inval_impl();
                0
            }
            4 => super::rel_cache::rc_leaf_oldest_impl(),
            5 => u64::from(super::rel_cache::rc_leaf_evict_one_impl()),
            6 => {
                super::rel_cache::rc_leaf_evict_all_impl();
                0
            }
            7 => {
                super::tomblog::tl_inval_impl(u as u32);
                0
            }
            8 => {
                super::tomblog::tl_xact_impl(u as c_int);
                0
            }
            9 => super::tomblog::tl_oldest_impl(),
            10 => u64::from(super::tomblog::tl_evict_one_impl()),
            11 => {
                super::tomblog::tl_evict_all_impl();
                0
            }
            12 => {
                super::tomblog::tl_unpin_impl(u as u32);
                0
            }
            13 => {
                super::rowkey::dead_share_reset_impl();
                0
            }
            15 => u64::from(super::a3_rk_tl::drop_keep_cb_rs(a, b, u != 0)),
            17 => u64::from(super::rowkey::dead_share_push_impl(u)),
            _ => 0,
        }
    }
}

/// Fallible C->Rust callback router for `f1_leaf_a3.c`.
///
/// # Safety
/// Arguments and `out`/`err` must be valid per `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a3_cb_try(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: dispatches to Cluster 3 Rust implementations with `SiftError` propagation.
        let val = unsafe {
            match id {
                0 => {
                    super::am::batch_xact_impl(u as c_int)?;
                    0
                }
                1 => {
                    super::am::batch_subxact_impl(u as c_int)?;
                    0
                }
                14 => {
                    super::a3_rk_tl::dead_keys_write_rs(a)?;
                    0
                }
                16 => u64::from(super::a3_rk_tl::drop_dv_cb_rs(a, b, u as u32)?),
                20 => {
                    super::a3_vfy_pg::vfy_step_store(a)?;
                    0
                }
                21 => {
                    super::a3_vfy_pg::vfy_after_store(a)?;
                    0
                }
                22 => {
                    super::a3_vfy_pg::vfy_step_segment(a)?;
                    0
                }
                23 => {
                    super::a3_vfy_pg::vfy_step_totals(a)?;
                    0
                }
                24 => u64::from(super::a3_vfy_pg::vfy_step_extra(a, b)?),
                25 => {
                    super::a3_vfy_pg::vfy_step_heap(a)?;
                    0
                }
                26 => {
                    super::a3_vfy_pg::vfy_cleanup(a)?;
                    0
                }
                27 => {
                    super::a3_vfy_pg::vfy_step_part_bounds(a)?;
                    0
                }
                28 => {
                    super::a3_vfy_pg::vfy_step_duplicates(a)?;
                    0
                }
                29 => {
                    super::a3_vfy_pg::vfy_step_scope(a)?;
                    0
                }
                30 => {
                    super::a3_vfy_pg::vfy_heap_cb(a, b, c, d)?;
                    0
                }
                _ => 0,
            }
        };
        if !out.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = val };
        }
        Ok(())
    })
}
