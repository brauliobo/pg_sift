use crate::pg::externs::CurrentMemoryContext;
use core::ffi::c_int;
use sift_abi::handles::SiftSpillSet;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    pub(super) fn BufFileReadMaybeEOF(file: *mut sift_abi::HostBufFile, ptr: *mut u8, size: usize, eof_ok: bool) -> usize;
    pub(super) fn PrefetchBuffer(reln: *mut sift_abi::HostRel, forknum: c_int, blocknum: u32);
    pub(super) fn sift_spill_put(s: *mut SiftSpillSet, part: u32, tag: u64, bytes: *const u8, len: u32);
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
pub(super) unsafe fn pg_out<T: Copy>(
    err: *mut SiftErrBuf,
    call: impl FnOnce() -> T,
    write: impl FnOnce(T),
) -> SiftStatus {
    unsafe { crate::common::status(try_out(call, write), err) }
}
