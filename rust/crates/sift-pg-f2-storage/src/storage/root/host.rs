//! Shared POD call frame and `SIFT_HOST_TRY` dispatcher bridges for the three
//! thin Format 2 host C leaf files (`f2_journal_tail_pg.c`, `f2_root_pg.c`,
//! `f2_root_pg_dml_maint.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::common::err_from_buf;

pub(crate) fn pg_sqlstate_err(code: [u8; 5], msg: String, hint: &str) -> SiftError {
    SiftError::HostSqlState {
        sqlstate: sift_col_am::am_orch::make_sqlstate(code[0], code[1], code[2], code[3], code[4])
            as u32,
        msg,
        detail: String::new(),
        hint: hint.to_owned(),
    }
}

/// POD call frame matching `struct F2rCall` in the thin Format 2 host C files.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2rCall {
    pub p: [*mut c_void; 8],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub b: [bool; 4],
}

impl Default for F2rCall {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            i: [0; 6],
            u: [0; 6],
            b: [false; 4],
        }
    }
}

unsafe extern "C" {
    fn f2jt_host_call(op: c_int, c: *mut F2rCall, err: *mut SiftErrBuf) -> SiftStatus;
    fn f2r_host_call(op: c_int, c: *mut F2rCall, err: *mut SiftErrBuf) -> SiftStatus;
    fn f2e_host_call(op: c_int, c: *mut F2rCall, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
unsafe fn dispatch_void(
    f: unsafe extern "C" fn(c_int, *mut F2rCall, *mut SiftErrBuf) -> SiftStatus,
    op: c_int,
    c: &mut F2rCall,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { f(op, c, &mut eb) };
}

#[inline]
unsafe fn dispatch_res(
    f: unsafe extern "C" fn(c_int, *mut F2rCall, *mut SiftErrBuf) -> SiftStatus,
    op: c_int,
    c: &mut F2rCall,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { f(op, c, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

impl F2rCall {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn with_ptrs(mut self, ptrs: &[*mut c_void]) -> Self {
        for (i, &v) in ptrs.iter().enumerate() {
            self.p[i] = v;
        }
        self
    }

    #[inline]
    pub(crate) fn with_u(mut self, vals: &[u64]) -> Self {
        for (i, &v) in vals.iter().enumerate() {
            self.u[i] = v;
        }
        self
    }

    #[inline]
    pub fn loc(&self, off: usize) -> crate::f2::storage::abi::base::CRelFileLocator {
        crate::f2::storage::abi::base::CRelFileLocator {
            spc_oid: self.u[off] as u32,
            db_oid: self.u[off + 1] as u32,
            rel_number: self.u[off + 2] as u32,
        }
    }

    #[inline]
    pub fn set_ptrs(&mut self, ps: &[*mut c_void]) {
        self.p[..ps.len()].copy_from_slice(ps);
    }

    #[inline]
    pub unsafe fn jt(&mut self, op: c_int, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { f2jt_host_call(op, self, err) }
    }

    #[inline]
    pub unsafe fn jt_void(&mut self, op: c_int) {
        unsafe { dispatch_void(f2jt_host_call, op, self) };
    }

    #[inline]
    pub unsafe fn jt_res(&mut self, op: c_int) -> Result<(), SiftError> {
        unsafe { dispatch_res(f2jt_host_call, op, self) }
    }

    #[inline]
    pub unsafe fn r(&mut self, op: c_int, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { f2r_host_call(op, self, err) }
    }

    #[inline]
    pub unsafe fn r_void(&mut self, op: c_int) {
        unsafe { dispatch_void(f2r_host_call, op, self) };
    }

    #[inline]
    pub unsafe fn r_res(&mut self, op: c_int) -> Result<(), SiftError> {
        unsafe { dispatch_res(f2r_host_call, op, self) }
    }

    #[inline]
    pub unsafe fn e(&mut self, op: c_int, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { f2e_host_call(op, self, err) }
    }

    #[inline]
    pub unsafe fn e_void(&mut self, op: c_int) {
        unsafe { dispatch_void(f2e_host_call, op, self) };
    }

    #[inline]
    pub unsafe fn e_res(&mut self, op: c_int) -> Result<(), SiftError> {
        unsafe { dispatch_res(f2e_host_call, op, self) }
    }
}
