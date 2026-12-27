use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
pub type PgCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
pub type PgExtCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    in_i32: *const i32,
    n_i32: c_int,
    io_u8: *mut u8,
    n_u8: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
