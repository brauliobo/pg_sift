//! Shared `SiftF1APgReq` request struct and `SIFT_HOST_TRY`-guarded PG C-API leaf
//! dispatchers (`sift_f1a1_op`, `sift_f1a2_op`, `sift_f1a3_op`) for Format 1 F1 PG Slice A.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::err_from_buf;
pub(crate) use crate::r3_core_ffi::pg_rs_call;

pub(crate) use crate::abi::consts::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_INTERNAL_ERROR,
    ERRCODE_INVALID_PARAMETER_VALUE as ERRCODE_INVALID_PARAM, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
    ERRCODE_WRONG_OBJECT_TYPE, pg_sqlstate,
};
pub(crate) use crate::f2_source::consts::ERRCODE_UNDEFINED_COLUMN;
pub(crate) const ERRCODE_OBJ_NOT_IN_PREREQ: u32 = pg_sqlstate(b"55000");

/// Internal node-tag codes returned by `f1_leaf_a1.c` `f1a1_tag_of`.
pub(crate) const F1A_TAG_OP_EXPR: i32 = 1;
pub(crate) const F1A_TAG_SAO_EXPR: i32 = 2;
pub(crate) const F1A_TAG_NULL_TEST: i32 = 3;
pub(crate) const F1A_TAG_CONST: i32 = 4;
pub(crate) const F1A_TAG_VAR: i32 = 5;
pub(crate) const F1A_TAG_RELABEL: i32 = 6;
pub(crate) const F1A_TAG_BOOL_EXPR: i32 = 7;
pub(crate) const F1A_TAG_LIST: i32 = 8;
pub(crate) const F1A_TAG_INDEX_PATH: i32 = 9;
pub(crate) const F1A_TAG_RESTRICT_INFO: i32 = 10;
pub(crate) const F1A_TAG_PARAM: i32 = 11;
pub(crate) const F1A_FIRST_LOW_INVALID_ATTNO: i32 = -7;
pub(crate) const F1A_ANYELEMENTOID: u32 = 2283;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftF1APgReq {
    pub p: [*mut c_void; 12],
    pub u64s: [u64; 6],
    pub i64s: [i64; 4],
    pub f64s: [f64; 4],
    pub u32s: [u32; 6],
    pub i32s: [i32; 6],
    pub b: [bool; 6],
}

impl Default for SiftF1APgReq {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 12],
            u64s: [0; 6],
            i64s: [0; 4],
            f64s: [0.0; 4],
            u32s: [0; 6],
            i32s: [0; 6],
            b: [false; 6],
        }
    }
}

impl SiftF1APgReq {
    #[inline]
    pub fn sub(s: i32) -> Self {
        let mut r = Self::default();
        r.i32s[0] = s;
        r
    }
    #[inline]
    pub fn p(mut self, idx: usize, v: *mut c_void) -> Self {
        self.p[idx] = v;
        self
    }
    #[inline]
    pub fn u64v(mut self, idx: usize, v: u64) -> Self {
        self.u64s[idx] = v;
        self
    }
    #[inline]
    pub fn i64v(mut self, idx: usize, v: i64) -> Self {
        self.i64s[idx] = v;
        self
    }
    #[inline]
    pub fn f64v(mut self, idx: usize, v: f64) -> Self {
        self.f64s[idx] = v;
        self
    }
    #[inline]
    pub fn u(mut self, idx: usize, v: u32) -> Self {
        self.u32s[idx] = v;
        self
    }
    #[inline]
    pub fn i(mut self, idx: usize, v: i32) -> Self {
        self.i32s[idx] = v;
        self
    }
    #[inline]
    pub fn b(mut self, idx: usize, v: bool) -> Self {
        self.b[idx] = v;
        self
    }
}

unsafe extern "C" {
    pub(crate) fn sift_f1a1_op(op: u32, r: *mut SiftF1APgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1a2_op(op: u32, r: *mut SiftF1APgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1a3_op(op: u32, r: *mut SiftF1APgReq, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
unsafe fn dispatch_raw(
    which: u8,
    op: u32,
    r: *mut SiftF1APgReq,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `r` and `eb` are valid; all three C ops wrap PG calls in `SIFT_HOST_TRY`.
    unsafe {
        match which {
            1 => sift_f1a1_op(op, r, eb),
            2 => sift_f1a2_op(op, r, eb),
            _ => sift_f1a3_op(op, r, eb),
        }
    }
}

#[inline]
pub(crate) unsafe fn f1a_try(which: u8, op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: forwarded to `dispatch_raw` with valid stack `SiftErrBuf`.
    let st = unsafe { dispatch_raw(which, op, r, &mut eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, &eb))
    }
}

#[inline]
pub(crate) unsafe fn f1a1_try(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    // SAFETY: delegates to `f1a_try` for shard A1.
    unsafe { f1a_try(1, op, r) }
}

#[inline]
pub(crate) unsafe fn f1a2_try(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    // SAFETY: delegates to `f1a_try` for shard A2.
    unsafe { f1a_try(2, op, r) }
}

#[inline]
pub(crate) unsafe fn f1a3_try(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    // SAFETY: delegates to `f1a_try` for shard A3.
    unsafe { f1a_try(3, op, r) }
}

/// Calls `sift_f1a{which}_op` from a zero-Drop `extern "C"` boundary via `pg_rs_call`.
///
/// # Safety
/// Must be called on a PG thread with zero live Rust `Drop` locals on the stack.
#[inline]
pub(crate) unsafe fn f1a_pg(which: u8, rel: *mut c_void, op: u32, r: &mut SiftF1APgReq) {
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and raises only after return.
    unsafe { pg_rs_call(rel, |eb| dispatch_raw(which, op, r, eb)) };
}
