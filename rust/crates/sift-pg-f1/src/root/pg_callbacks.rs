//! C->Rust callback routers (`sift_rs_f1a3_cb` / `sift_rs_f1a3_cb_try`) for Cluster 3.

use crate::abi::pg_req::{
    RootCommand, RootDirectory, RootFormat, RootLimit, RootMemory, RootOpen, RootOptions, RootPage,
    RootPredicate, RootRelation,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg_leaf;
use std::ffi::CString;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub use crate::abi::pg_req::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, ERRCODE_WRONG_OBJECT_TYPE,
};
pub(crate) use crate::abi::pg_req::{ERRCODE_OBJ_NOT_IN_PREREQ, ERRCODE_UNDEFINED_COLUMN};
use crate::bm25::SiftSegEntry;

pub(crate) use crate::abi::consts::ROW_EXCLUSIVE_LOCK;
pub use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};

pub fn cstr_of(s: &str) -> CString {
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
    let mut r = pg_leaf!(RootLimit; i32s_0: 2, i32s_2: code as i32, p0: cm.as_ptr().cast_mut().cast(), p1: cd .as_ref() .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast()), p2: ch .as_ref() .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast()), b0: is_error);
    // SAFETY: `cm`/`cd`/`ch` live across `call3`.
    unsafe { r.try_call() }
}

pub(crate) unsafe fn pg_notice(
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    unsafe { pg_emit_msg(false, 0, msg, detail, hint) }
}

pub unsafe fn pg_error(
    code: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    unsafe { pg_emit_msg(true, code, msg, detail, hint) }
}

pub(crate) unsafe fn pg_corrupt(index: *mut HostRel, msg: &str) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: index.cast(), p1: cm.as_ptr().cast_mut().cast(), b0: true);
    // SAFETY: `index` and `cm` are valid.
    unsafe { r.try_call() }
}

pub(crate) unsafe fn pg_option_err(
    opt: *const c_char,
    val: *const c_char,
    msg: *const c_char,
) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: opt.cast_mut().cast(), p1: val.cast_mut().cast(), p2: msg.cast_mut().cast(), b0: false);
    // SAFETY: pointers are valid NUL-terminated C strings.
    unsafe { r.try_call() }
}

