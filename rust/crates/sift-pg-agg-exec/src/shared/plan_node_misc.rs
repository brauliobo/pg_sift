//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node misc).

use core::ffi::c_void;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CSiftAggExec {
    pub ps: *mut c_void,
    pub qual: *mut c_void,
    pub qual_uncast: *mut c_void,
    pub item: *mut *mut c_void,
    pub heap_qual: *mut c_void,
    pub joined: *mut *mut c_void,
    pub map_joined: *mut *mut c_void,
    pub map_resid: *mut *mut c_void,
}
