//! Unified PG leaf bridge for `host_pg/f2_storage_leaf_pg.c`, replacing all
//! 11 `src/host_pg/f2_storage_pg_*.c` files.

pub mod compact_prune;
pub mod dyn_pg;
pub mod gbuf;
pub mod gpu;
pub mod hooks;
pub mod kll;
pub mod part_io;
pub mod proj;
pub mod proj_scan;
pub mod xform;

pub use crate::storage::root::stor::compact_prune::*;
pub use crate::storage::root::stor::dyn_pg::*;
pub use crate::storage::root::stor::gbuf::*;
pub use crate::storage::root::stor::gpu::*;
pub use crate::storage::root::stor::hooks::*;
pub use crate::storage::root::stor::kll::*;
pub use crate::storage::root::stor::part_io::*;
pub use crate::storage::root::stor::proj::*;
pub use crate::storage::root::stor::proj_scan::*;
pub use crate::storage::root::stor::xform::*;
use sift_pg_base::host_result;

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/// Unified request struct matching `SiftF2StorReq` in `host_pg/f2_storage_leaf_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct SiftF2StorReq {
    pub u64s: [u64; 6],
    pub i64s: [i64; 2],
    pub f64s: [f64; 2],
    pub p: [*mut c_void; 8],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

crate::frame_fields!(
    SiftF2StorReq,
    with_u64s => u64s: u64,
    with_u32s => u32s: u32,
    with_i32s => i32s: i32,
);

unsafe extern "C" {
    pub(crate) fn sift_pg_f2_stor_fast1_pg(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast_vis(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast_resown(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast_gpu(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast1_sift(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast2_wide(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_fast2(r: *mut SiftF2StorReq);
    pub(crate) fn sift_pg_f2_stor_op_mcxt(
        r: *mut SiftF2StorReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op1(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op2(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op3_io(r: *mut SiftF2StorReq, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op3(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op4(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op5(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op6(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_stor_op7(r: *mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
pub(crate) fn st_req(k: i32, s: i32, p0: *mut c_void, p1: *mut c_void) -> SiftF2StorReq {
    SiftF2StorReq::default().with_i32s([k, s]).ptrs((p0, p1))
}

#[inline(always)]
pub(crate) fn st_fast(op: u32, r: &mut SiftF2StorReq) {
    if op == 1 {
        match r.i32s[0] {
            0 | 1 | 2 | 4 | 6 => unsafe { sift_pg_f2_stor_fast1_pg(r) },
            5 if r.i32s[1] <= 3 => unsafe { sift_pg_f2_stor_fast_vis(r) },
            10 => unsafe { sift_pg_f2_stor_fast_resown(r) },
            11 => unsafe { sift_pg_f2_stor_fast_gpu(r) },
            _ => unsafe { sift_pg_f2_stor_fast1_sift(r) },
        }
    } else {
        match r.i32s[0] {
            7 | 9 => unsafe { sift_pg_f2_stor_fast2_wide(r) },
            8 if matches!(r.i32s[1], 1..=5) => unsafe { sift_pg_f2_stor_fast2_wide(r) },
            _ => unsafe { sift_pg_f2_stor_fast2(r) },
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn st_op(op: u32, r: &mut SiftF2StorReq, err: *mut SiftErrBuf) -> SiftStatus {
    match op {
        1 => {
            if r.i32s[0] <= 4 {
                unsafe { sift_pg_f2_stor_op_mcxt(r, err) }
            } else {
                unsafe { sift_pg_f2_stor_op1(r, err) }
            }
        }
        2 => unsafe { sift_pg_f2_stor_op2(r, err) },
        3 => {
            if r.i32s[0] >= 8 {
                unsafe { sift_pg_f2_stor_op3_io(r, err) }
            } else {
                unsafe { sift_pg_f2_stor_op3(r, err) }
            }
        }
        4 => unsafe { sift_pg_f2_stor_op4(r, err) },
        5 => unsafe { sift_pg_f2_stor_op5(r, err) },
        6 => unsafe { sift_pg_f2_stor_op6(r, err) },
        _ => unsafe { sift_pg_f2_stor_op7(r, err) },
    }
}

#[inline(always)]
pub(crate) fn st_op_res(op: u32, r: &mut SiftF2StorReq) -> Result<(), SiftError> {
    // SAFETY: The host call catches PostgreSQL errors and writes to the supplied buffer.
    unsafe { host_result!(st_op(op, r)) }
}

#[inline]
pub(crate) fn sql_err(
    code: &[u8; 5],
    msg: impl Into<String>,
    detail: impl Into<String>,
    hint: impl Into<String>,
) -> SiftError {
    SiftError::HostSqlState {
        sqlstate: sift_col_am::am_orch::make_sqlstate(code[0], code[1], code[2], code[3], code[4])
            as u32,
        msg: msg.into(),
        detail: detail.into(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) unsafe fn stor_rel_info(rel: *mut HostRel, loc_out: *mut c_void) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default().with_i32s([3]).ptrs((rel, loc_out));
    st_fast(1, &mut r);
    r
}

#[inline]
pub(crate) unsafe fn stor_rel_att(rel: *mut HostRel, idx: i32) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default().with_i32s([8, idx]).p(0, rel);
    st_fast(1, &mut r);
    r
}

#[inline]
pub(crate) unsafe fn stor_store_info(
    store: *const sift_pg_table::types::CSiftF2Store,
    part: i32,
) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default()
        .with_i32s([9, part])
        .p(0, store.cast_mut());
    st_fast(2, &mut r);
    r
}

#[inline]
pub(crate) fn stor_globals() -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default().with_i32s([0]);
    unsafe { sift_pg_f2_stor_fast1_pg(&mut r) };
    r
}

#[inline]
pub(crate) fn stor_sift_globals() -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default().with_i32s([11]);
    unsafe { sift_pg_f2_stor_fast_gpu(&mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_mcxt_alloc_zero(
    cx: *mut HostMemCtx,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut r = st_req(2, 3, cx.cast(), ptr::null_mut());
    r.u64s[0] = bytes as u64;
    unsafe { host_result!(sift_pg_f2_stor_op_mcxt(&mut r)) }?;
    Ok(r.p[2])
}

#[inline]
pub(crate) unsafe fn stor_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    kind: i32,
) -> Result<*mut HostMemCtx, SiftError> {
    let r = sift_pg_base::guard::host_out(
        st_req(2, kind, parent.cast(), name.cast_mut().cast()),
        |output, eb| unsafe { sift_pg_f2_stor_op_mcxt(output, eb) },
    )?;
    Ok(r.p[2].cast())
}

#[inline]
pub(crate) unsafe fn stor_mcxt_reg_cb(
    cx: *mut HostMemCtx,
    func: *mut c_void,
    arg: *mut c_void,
    slot: *mut c_void,
) -> Result<(), SiftError> {
    let mut r = st_req(3, 0, cx.cast(), func);
    r.p[2] = arg;
    r.p[3] = slot;
    unsafe { host_result!(sift_pg_f2_stor_op_mcxt(&mut r)) }
}

#[inline]
pub(crate) unsafe fn stor_mcxt_delete(cx: *mut HostMemCtx) {
    let mut r = st_req(4, 0, cx.cast(), ptr::null_mut());
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_f2_stor_op_mcxt(&mut r, &mut eb) };
}
