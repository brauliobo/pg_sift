//! Direct C-ABI vtable & limit entrypoints for S3/R2 tiered storage backend
//! (replaces `src/col/f2/tier/s3_bridge.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::c_host::sift_host_limit_get;
use crate::f2_storage::tier::{SIFT_TIER_OK, SiftTierErrC};

use super::pg_rs_call;
use super::tier_io::{CTierBackend, CTierListing, CTierObjInfo, CTierRangeGet};
use super::tier_s3::{
    sift_rs_s3_del, sift_rs_s3_get, sift_rs_s3_get_batch, sift_rs_s3_head, sift_rs_s3_put,
};
use super::tier_s3_multi::sift_rs_s3_multipart;
use super::tier_s3_open::{
    sift_r3_s3_async_cancel, sift_r3_s3_async_step, sift_r3_s3_async_submit, sift_r3_s3_close,
    sift_rs_s3_async_pop, sift_rs_s3_list,
};

const S3_PART_MIN: i64 = 16 << 20;

/// C-ABI mirror of `SiftTierBackendOps` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CTierBackendOps {
    pub put: unsafe extern "C" fn(
        *mut CTierBackend,
        *const c_char,
        *const c_void,
        *const c_char,
        *mut CTierObjInfo,
        *mut SiftTierErrC,
    ) -> c_int,
    pub head: unsafe extern "C" fn(
        *mut CTierBackend,
        *const c_char,
        *mut CTierObjInfo,
        *mut SiftTierErrC,
    ) -> c_int,
    pub get: unsafe extern "C" fn(
        *mut CTierBackend,
        *const c_char,
        u64,
        u64,
        *mut c_void,
        *mut SiftTierErrC,
    ) -> c_int,
    pub del: unsafe extern "C" fn(*mut CTierBackend, *const c_char, *mut SiftTierErrC) -> c_int,
    pub list: unsafe extern "C" fn(
        *mut CTierBackend,
        *const c_char,
        *mut CTierListing,
        *mut SiftTierErrC,
    ) -> c_int,
    pub close: unsafe extern "C" fn(*mut CTierBackend),
    pub multipart: unsafe extern "C" fn(
        *mut CTierBackend,
        *const c_char,
        *const c_void,
        *mut u32,
        *mut u8,
        *mut CTierObjInfo,
        *mut SiftTierErrC,
    ) -> c_int,
    pub get_batch: unsafe extern "C" fn(
        *mut CTierBackend,
        *const CTierRangeGet,
        c_int,
        *mut SiftTierErrC,
    ) -> c_int,
    pub async_submit: unsafe extern "C" fn(
        *mut CTierBackend,
        *mut c_void,
        *const CTierRangeGet,
        *mut c_void,
        *mut *mut c_void,
        *mut SiftTierErrC,
    ) -> c_int,
    pub async_step: unsafe extern "C" fn(
        *mut CTierBackend,
        *mut c_void,
        c_int,
        *mut c_int,
        *mut SiftTierErrC,
    ) -> c_int,
    pub async_pop: unsafe extern "C" fn(*mut CTierBackend, *mut c_void, *mut c_void) -> bool,
    pub async_cancel: unsafe extern "C" fn(*mut CTierBackend, *mut c_void),
}

/// Returns the configured minimum S3 multipart chunk size (`sift_r3_s3_part_min`).
pub(crate) fn sift_r3_s3_part_min() -> u64 {
    // SAFETY: `sift_host_limit_get` is an infallible static lookup.
    unsafe { sift_host_limit_get(c"s3_part_min".as_ptr(), S3_PART_MIN) as u64 }
}

unsafe extern "C" fn s3_put_c(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_put(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_put(be, key, src, sha256_hex, info, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_head_c(
    be: *mut CTierBackend,
    key: *const c_char,
    info: *mut CTierObjInfo,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_head(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_head(be, key, info, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_get_c(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_get(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_get(be, key, off, len, dst, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_del_c(
    be: *mut CTierBackend,
    key: *const c_char,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_del(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_del(be, key, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_list_c(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_list(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_list(be, prefix, page, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_multipart_c(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    crc: *mut u32,
    sha: *mut u8,
    info: *mut CTierObjInfo,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_multipart(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_multipart(be, key, src, crc, sha, info, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_get_batch_c(
    be: *mut CTierBackend,
    gets: *const CTierRangeGet,
    n: c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_get_batch(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_get_batch(be, gets, n, err, &mut rc, eb)
        });
    }
    rc
}

unsafe extern "C" fn s3_async_pop_c(
    be: *mut CTierBackend,
    owner: *mut c_void,
    done: *mut c_void,
) -> bool {
    let mut popped = false;
    // SAFETY: matches `SIFT_RS_CALL(NULL, sift_rs_s3_async_pop(...))`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_s3_async_pop(be, owner, done.cast(), &mut popped, eb)
        });
    }
    popped
}

static R3_S3_OPS: CTierBackendOps = CTierBackendOps {
    put: s3_put_c,
    head: s3_head_c,
    get: s3_get_c,
    del: s3_del_c,
    list: s3_list_c,
    close: sift_r3_s3_close,
    multipart: s3_multipart_c,
    get_batch: s3_get_batch_c,
    async_submit: sift_r3_s3_async_submit,
    async_step: sift_r3_s3_async_step,
    async_pop: s3_async_pop_c,
    async_cancel: sift_r3_s3_async_cancel,
};

/// Returns the static S3/R2 backend operations vtable (`sift_r3_s3_ops`).
pub(crate) fn sift_r3_s3_ops() -> *const CTierBackendOps {
    &R3_S3_OPS
}
