//! C-ABI data shared by aggregate execution and `sift-ffi` (f2 preagg core).

use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::c_int;
use core::ffi::c_void;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgItem {
    pub expr: *mut c_void,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; 256],
}
