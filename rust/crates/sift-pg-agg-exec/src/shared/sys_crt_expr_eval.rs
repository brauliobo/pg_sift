//! C-ABI data shared by aggregate execution and `sift-ffi` (sys crt expr eval).

use crate::shared::f2_two_core::CSiftAggPgIn;
use crate::shared::plan_expr_coalesce::CSiftValCache;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_col_am::expr_eval::VEC_LEN;

pub const MAX_COLS: usize = 256;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCoalesceArg {
    pub is_const: bool,
    pub constisnull: bool,
    pub in_idx: c_int,
    pub constval: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCoalescePlan {
    pub active: bool,
    pub all_simple: bool,
    pub nargs: c_int,
    pub arg: [CSiftCoalesceArg; MAX_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStep {
    pub us: i64,
    pub zone: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgExpr {
    pub cx: *mut c_void,
    pub result_cx: *mut sift_abi::HostMemCtx,
    pub restype: u32,
    pub res_of: u32,
    pub res_native: bool,
    pub eval_typlen: i16,
    pub eval_byval: bool,
    pub res_typlen: i16,
    pub res_typbyval: bool,
    pub state: *mut c_void,
    pub econtext: *mut sift_abi::PgExprContext,
    pub slot: *mut c_void,
    pub nin: c_int,
    pub inputs: [CSiftAggPgIn; MAX_COLS],
    pub step: CSiftAggStep,
    pub val_cache: *mut CSiftValCache,
    pub coal: CSiftCoalescePlan,
    pub vals: [usize; VEC_LEN],
    pub isnull: [bool; VEC_LEN],
}