#[derive(Copy, Clone, Default, Debug)]
pub struct RelMetaInfo {
    pub oid: u32,
    pub relnum: u32,
    pub nsp: u32,
    pub syshash: u32,
    pub indrelid: u32,
    pub opcintype0: u32,
    pub relkind: c_char,
    pub natts: i32,
    pub nkeyatts: i32,
    pub name: *const c_char,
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

pub unsafe fn rel_meta_info(rel: *mut HostRel) -> Result<RelMetaInfo, SiftError> {
    let mut r = pg_leaf!(RootRelation; p0: rel.cast());
    // SAFETY: `rel` is a valid open `Relation`.
    unsafe { r.try_call()? };
    Ok(RelMetaInfo {
        oid: r.u32s_0,
        relnum: r.u32s_1,
        nsp: r.u32s_2,
        syshash: r.u32s_3,
        indrelid: r.u32s_4,
        opcintype0: r.u32s_5,
        relkind: r.i32s_1 as c_char,
        natts: r.i32s_2,
        nkeyatts: r.i32s_3,
        name: r.p1.cast(),
        indkey: r.p3.cast(),
        opfamily: r.p4.cast(),
        indcollation: r.p5.cast(),
        known_out: r.b0,
        is_heap_am: r.b1,
        indisvalid: r.b2,
        indisunique: r.b3,
        is_col_index: r.b4,
        is_ready: r.b5,
        relam: r.u64s_0 as u32,
    })
}

pub(crate) unsafe fn rel_exists(oid: u32) -> bool {
    let mut r = pg_leaf!(RootPredicate; i32s_0: 0, u32s_0: oid);
    // SAFETY: read-only syscache existence probe.
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}

pub(crate) unsafe fn opt_str(rel: *mut HostRel, which: i32) -> *const c_char {
    let mut r = pg_leaf!(RootOptions; i32s_0: 1, p0: rel.cast(), i32s_2: which);
    // SAFETY: `rel` is a valid index relation.
    unsafe {
        let _ = r.try_call();
    };
    r.p1.cast()
}

pub(crate) unsafe fn dir_read_snap(
    rel: *mut HostRel,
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
    let mut r = pg_leaf!(RootDirectory; i32s_0: kind, p0: rel.cast(), b0: scope, b1: plain_segs);
    // SAFETY: `rel` is a valid open relation.
    unsafe { r.try_call()? };
    Ok((
        r.p1,
        r.p2.cast(),
        r.i32s_2,
        r.u32s_0,
        r.u32s_1,
        r.u64s_0,
        r.i32s_3,
        r.u32s_2,
        r.p5,
    ))
}

pub(crate) unsafe fn dir_version(index: *mut HostRel) -> Result<u32, SiftError> {
    let mut r = pg_leaf!(RootDirectory; i32s_0: 4, p0: index.cast(), b0: false);
    // SAFETY: `index` is valid.
    unsafe { r.try_call()? };
    Ok(r.u32s_0)
}

pub(crate) unsafe fn snap_version(snap: *const c_void) -> u32 {
    let mut r = pg_leaf!(RootDirectory; i32s_0: 4, p0: snap.cast_mut(), b0: true);
    // SAFETY: `snap` is a valid `SiftDirSnapshot`.
    unsafe {
        let _ = r.try_call();
    };
    r.u32s_0
}

pub(crate) unsafe fn f1_limit_get(name: *const c_char, def: i64) -> i64 {
    let mut r = pg_leaf!(RootLimit; i32s_0: 0, p0: name.cast_mut().cast(), i64s_0: def);
    // SAFETY: `name` is null or valid NUL-terminated string.
    unsafe {
        let _ = r.try_call();
    };
    r.i64s_1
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

pub unsafe fn cur_mcxt() -> *mut HostMemCtx {
    let mut r = pg_leaf!(RootMemory; i32s_0: 2, b0: true);
    // SAFETY: reads `CurrentMemoryContext`.
    unsafe {
        let _ = r.try_call();
    };
    r.p2.cast()
}

pub unsafe fn mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut r = pg_leaf!(RootMemory; i32s_0: 2, p0: cx.cast(), b0: false);
    // SAFETY: switches `CurrentMemoryContext`.
    unsafe {
        let _ = r.try_call();
    };
    r.p2.cast()
}

pub(crate) unsafe fn mcxt_create(
    parent: *mut HostMemCtx,
    name: &'static CStr,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    let mut r = pg_leaf!(RootMemory; i32s_0: 0, p0: parent.cast(), p1: name.as_ptr().cast_mut().cast(), b0: small);
    // SAFETY: `name` is static NUL-terminated string.
    unsafe { r.try_call()? };
    Ok(r.p2.cast())
}

pub unsafe fn mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut r = pg_leaf!(RootMemory; i32s_0: 5, p0: cx.cast(), b0: true);
        // SAFETY: `cx` is a valid `MemoryContext`.
        unsafe {
            let _ = r.try_call();
        };
    }
}

pub unsafe fn mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut r = pg_leaf!(RootMemory; i32s_0: 5, p0: cx.cast(), b0: false);
        // SAFETY: `cx` is a valid `MemoryContext`.
        unsafe {
            let _ = r.try_call();
        };
    }
}

pub(crate) unsafe fn mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> i64 {
    let mut r = pg_leaf!(RootMemory; i32s_0: 4, p0: cx.cast(), b0: recurse);
    // SAFETY: `cx` is a valid `MemoryContext`.
    unsafe {
        let _ = r.try_call();
    };
    r.i64s_0
}

