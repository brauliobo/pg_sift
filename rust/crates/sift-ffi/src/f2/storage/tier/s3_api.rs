//! Direct C-ABI vtable & limit entrypoints for S3/R2 tiered storage backend
//! (replaces `src/col/f2/tier/s3_bridge.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::c_host::sift_host_limit_get;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};

use crate::f2::storage::abi::S3_PART_MIN;
use crate::f2::storage::common::pg_rs_call;
pub use crate::f2::storage::tier::io::CTierBackendOps;
use crate::f2::storage::tier::io::{CTierBackend, CTierListing, CTierObjInfo, CTierRangeGet};
use crate::f2::storage::tier::s3::{
    sift_rs_s3_del, sift_rs_s3_get, sift_rs_s3_get_batch, sift_rs_s3_head, sift_rs_s3_put,
};
use crate::f2::storage::tier::s3_multi::sift_rs_s3_multipart;
use crate::f2::storage::tier::s3_open::{
    sift_r3_s3_async_cancel, sift_r3_s3_async_step, sift_r3_s3_async_submit, sift_r3_s3_close,
    sift_rs_s3_async_pop, sift_rs_s3_list,
};

/// Returns the configured minimum S3 multipart chunk size (`sift_r3_s3_part_min`).
pub(crate) fn sift_r3_s3_part_min() -> u64 {
    // SAFETY: `sift_host_limit_get` is an infallible static lookup.
    unsafe { sift_host_limit_get(c"s3_part_min".as_ptr(), S3_PART_MIN as i64) as u64 }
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
    put: Some(s3_put_c),
    head: Some(s3_head_c),
    get: Some(s3_get_c),
    del: Some(s3_del_c),
    list: Some(s3_list_c),
    close: Some(sift_r3_s3_close),
    multipart: Some(s3_multipart_c),
    get_batch: Some(s3_get_batch_c),
    async_submit: Some(sift_r3_s3_async_submit),
    async_step: Some(sift_r3_s3_async_step),
    async_pop: Some(s3_async_pop_c),
    async_cancel: Some(sift_r3_s3_async_cancel),
};

/// Returns the static S3/R2 backend operations vtable (`sift_r3_s3_ops`).
pub(crate) fn sift_r3_s3_ops() -> *const CTierBackendOps {
    &R3_S3_OPS
}
