//! `SiftCoreBArgs` leaf dispatch shared by the execution leaves (`agg_exec_pg_core_b.c`).

use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::pipe::{callbacks, direct};
#[cfg(feature = "host-pg")]
use crate::agg::exec::scan::direct as scan_direct;
use crate::guard::host_try;

/// Uniform C-ABI argument/result block exchanged with `SIFT_HOST_TRY` PG leaf
/// dispatchers in `src/host_pg/agg_exec_pg_core_b.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftCoreBArgs {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub i0: i64,
    pub i1: i64,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub d0: f64,
    pub d1: f64,
    pub b0: bool,
    pub b1: bool,
}

impl Default for SiftCoreBArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            p4: ptr::null_mut(),
            i0: 0,
            i1: 0,
            u0: 0,
            u1: 0,
            u2: 0,
            d0: 0.0,
            d1: 0.0,
            b0: false,
            b1: false,
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_cb_core_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_two_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_explain_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_prune_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_scan_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_sql_stream_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) const CB_DU_STATS_PTR: u32 = 2;
pub(crate) const CB_INVOKE_U64: u32 = 3;
pub(crate) const CB_INVOKE_U32_U64: u32 = 4;
pub(crate) const CB_INVOKE_DICTSEEN_EMIT: u32 = 5;
pub(crate) const CB_TOURN_OPS_CALL: u32 = 6;
pub(crate) const CB_TOURN_PROGRESS: u32 = 7;
pub(crate) const CB_COLL_INFO: u32 = 8;
pub(crate) const CB_GSPILL_PUT: u32 = 9;
pub(crate) const CB_REC_CB: u32 = 10;
pub(crate) const CB_DETOAST_VARLENA: u32 = 11;
pub(crate) const CB_NUMERIC_OP: u32 = 12;
pub(crate) const CB_VEXPR_RAISE_SPECIAL: u32 = 13;
pub(crate) const CB_VEXPR_EXT_OP: u32 = 14;
pub(crate) const CB_OSA_AGG_INFO: u32 = 15;
pub(crate) const CB_MISC_LEAF: u32 = 16;

/// Invokes a `SIFT_HOST_TRY`-guarded C leaf dispatcher returning `Result<(), SiftError>`.
#[inline]
pub(crate) fn cb_call(
    f: unsafe extern "C" fn(u32, *mut SiftCoreBArgs, *mut SiftErrBuf) -> SiftStatus,
    op: u32,
    a: &mut SiftCoreBArgs,
) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `f` wraps PG operations in `SIFT_HOST_TRY` and reads/writes `a`.
        unsafe { f(op, a, eb) }
    })
}

#[inline]
pub(crate) fn cb_core(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_core(op, a) {
        return res;
    }
    cb_call(sift_cb_core_op, op, a)
}

#[inline]
pub(crate) fn cb_two(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_two(op, a) {
        return res;
    }
    cb_call(sift_cb_two_op, op, a)
}

#[inline]
pub(crate) fn cb_explain(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_explain(op, a) {
        return res;
    }
    cb_call(sift_cb_explain_op, op, a)
}

#[inline]
pub(crate) fn cb_pipe(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_pipe(op, a) {
        return res;
    }
    Err(SiftError::Invariant {
        msg: format!("unknown cb_pipe op {op}"),
    })
}

#[inline]
pub(crate) fn cb_prune(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_prune(op, a) {
        return res;
    }
    #[cfg(feature = "host-pg")]
    if let Some(res) = scan_direct::try_cb_prune_extra(op, a) {
        return res;
    }
    cb_call(sift_cb_prune_op, op, a)
}

#[inline]
pub(crate) fn cb_scan(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_scan(op, a) {
        return res;
    }
    #[cfg(feature = "host-pg")]
    if let Some(res) = scan_direct::try_cb_scan_state(op, a) {
        return res;
    }
    cb_call(sift_cb_scan_op, op, a)
}

#[inline]
pub(crate) fn cb_sql_stream(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_sql_stream(op, a) {
        return res;
    }
    cb_call(sift_cb_sql_stream_op, op, a)
}