pub(crate) unsafe fn xid_op(which: i32) -> Result<u32, SiftError> {
    let mut r = pg_leaf!(RootCommand; i32s_0: which);
    // SAFETY: calls PG xid/cid leaf under `SIFT_HOST_TRY`.
    unsafe { r.try_call()? };
    Ok(r.u32s_0)
}

pub(crate) unsafe fn xid_is_current(xid: u32) -> bool {
    let mut r = pg_leaf!(RootCommand; i32s_0: 5, u32s_0: xid);
    // SAFETY: pure PG transaction-id predicate.
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}

pub unsafe fn list_len(lst: *mut c_void) -> i32 {
    let mut r = pg_leaf!(RootFormat; i32s_0: 11, p0: lst);
    // SAFETY: `lst` is a PG `List *` or NULL.
    unsafe {
        let _ = r.try_call();
    };
    r.i32s_2
}

pub(crate) unsafe fn list_nth_oid(lst: *mut c_void, idx: i32) -> u32 {
    let mut r = pg_leaf!(RootFormat; i32s_0: 15, p0: lst, i32s_2: idx);
    // SAFETY: `idx < list_len(lst)`.
    unsafe {
        let _ = r.try_call();
    };
    r.u32s_1
}

pub unsafe fn list_nth_ptr(lst: *mut c_void, idx: i32) -> *mut c_void {
    let mut r = pg_leaf!(RootFormat; i32s_0: 8, p0: lst, i32s_2: idx);
    // SAFETY: `idx < list_len(lst)`.
    unsafe {
        let _ = r.try_call();
    };
    r.p1
}

pub(crate) unsafe fn list_member_oid(lst: *mut c_void, oid: u32) -> bool {
    let mut r = pg_leaf!(RootPredicate; i32s_0: 8, p0: lst, u32s_0: oid);
    // SAFETY: `lst` is a PG `List *` or NULL.
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}

pub(crate) unsafe fn list_free(lst: *mut c_void) {
    if !lst.is_null() {
        let mut r = pg_leaf!(RootFormat; i32s_0: 18, p0: lst);
        // SAFETY: `lst` is a valid PG `List *`.
        unsafe {
            let _ = r.try_call();
        };
    }
}

pub(crate) unsafe fn test_flag(which: i32) -> bool {
    let mut r = pg_leaf!(RootPage; i32s_0: 12, i32s_2: which);
    // SAFETY: reads static testing bool flag.
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}

pub unsafe fn table_open(oid: u32, lock: i32) -> Result<*mut HostRel, SiftError> {
    let mut r = pg_leaf!(RootOpen; i32s_0: 2, u32s_0: oid, i32s_2: lock);
    // SAFETY: invokes `table_open` under `SIFT_HOST_TRY`.
    unsafe { r.try_call()? };
    Ok(r.p0.cast())
}

pub unsafe fn table_close(rel: *mut HostRel, lock: i32) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOpen; i32s_0: 7, p0: rel.cast(), i32s_2: lock);
    // SAFETY: invokes `table_close` under `SIFT_HOST_TRY`.
    unsafe { r.try_call() }
}

pub unsafe fn index_open(oid: u32, lock: i32) -> Result<*mut HostRel, SiftError> {
    let mut r = pg_leaf!(RootOpen; i32s_0: 3, u32s_0: oid, i32s_2: lock);
    // SAFETY: invokes `index_open` under `SIFT_HOST_TRY`.
    unsafe { r.try_call()? };
    Ok(r.p0.cast())
}

pub unsafe fn index_close(rel: *mut HostRel, lock: i32) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOpen; i32s_0: 6, p0: rel.cast(), i32s_2: lock);
    // SAFETY: invokes `index_close` under `SIFT_HOST_TRY`.
    unsafe { r.try_call() }
}

pub unsafe fn relation_close(rel: *mut HostRel, lock: i32) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOpen; i32s_0: 5, p0: rel.cast(), i32s_2: lock);
    // SAFETY: invokes `relation_close` under `SIFT_HOST_TRY`.
    unsafe { r.try_call() }
}

