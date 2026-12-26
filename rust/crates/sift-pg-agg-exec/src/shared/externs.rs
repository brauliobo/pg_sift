//! C-ABI data shared by aggregate execution and `sift-ffi` (externs).

#[cfg(feature = "host-pg")]
use crate::shared::pg_host::CTgvIo;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::SiftErrBuf;
#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::crt::host_cb::sift_agg_pg_host_op;
use sift_pg_core::sys::simd::col_kern::SiftColKernels;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    pub fn bms_copy(a: *const c_void) -> *mut c_void;
    pub fn bms_del_member(a: *mut c_void, x: c_int) -> *mut c_void;
    pub fn sift_ile_pg_op(
        op: u32,
        inp: *const u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_tgv_order_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tgv_vx_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tgv_gpu_built() -> bool;
    pub fn sift_tgv_gpu_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tgv_two_state_tail(st: *mut c_void) -> *mut c_void;
    pub fn sift_tgv_two_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
}

unsafe extern "C" {
    pub static sift_colk: *const SiftColKernels;
}

#[cfg(feature = "host-pg")]
pub use sift_pg_bm25::pg_a::host_ranges::BufFileCreateTemp;

#[cfg(feature = "host-pg")]
pub use sift_pg_bm25::pg_b::pg_syms::{
    ExecEndNode, InitMaterializedSRF, add_column_to_pathtarget, create_empty_pathtarget,
    get_atttypetypmodcoll, get_opfamily_proc, lappend_oid, makeTargetEntry,
    set_pathtarget_cost_width, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot,
    tuplesort_performsort, tuplesort_puttupleslot, tuplestore_begin_heap, tuplestore_end,
    tuplestore_puttupleslot,
};
