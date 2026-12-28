use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_dir_read;
use crate::common::host_out;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
#[derive(Default)]
pub(crate) struct CpgDirRead {
    pub snap: *mut sift_abi::handles::SiftDirSnapshot,
    pub segs: *mut SiftSegEntry,
    pub nsegs: c_int,
    pub ver: u64,
    pub meta: *mut sift_abi::handles::SiftMetaPageData,
}
#[inline]
pub(crate) unsafe fn cpg_dir_read(
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> Result<CpgDirRead, SiftStatus> {
    let mut out = CpgDirRead::default();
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
#[inline]
pub(crate) unsafe fn cpg_out<T, U>(
    (st, c): (SiftStatus, U),
    out: *mut T,
    read: impl FnOnce(U) -> T,
) -> SiftStatus {
    if st == SiftStatus::Ok {
        unsafe { *out = read(c) };
    }
    st
}
#[inline]
pub(crate) unsafe fn b1_close_heap(heap: *mut HostRel) {
    unsafe { pg::raw::table_close(heap, &mut SiftErrBuf::default()) };
}
#[inline]
pub(crate) unsafe fn b1_open_rel(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let c = pg::checked(unsafe { pg::raw::table_open(u64::from(relid), err) })?;
    Ok(c.cast())
}
#[inline]
pub(crate) unsafe fn cpg_palloc_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    zero: bool,
    err: &mut SiftErrBuf,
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
#[inline]
pub(crate) unsafe fn cpg_mcxt_create_child(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let mut cx = ptr::null_mut();
    let st = unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), small, &mut cx, err)
    };
    if st == SiftStatus::Ok {
        Ok(cx)
    } else {
        Err(st)
    }
}
#[inline]
pub(crate) unsafe fn cpg_grow_huge(
    cur: *mut c_void,
    bytes: usize,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        if cur.is_null() {
            let mut raw = ptr::null_mut();
            let st =
                crate::col::pg_prim::sift_cpg_palloc(ptr::null_mut(), bytes, false, &mut raw, err);
            if st == SiftStatus::Ok {
                Ok(raw)
            } else {
                Err(st)
            }
        } else {
            let raw = sift_pg_agg_exec::sift_host_realloc_huge(cur.cast(), bytes, err);
            if raw.is_null() {
                Err(SiftStatus::ErrOom)
            } else {
                Ok(raw.cast())
            }
        }
    }
}
#[macro_export]
macro_rules! f1_b2_xact_open_rx {
    ($indexoid:expr, $eb:expr) => {{
        let __r = {
            $crate::leaf::helpers::b2_start_xact_open_index(
                u64::from($indexoid),
                i64::from($crate::abi::consts::ROW_EXCLUSIVE_LOCK),
                $eb,
            )
        };
        match __r {
            Ok(v) => v,
            Err(st) => return st,
        }
    }};
}
#[inline]
pub(crate) fn b2_start_xact_open_index(
    oid: u64,
    lockmode: i64,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    pg::checked(unsafe { pg::raw::set_current_statement_start_timestamp(err) })?;
    let oc = pg::checked(unsafe { pg::raw::try_open_index(oid, lockmode, err) })?;
    Ok(oc.cast())
}
pub(crate) unsafe fn index_attribute(
    index: *mut HostRel,
    position: i64,
) -> (u32, pg::AttributeInfo) {
    let (typid, call) = {
        let value = unsafe { pg::index_attribute(index.cast(), position) };
        (value.0, value)
    };
    (typid as u32, call)
}
pub(crate) unsafe fn maintenance_index_info(index: *mut HostRel) -> pg::MaintenanceSettings {
    unsafe { pg::maintenance_settings(index.cast(), 0, 0) }
}
pub(crate) unsafe fn create_context(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    host_out(ptr::null_mut(), |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), small, output, err)
    })
}
