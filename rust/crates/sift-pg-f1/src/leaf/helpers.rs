use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_dir_read;
use crate::common::host_out;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[derive(Default)]
pub(crate) struct CpgDirRead {
    pub snap: *mut sift_abi::handles::SiftDirSnapshot,
    pub segs: *mut SiftSegEntry,
    pub nsegs: c_int,
    pub ver: u64,
    pub meta: *mut sift_abi::handles::SiftMetaPageData,
}
#[inline]
pub(crate) unsafe fn cpg_dir_read(index: *mut HostRel) -> Result<CpgDirRead, SiftError> {
    host_out(CpgDirRead::default(), |out, err| unsafe {
        sift_cpg_dir_read(
            index,
            &mut out.snap,
            &mut out.segs,
            &mut out.nsegs,
            &mut out.ver,
            &mut out.meta,
            err,
        )
    })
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
pub(crate) unsafe fn b1_open_rel(relid: u32) -> Result<*mut c_void, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::table_open(u64::from(relid), err) })?;
    Ok(c.cast())
}
#[inline]
pub(crate) unsafe fn cpg_palloc_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    host_out(ptr::null_mut(), |raw, err| unsafe {
        crate::col::pg_prim::sift_cpg_palloc(
            cx,
            count.max(1) * core::mem::size_of::<T>(),
            zero,
            raw,
            err,
        )
    })
    .map(|raw| raw.cast())
}
#[inline]
pub(crate) unsafe fn cpg_grow_huge(
    cur: *mut c_void,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        if cur.is_null() {
            host_out(ptr::null_mut(), |raw, err| {
                crate::col::pg_prim::sift_cpg_palloc(ptr::null_mut(), bytes, false, raw, err)
            })
        } else {
            crate::common::regrow_huge_in(ptr::null_mut(), cur.cast(), bytes).map(|p| p.cast())
        }
    }
}
#[inline]
pub(crate) fn b2_start_xact_open_index(oid: u64, lockmode: i64) -> Result<*mut c_void, SiftError> {
    pg::run(|err| unsafe { pg::raw::set_current_statement_start_timestamp(err) })?;
    let oc = pg::run(|err| unsafe { pg::raw::try_open_index(oid, lockmode, err) })?;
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
) -> Result<*mut HostMemCtx, SiftError> {
    host_out(ptr::null_mut(), |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), small, output, err)
    })
}
