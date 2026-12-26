//! Shared helpers for Format 1 PG leaf adapters (`b1`/`b2`/`b3`/`conn`/`keycols`/`maint`/`track`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::SiftSegEntry;
use crate::f1::leaf::leaf_b1::b1_op;
use crate::f1::leaf::leaf_b2::b2_op;
use crate::f1::leaf::leaf_b3::b3_op;
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_dir_read};

/// Runs a fallible `b1_op`/`b2_op`/`b3_op` `CpgCall`, returning early with the `SiftStatus` error.
#[macro_export]
macro_rules! f1_cpg_try {
    ($op_fn:expr, $op:expr, $err:expr $(, $field:ident [$idx:expr] = $val:expr)* $(,)?) => {{
        let mut _c = $crate::r3_col_ffi::pg_prim::CpgCall::default();
        $(_c.$field[$idx] = $val;)*
        let _st = unsafe { ($op_fn)($op, &mut _c, $err) };
        if _st != sift_abi::SiftStatus::Ok {
            return _st;
        }
        _c
    }};
}

/// Runs an infallible `b1_q`/`b2_q`/`b3_q` `CpgCall` and returns `(ret, call)`.
#[macro_export]
macro_rules! f1_cpg_q {
    ($q_fn:expr, $op:expr $(, $field:ident [$idx:expr] = $val:expr)* $(,)?) => {{
        let mut _c = $crate::r3_col_ffi::pg_prim::CpgCall::default();
        $(_c.$field[$idx] = $val;)*
        let _r = unsafe { ($q_fn)($op, &mut _c) };
        (_r, _c)
    }};
}

/// Runs a fallible `b1_op`/`b2_op`/`b3_op` `CpgCall` and returns `(status, call)`.
#[macro_export]
macro_rules! f1_cpg_op {
    ($op_fn:expr, $op:expr, $err:expr $(, $field:ident [$idx:expr] = $val:expr)* $(,)?) => {{
        let mut _c = $crate::r3_col_ffi::pg_prim::CpgCall::default();
        $(_c.$field[$idx] = $val;)*
        let _st = unsafe { ($op_fn)($op, &mut _c, $err) };
        (_st, _c)
    }};
}

/// Unpacked output of `sift_cpg_dir_read`.
pub(crate) struct CpgDirRead {
    pub snap: *mut c_void,
    pub segs: *mut SiftSegEntry,
    pub nsegs: c_int,
    pub ver: u64,
    pub meta: *mut c_void,
}

