use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::bytes::u64_at;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::c::{
    sift_host_alloc, sift_host_free, sift_host_limit_get, sift_host_realloc,
    sift_host_stringinfo_append, sift_host_stringinfo_len, sift_host_stringinfo_reset,
};
use sift_pg_base::guard::opt_slice;
#[inline]
pub unsafe fn host_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}
#[inline]
pub unsafe fn host_realloc(ptr_in: *mut c_void, new_bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_realloc(ptr_in, ptr::null_mut(), new_bytes.max(1), &mut eb) }
}
#[inline]
pub unsafe fn host_free<T>(ptr_in: *mut T) {
    if !ptr_in.is_null() {
        unsafe { sift_host_free(ptr_in) };
    }
}
pub unsafe fn host_strdup_bytes(cx: *mut HostMemCtx, bytes: &[u8]) -> *mut c_char {
    unsafe {
        let p = (host_alloc(cx, bytes.len() + 1, 1, false)).cast::<u8>();
        if p.is_null() {
            return ptr::null_mut();
        }
        sift_pg_base::guard::write_cstr(p, bytes);
        p.cast::<c_char>()
    }
}
#[inline]
pub unsafe fn si_append(si: *mut c_void, data: &[u8]) -> SiftStatus {
    if si.is_null() || data.is_empty() {
        return SiftStatus::Ok;
    }
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_stringinfo_append(si, data.as_ptr(), data.len(), &mut eb) }
}
#[inline]
pub unsafe fn si_pad(si: *mut c_void, start: i32, align: usize) {
    unsafe {
        let len = sift_host_stringinfo_len(si);
        let used = (len - start).max(0) as usize;
        let rem = used % align;
        if rem != 0 {
            let zeros = [0u8; 16];
            let need = align - rem;
            let _ = si_append(si, &zeros[..need]);
        }
    }
}
#[inline]
pub unsafe fn si_reset(si: *mut c_void) {
    unsafe { sift_host_stringinfo_reset(si) };
}
#[inline]
pub unsafe fn si_len(si: *const c_void) -> i32 {
    unsafe { sift_host_stringinfo_len(si) }
}
#[inline]
pub fn host_limit(name: &CStr, default_val: i64) -> i64 {
    unsafe { sift_host_limit_get(name.as_ptr(), default_val) }
}
#[inline]
pub unsafe fn write_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str, detail: &str, hint: &str) {
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(st, msg, detail, hint);
    }
}
#[inline]
pub unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return &[];
    }
    unsafe { CStr::from_ptr(p) }.to_bytes()
}
#[inline]
pub unsafe fn slice_or_empty<'a, T>(p: *const T, n: usize) -> &'a [T] {
    unsafe { opt_slice(p, n) }
}
#[inline]
pub fn le_i64(b: &[u8], off: usize) -> i64 {
    u64_at(b, off) as i64
}
