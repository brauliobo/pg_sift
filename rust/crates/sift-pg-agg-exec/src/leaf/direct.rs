//! PostgreSQL calls that must restore the current memory context.

use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::pg::externs::CurrentMemoryContext;

unsafe extern "C" {
    pub(super) fn BufFileReadMaybeEOF(
        file: *mut c_void,
        ptr: *mut c_void,
        size: usize,
        eof_ok: bool,
    ) -> usize;
    pub(super) fn PrefetchBuffer(reln: *mut c_void, forknum: c_int, blocknum: u32);
    pub(super) fn sift_spill_put(
        s: *mut c_void,
        part: u32,
        tag: u64,
        bytes: *const c_void,
        len: u32,
    );
}

pub(crate) unsafe fn try_pg<T>(call: impl FnOnce() -> T) -> Result<T, sift_host::SiftError> {
    unsafe {
        let saved = CurrentMemoryContext;
        let result = crate::abi::pg_leaves::c_try(call);
        CurrentMemoryContext = saved;
        result
    }
}
pub(crate) unsafe fn try_out<T>(
    call: impl FnOnce() -> T,
    write: impl FnOnce(T),
) -> Result<(), sift_host::SiftError> {
    unsafe { try_pg(call).map(write) }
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
