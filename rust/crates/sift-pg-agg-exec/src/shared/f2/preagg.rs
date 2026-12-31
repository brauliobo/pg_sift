use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::c_int;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgItem {
    pub expr: *mut sift_pg_base::sys::pg::Expr,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; 256],
}
sift_pg_base::from_zeros!(CSiftAggPgItem);
