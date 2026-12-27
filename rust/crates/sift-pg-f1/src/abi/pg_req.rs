//! Shared `SiftF1APgReq` request struct and `SIFT_HOST_TRY`-guarded PG C-API leaf

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub use sift_pg_base::pg::frame::pg_rs_call;

pub(crate) use crate::abi::consts::pg_sqlstate;
pub use crate::abi::consts::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INTERNAL_ERROR,
    ERRCODE_INVALID_PARAMETER_VALUE as ERRCODE_INVALID_PARAM, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
    ERRCODE_WRONG_OBJECT_TYPE,
};
pub(crate) use crate::abi::consts_shared::ERRCODE_UNDEFINED_COLUMN;
pub(crate) const ERRCODE_OBJ_NOT_IN_PREREQ: u32 = pg_sqlstate(b"55000");

/// Internal node-tag codes returned by `f1_pg_index_scan.c` `f1a1_tag_of`.
pub const F1A_TAG_OP_EXPR: i32 = 1;
pub const F1A_TAG_SAO_EXPR: i32 = 2;
pub const F1A_TAG_NULL_TEST: i32 = 3;
pub const F1A_TAG_CONST: i32 = 4;
pub const F1A_TAG_VAR: i32 = 5;
pub const F1A_TAG_RELABEL: i32 = 6;
pub const F1A_TAG_BOOL_EXPR: i32 = 7;
pub(crate) const F1A_TAG_LIST: i32 = 8;
pub(crate) const F1A_TAG_INDEX_PATH: i32 = 9;
pub const F1A_TAG_RESTRICT_INFO: i32 = 10;
pub const F1A_TAG_PARAM: i32 = 11;
pub const F1A_FIRST_LOW_INVALID_ATTNO: i32 = -7;
pub(crate) const F1A_ANYELEMENTOID: u32 = 2283;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
    pub(crate) fn sift_f1a2_op(op: u32, r: *mut SiftF1APgReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1a3_op(op: u32, r: *mut SiftF1APgReq, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
pub unsafe fn f1a2_try(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| unsafe { sift_f1a2_op(op, r, eb) })
}

#[inline]
pub(crate) unsafe fn f1a3_try(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| unsafe { sift_f1a3_op(op, r, eb) })
}