/// Reads an F1 directory snapshot via `sift_cpg_dir_read`.
///
/// # Safety
/// `index` and `err` must satisfy `sift_cpg_dir_read` preconditions.
#[inline]
pub(crate) unsafe fn cpg_dir_read(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<CpgDirRead, SiftStatus> {
    let mut out = CpgDirRead {
        snap: ptr::null_mut(),
        segs: ptr::null_mut(),
        nsegs: 0,
        ver: 0,
        meta: ptr::null_mut(),
    };
    let st = unsafe {
        sift_cpg_dir_read(
            index,
            &mut out.snap,
            &mut out.segs,
            &mut out.nsegs,
            &mut out.ver,
            &mut out.meta,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(out)
    } else {
        Err(st)
    }
}

/// Unpacks `sift_cpg_dir_read` into `(snap, segs, nsegs, ver, meta, status)` in one call.
///
/// # Safety
/// `index` and `err` must satisfy `sift_cpg_dir_read` preconditions.
#[inline]
pub(crate) unsafe fn cpg_dir_read_raw(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> (
    (*mut c_void, *mut SiftSegEntry, c_int, u64, *mut c_void),
    SiftStatus,
) {
    match unsafe { cpg_dir_read(index, err) } {
        Ok(d) => ((d.snap, d.segs, d.nsegs, d.ver, d.meta), SiftStatus::Ok),
        Err(st) => (
            (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut()),
            st,
        ),
    }
}

/// Runs `b1_op(op, &mut c, err)` with a `CpgCall` initializer and returns `Ok(c)` on success.
///
/// # Safety
/// Caller upholds `b1_op` invariants for `op`.
#[inline]
pub(crate) unsafe fn b1_call(
    op: u32,
    init: impl FnOnce(&mut CpgCall),
    err: *mut SiftErrBuf,
) -> Result<CpgCall, SiftStatus> {
    let mut c = CpgCall::default();
    init(&mut c);
    let st = unsafe { b1_op(op, &mut c, err) };
    if st == SiftStatus::Ok { Ok(c) } else { Err(st) }
}

/// Runs `b2_op(op, &mut c, err)` with a `CpgCall` initializer and returns `Ok(c)` on success.
///
/// # Safety
/// Caller upholds `b2_op` invariants for `op`.
#[inline]
pub(crate) unsafe fn b2_call(
    op: u32,
    init: impl FnOnce(&mut CpgCall),
    err: *mut SiftErrBuf,
) -> Result<CpgCall, SiftStatus> {
    let mut c = CpgCall::default();
    init(&mut c);
    let st = unsafe { b2_op(op, &mut c, err) };
    if st == SiftStatus::Ok { Ok(c) } else { Err(st) }
}

/// Runs `b3_op(op, &mut c, err)` with a `CpgCall` initializer and returns `Ok(c)` on success.
///
/// # Safety
/// Caller upholds `b3_op` invariants for `op`.
#[inline]
pub(crate) unsafe fn b3_call(
    op: u32,
    init: impl FnOnce(&mut CpgCall),
    err: *mut SiftErrBuf,
) -> Result<CpgCall, SiftStatus> {
    let mut c = CpgCall::default();
    init(&mut c);
    let st = unsafe { b3_op(op, &mut c, err) };
    if st == SiftStatus::Ok { Ok(c) } else { Err(st) }
}

/// Closes a heap relation opened via `b1_op(62, i0=0)` (ignoring error).
///
/// # Safety
/// `heap` must be a valid open relation handle.
#[inline]
pub(crate) unsafe fn b1_close_heap(heap: *mut c_void) {
    let mut cc = CpgCall::default();
    cc.i[0] = 1;
    cc.p[0] = heap;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { b1_op(62, &mut cc, &mut eb) };
}

/// Opens a relation via `b1_op(62, i0=0)` with OID `relid`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn b1_open_rel(
    relid: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let c = unsafe {
        b1_call(
            62,
            |c| {
                c.i[0] = 0;
                c.u[0] = u64::from(relid);
            },
            err,
        )
    }?;
    Ok(c.u[0] as usize as *mut c_void)
}

/// Allocates `count` items of `T` in `cx` (or current context when null) via `sift_cpg_palloc`.
///
/// # Safety
/// `cx` must be null or a valid PG `MemoryContext`; `err` must be valid.
#[inline]
pub(crate) unsafe fn cpg_palloc_typed<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_palloc(
            cx,
            count.max(1) * core::mem::size_of::<T>(),
            zero,
            &mut raw,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(raw.cast())
    } else {
        Err(st)
    }
}

/// Creates a child PG `MemoryContext` under `parent` via `sift_cpg_mcxt_create`.
///
/// # Safety
/// `parent` and `err` must be valid.
#[inline]
pub(crate) unsafe fn cpg_mcxt_create_child(
    parent: *mut c_void,
    name: &'static core::ffi::CStr,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    let mut cx = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_create(
            parent.cast(),
            name.as_ptr(),
            small,
            &mut cx,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(cx)
    } else {
        Err(st)
    }
}

/// Allocates or grows a huge PG buffer in `CurrentMemoryContext`.
///
/// # Safety
/// `cur` must be null or a live PG allocation; `err` must be valid.
#[inline]
pub(crate) unsafe fn cpg_grow_huge(
    cur: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if cur.is_null() {
        let mut raw = ptr::null_mut();
        let st = unsafe {
            crate::r3_col_ffi::pg_prim::sift_cpg_palloc(
                ptr::null_mut(),
                bytes,
                false,
                &mut raw,
                err,
            )
        };
        if st == SiftStatus::Ok {
            Ok(raw)
        } else {
            Err(st)
        }
    } else {
        let raw = unsafe { crate::flip5_agg_exec::sift_host_realloc_huge(cur, bytes, err) };
        if raw.is_null() {
            Err(SiftStatus::ErrOom)
        } else {
            Ok(raw)
        }
    }
}

/// Starts a background transaction and opens `indexoid` with `ROW_EXCLUSIVE_LOCK`,
/// returning early with `SiftStatus` on error.
#[macro_export]
macro_rules! f1_b2_xact_open_rx {
    ($indexoid:expr, $eb:expr) => {
        match unsafe {
            $crate::f1::leaf::helpers::b2_start_xact_open_index(
                u64::from($indexoid),
                i64::from($crate::abi::consts::ROW_EXCLUSIVE_LOCK),
                $eb,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        }
    };
}

/// Starts a background transaction (`b2_op(63)`) and tries to open index `oid` (`b2_op(70)`).
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn b2_start_xact_open_index(
    oid: u64,
    lockmode: i64,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let _ = unsafe { b2_call(63, |_| {}, err) }?;
    let oc = unsafe {
        b2_call(
            70,
            |c| {
                c.u[0] = oid;
                c.i[1] = lockmode;
            },
            err,
        )
    }?;
    Ok(oc.u[0] as usize as *mut c_void)
}
