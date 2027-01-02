//! In-memory `BufFile` / `HostBufFile` stubs for standalone Rust unit tests without a server.

use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "host-pg")]
use core::sync::atomic::AtomicPtr;

#[cfg(not(feature = "host-pg"))]
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

struct MemBufFile {
    data: Vec<u8>,
    pos: usize,
}

#[cfg(not(feature = "host-pg"))]
/// # Safety
/// Test-only in-memory `HostBufFile` stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_create_temp(
    _inter_xact: bool,
    out: *mut *mut HostBufFile,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let f = Box::into_raw(Box::new(MemBufFile { data: Vec::new(), pos: 0 }));
    // SAFETY: `out` is writable.
    unsafe { *out = f.cast() };
    SiftStatus::Ok
}

#[cfg(not(feature = "host-pg"))]
/// # Safety
/// Test-only `HostBufFile` write stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_write(
    f: *mut HostBufFile,
    data: *const u8,
    len: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` came from `sift_host_buffile_create_temp` and `data` has `len` bytes.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        mf.data.extend_from_slice(core::slice::from_raw_parts(data, len));
    }
    SiftStatus::Ok
}

#[cfg(not(feature = "host-pg"))]
/// # Safety
/// Test-only `HostBufFile` read stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_read_exact(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` is valid and `dst` holds `len` bytes.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        if mf.pos + len > mf.data.len() {
            return SiftStatus::ErrCorruptData;
        }
        ptr::copy_nonoverlapping(mf.data.as_ptr().add(mf.pos), dst, len);
        mf.pos += len;
    }
    SiftStatus::Ok
}

#[cfg(not(feature = "host-pg"))]
/// # Safety
/// Test-only `HostBufFile` seek stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_seek(
    f: *mut HostBufFile,
    _fileno: i32,
    offset: i64,
    _whence: i32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` is valid.
    unsafe { (*f.cast::<MemBufFile>()).pos = offset.max(0) as usize };
    SiftStatus::Ok
}

#[cfg(not(feature = "host-pg"))]
/// # Safety
/// Test-only `HostBufFile` close stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_close(f: *mut HostBufFile) {
    if !f.is_null() {
        // SAFETY: `f` came from `Box::into_raw`.
        unsafe { drop(Box::from_raw(f.cast::<MemBufFile>())) };
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pg_try_call(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller passes a thunk with its own argument.
    unsafe { thunk(arg) };
    SiftStatus::Ok
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn BufFileCreateTemp(_inter_xact: bool) -> *mut c_void {
    Box::into_raw(Box::new(MemBufFile { data: Vec::new(), pos: 0 })).cast()
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn BufFileWrite(f: *mut c_void, data: *const c_void, len: usize) {
    // SAFETY: `f` came from `BufFileCreateTemp` and `data` has `len` bytes.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        mf.data.extend_from_slice(core::slice::from_raw_parts(data.cast::<u8>(), len));
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn BufFileReadExact(f: *mut c_void, dst: *mut c_void, len: usize) {
    // SAFETY: `f` is valid and `dst` holds `len` bytes.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        assert!(mf.pos + len <= mf.data.len(), "short read on MemBufFile");
        ptr::copy_nonoverlapping(mf.data.as_ptr().add(mf.pos), dst.cast::<u8>(), len);
        mf.pos += len;
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn BufFileSeek(f: *mut c_void, _fileno: c_int, offset: i64, _whence: c_int) -> c_int {
    // SAFETY: `f` is valid.
    unsafe { (*f.cast::<MemBufFile>()).pos = offset.max(0) as usize };
    0
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
unsafe extern "C" fn BufFileClose(f: *mut c_void) {
    if !f.is_null() {
        // SAFETY: `f` came from `Box::into_raw`.
        unsafe { drop(Box::from_raw(f.cast::<MemBufFile>())) };
    }
}

#[cfg(feature = "host-pg")]
macro_rules! unreachable_functions {
    ($($name:ident)*) => {
        $(
            #[unsafe(no_mangle)]
            extern "C" fn $name() {
                std::process::abort();
            }
        )*
    };
}

#[cfg(feature = "host-pg")]
macro_rules! null_variables {
    ($($name:ident)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(non_upper_case_globals)]
            static $name: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        )*
    };
}

#[cfg(feature = "host-pg")]
unreachable_functions! {
    AllocSetContextCreateInternal
    BufFileRead
    ResourceOwnerEnlarge
    ResourceOwnerForget
    ResourceOwnerRemember
    sift_guard
}

#[cfg(feature = "host-pg")]
null_variables! {
    CurrentMemoryContext
    CurrentResourceOwner
    TopTransactionContext
}
