//! Unified PG leaf bridge for `src/host_pg/f2_storage_leaf_pg.c`, replacing all
//! 11 `src/host_pg/f2_storage_pg_*.c` files.

pub mod compact_prune;
pub mod dyn_pg;
pub mod gbuf_pg;
pub mod gpu_pg;
pub mod hooks;
pub mod kll_pg;
pub mod part_io;
pub mod proj_pg;
pub mod proj_scan_pg;
pub mod xform_pg;

pub use compact_prune::*;
pub use dyn_pg::*;
pub use gbuf_pg::*;
pub use gpu_pg::*;
pub use hooks::*;
pub use kll_pg::*;
pub use part_io::*;
pub use proj_pg::*;
pub use proj_scan_pg::*;
pub use xform_pg::*;

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;

/// Unified request struct matching `SiftF2StorReq` in `src/host_pg/f2_storage_leaf_pg.c`.
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct SiftF2StorReq {
    pub u64s: [u64; 6],
    pub i64s: [i64; 2],
    pub f64s: [f64; 2],
    pub p: [*mut c_void; 8],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

impl Default for SiftF2StorReq {
    #[inline]
    fn default() -> Self {
        Self {
            u64s: [0; 6],
            i64s: [0; 2],
            f64s: [0.0; 2],
            p: [ptr::null_mut(); 8],
            u32s: [0; 8],
            i32s: [0; 8],
        }
    }
}

impl SiftF2StorReq {
    #[inline]
    pub(crate) fn with_i32s(mut self, vals: &[i32]) -> Self {
        for (i, &v) in vals.iter().enumerate() {
            self.i32s[i] = v;
        }
        self
    }

    #[inline]
    pub(crate) fn with_ptrs(mut self, ptrs: &[*mut c_void]) -> Self {
        for (i, &v) in ptrs.iter().enumerate() {
            self.p[i] = v;
        }
        self
    }
}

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
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = k;
    r.i32s[1] = s;
    r.p[0] = p0;
    r.p[1] = p1;
    r
}

#[inline(always)]
pub(crate) unsafe fn st_fast(op: u32, r: &mut SiftF2StorReq) {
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
pub(crate) unsafe fn st_op_res(op: u32, r: &mut SiftF2StorReq) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { st_op(op, r, &mut eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(crate::f2::storage::common::err_from_buf(st, &eb))
    }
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
pub(crate) unsafe fn stor_rel_info(rel: *mut c_void, loc_out: *mut c_void) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 3;
    r.p[0] = rel;
    r.p[1] = loc_out;
    unsafe { st_fast(1, &mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_rel_att(rel: *mut c_void, idx: i32) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = idx;
    r.p[0] = rel;
    unsafe { st_fast(1, &mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_store_info(store: *const c_void, part: i32) -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 9;
    r.i32s[1] = part;
    r.p[0] = store.cast_mut();
    unsafe { st_fast(2, &mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_globals() -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    unsafe { sift_pg_f2_stor_fast1_pg(&mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_sift_globals() -> SiftF2StorReq {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 11;
    unsafe { sift_pg_f2_stor_fast_gpu(&mut r) };
    r
}

#[inline]
pub(crate) unsafe fn stor_mcxt_alloc_zero(
    cx: *mut c_void,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut r = st_req(2, 3, cx, ptr::null_mut());
    r.u64s[0] = bytes as u64;
    host_try(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })?;
    Ok(r.p[2])
}

#[inline]
pub(crate) unsafe fn stor_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    kind: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = st_req(2, kind, parent, name.cast_mut().cast());
    host_try(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })?;
    Ok(r.p[2])
}

#[inline]
pub(crate) unsafe fn stor_mcxt_reg_cb(
    cx: *mut c_void,
    func: *mut c_void,
    arg: *mut c_void,
    slot: *mut c_void,
) -> Result<(), SiftError> {
    let mut r = st_req(3, 0, cx, func);
    r.p[2] = arg;
    r.p[3] = slot;
    host_try(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })
}

#[inline]
pub(crate) unsafe fn stor_mcxt_delete(cx: *mut c_void) {
    let mut r = st_req(4, 0, cx, ptr::null_mut());
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_f2_stor_op_mcxt(&mut r, &mut eb) };
}