pub unsafe fn palloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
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
    let mut r = pg_leaf!(RootMemory; i32s_0: 3, p0: p, u64s_0: bytes.max(1) as u64, b1: true);
    // SAFETY: invokes `repalloc` under `SIFT_HOST_TRY`.
    unsafe { r.try_call()? };
    Ok(r.p2.cast())
}

pub unsafe fn pfree(p: *mut c_void) {
    if !p.is_null() {
        let mut r = pg_leaf!(RootMemory; i32s_0: 3, p0: p);
        // SAFETY: invokes `pfree` under `SIFT_HOST_TRY`.
        unsafe {
            let _ = r.try_call();
        };
    }
}

pub(crate) unsafe fn pstrdup(s: *const c_char) -> Result<*mut c_char, SiftError> {
    let mut r = pg_leaf!(RootMemory; i32s_0: 3, p0: s.cast_mut().cast(), b0: true);
    // SAFETY: invokes `pstrdup` under `SIFT_HOST_TRY`.
    unsafe { r.try_call()? };
    Ok(r.p2.cast())
}

/// Infallible C->Rust callback router for `f1_pg_root_hooks.c`.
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
            2 => super::am::stmt_done_impl(u),
            3 => super::rel_cache::rc_leaf_inval_impl(),
            4 => return super::rel_cache::rc_leaf_oldest_impl(),
            5 => return u64::from(super::rel_cache::rc_leaf_evict_one_impl()),
            6 => super::rel_cache::rc_leaf_evict_all_impl(),
            7 => super::tomblog::tl_inval_impl(u as u32),
            8 => super::tomblog::tl_xact_impl(u as c_int),
            9 => return super::tomblog::tl_oldest_impl(),
            10 => return u64::from(super::tomblog::tl_evict_one_impl()),
            11 => super::tomblog::tl_evict_all_impl(),
            12 => super::tomblog::tl_unpin_impl(u as u32),
            13 => super::rowkey::dead_share_reset_impl(),
            15 => return u64::from(super::tombstone_vacuum::drop_keep_cb_rs(a, b, u != 0)),
            17 => return u64::from(super::rowkey::dead_share_push_impl(u)),
            _ => (),
        }
        0
    }
}

/// Fallible C->Rust callback router for `f1_pg_root_hooks.c`.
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
                    super::tombstone_vacuum::dead_keys_write_rs(a)?;
                    0
                }
                16 => u64::from(super::tombstone_vacuum::drop_dv_cb_rs(a, b, u as u32)?),
                20 => {
                    super::pg_verify::vfy_step_store(a)?;
                    0
                }
                21 => {
                    super::pg_verify::vfy_after_store(a)?;
                    0
                }
                22 => {
                    super::pg_verify::vfy_step_segment(a)?;
                    0
                }
                23 => {
                    super::pg_verify::vfy_step_totals(a)?;
                    0
                }
                24 => u64::from(super::pg_verify::vfy_step_extra(a, b)?),
                25 => {
                    super::pg_verify::vfy_step_heap(a)?;
                    0
                }
                26 => {
                    super::pg_verify::vfy_cleanup(a)?;
                    0
                }
                27 => {
                    super::pg_verify::vfy_step_part_bounds(a)?;
                    0
                }
                28 => {
                    super::pg_verify::vfy_step_duplicates(a)?;
                    0
                }
                29 => {
                    super::pg_verify::vfy_step_scope(a)?;
                    0
                }
                30 => {
                    super::pg_verify::vfy_heap_cb(a, b, c, d)?;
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

pub(crate) unsafe fn attribute_name(oid: u32, att: i16) -> Result<*mut c_void, SiftError> {
    let mut req = pg_leaf!(RootFormat; i32s_0: 1, u32s_0: oid, i32s_2: i32::from(att));
    unsafe { req.try_call()? };
    Ok(req.p1)
}
