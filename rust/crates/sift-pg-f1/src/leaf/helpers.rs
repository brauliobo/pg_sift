//! Shared helpers for Format 1 PG leaf adapters (`b1`/`b2`/`b3`/`conn`/`keycols`/`maint`/`track`).

use crate::common::host_out;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_dir_read;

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
    index: *mut HostRel,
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

/// Writes a leaf call's result through `out` when the call succeeded.
///
/// # Safety
/// `out` must be valid for writes.
#[inline]
pub(crate) unsafe fn cpg_out<T, U>(
    (st, c): (SiftStatus, U),
    out: *mut T,
    read: impl FnOnce(U) -> T,
) -> SiftStatus {
    if st == SiftStatus::Ok {
        // SAFETY: the caller guarantees `out` is writable.
        unsafe { *out = read(c) };
    }
    st
}

///
/// # Safety
/// `heap` must be a valid open relation handle.
#[inline]
pub(crate) unsafe fn b1_close_heap(heap: *mut sift_abi::HostRel) {
    unsafe { pg::raw::table_close(heap, &mut SiftErrBuf::zeroed()) };
}

///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn b1_open_rel(
    relid: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let c = pg::checked(unsafe { pg::raw::table_open(u64::from(relid), err) })?;
    Ok(c)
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
        crate::col::pg_prim::sift_cpg_palloc(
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
        crate::col::pg_prim::sift_cpg_mcxt_create(parent.cast(), name.as_ptr(), small, &mut cx, err)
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
            crate::col::pg_prim::sift_cpg_palloc(ptr::null_mut(), bytes, false, &mut raw, err)
        };
        if st == SiftStatus::Ok {
            Ok(raw)
        } else {
            Err(st)
        }
    } else {
        let raw = unsafe { sift_pg_agg_exec::sift_host_realloc_huge(cur, bytes, err) };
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
            $crate::leaf::helpers::b2_start_xact_open_index(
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

///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn b2_start_xact_open_index(
    oid: u64,
    lockmode: i64,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    pg::checked(unsafe { pg::raw::set_current_statement_start_timestamp(err) })?;
    let oc = pg::checked(unsafe { pg::raw::try_open_index(oid, lockmode, err) })?;
    Ok(oc)
}

pub(crate) unsafe fn index_attribute(
    index: *mut sift_abi::HostRel,
    position: i64,
) -> (u32, pg::AttributeInfo) {
    let (typid, call) = {
        let value = unsafe { pg::index_attribute(index.cast(), position) };
        (value.0, value)
    };
    (typid as u32, call)
}

pub(crate) unsafe fn maintenance_index_info(
    index: *mut sift_abi::HostRel,
) -> pg::MaintenanceSettings {
    unsafe { pg::maintenance_settings(index.cast(), 0, 0) }
}

pub(crate) unsafe fn create_context(
    parent: *mut sift_abi::HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    // SAFETY: the name outlives the context and the caller supplies its parent.
    host_out(ptr::null_mut(), |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), small, output, err)
    })
}
