use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::pipe::callbacks;
#[cfg(feature = "host-pg")]
use crate::scan::direct as scan_direct;

#[derive(Copy, Clone, Debug)]
pub struct SiftCoreBArgs {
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

#[inline]
pub fn cb_scan(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_scan(op, a) {
        return res;
    }
    #[cfg(feature = "host-pg")]
    if let Some(res) = scan_direct::try_cb_scan_state(op, a) {
        return res;
    }
    Err(SiftError::Invariant {
        msg: format!("unknown cb_scan op {op}"),
    })
}

#[inline]
pub fn cb_sql_stream(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = callbacks::try_cb_sql_stream(op, a) {
        return res;
    }
    crate::pipe::sql_host::execute(op, a)
}
