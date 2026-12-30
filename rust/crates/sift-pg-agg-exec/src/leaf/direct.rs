use crate::pg::externs::CurrentMemoryContext;
use core::ffi::{c_int, c_void};
use sift_abi::handles::SiftSpillSet;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    pub(super) fn BufFileReadMaybeEOF(file: *mut sift_abi::HostBufFile, ptr: *mut u8, size: usize, eof_ok: bool) -> usize;
    pub(super) fn PrefetchBuffer(reln: *mut sift_abi::HostRel, forknum: c_int, blocknum: u32);
    pub(super) fn sift_spill_put(s: *mut SiftSpillSet, part: u32, tag: u64, bytes: *const u8, len: u32);
}
unsafe extern "C" {
    pub(super) fn sift_leaf_spill_limit() -> u64;
    pub(super) fn sift_leaf_mvcc(snap: *mut sift_abi::HostSnap) -> bool;
    pub(super) fn sift_leaf_prefetch(heap: *mut c_void, limit: i32) -> i32;
    pub(super) fn sift_leaf_latch(procno: i32);
    pub(super) fn sift_leaf_rows(ps: *const c_void) -> f64;
    pub(super) fn sift_leaf_store(tuple: *mut c_void, slot: *mut sift_abi::HostSlot);
    pub(super) fn sift_leaf_outer(ec: *mut c_void, slot: *mut c_void);
    pub(crate) fn sift_leaf_int_key(typ: u32, val: i64) -> u64;
    pub(super) fn sift_leaf_sort_key(ss: *mut c_void, i: i32) -> *mut c_void;
    pub(super) fn sift_leaf_first_bytes(cx: *mut c_void, slot: *mut c_void) -> u64;
    pub(super) fn sift_leaf_reset_row(ps: *mut c_void);
    pub(super) fn sift_leaf_first_free(ps: *mut c_void);
    pub(super) fn sift_leaf_source_close(source: *mut c_void);
    pub(super) fn sift_leaf_finish_eval(h: *mut c_void);
    pub(super) fn sift_leaf_close_hash(h: *mut c_void);
    pub(super) fn sift_leaf_hash_slot(h: *mut c_void, tup: *mut c_void) -> *mut c_void;
    pub(super) fn sift_leaf_install(set: *mut c_void);
    pub(crate) fn sift_leaf_text(
        datum: u64,
        ptr: *mut *const u8,
        len: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_leaf_nvec(spec: *const c_void) -> i32;
    pub(super) fn sift_leaf_takes(g: *const c_void, call: *const c_void, row: u16) -> bool;
    pub(super) fn sift_leaf_needs_check(
        g: *const c_void,
        set: *const c_void,
        bytes: u64,
        near_limit: bool,
        cap: u16,
    ) -> bool;
    pub(super) fn sift_leaf_bytes(set: *const c_void) -> u64;
}
pub(crate) fn try_pg<T>(call: impl FnOnce() -> T) -> Result<T, sift_host::SiftError> {
    unsafe {
        let saved = CurrentMemoryContext;
        let result = crate::abi::pg_leaves::c_try(call);
        CurrentMemoryContext = saved;
        result
    }
}
pub(crate) fn try_out<T>(
    call: impl FnOnce() -> T,
    write: impl FnOnce(T),
) -> Result<(), sift_host::SiftError> {
    try_pg(call).map(write)
}
#[inline]
pub(super) unsafe fn try_pg_err<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    unsafe { crate::common::status(try_pg(f), err) }
}
#[inline]
pub(crate) unsafe fn buffile_create_temp(
    interxact: bool,
) -> Result<*mut sift_abi::HostBufFile, sift_host::SiftError> {
    let mut bf = core::ptr::null_mut();
    crate::guard::call_host(|eb| unsafe {
        crate::c::sift_host_buffile_create_temp(interxact, &mut bf, eb)
    })?;
    Ok(bf)
}
#[inline]
pub(crate) unsafe fn buffile_write(
    f: *mut sift_abi::HostBufFile,
    src: *const u8,
    len: usize,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|eb| unsafe { crate::c::sift_host_buffile_write(f, src, len, eb) })
}
#[inline]
pub(crate) unsafe fn buffile_read_exact(
    f: *mut sift_abi::HostBufFile,
    dst: *mut u8,
    len: usize,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|eb| unsafe { crate::c::sift_host_buffile_read_exact(f, dst, len, eb) })
}
#[inline]
pub(crate) unsafe fn buffile_seek(
    f: *mut sift_abi::HostBufFile,
    fileno: i32,
    offset: i64,
    whence: i32,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|eb| unsafe {
        crate::c::sift_host_buffile_seek(f, fileno, offset, whence, eb)
    })
}
