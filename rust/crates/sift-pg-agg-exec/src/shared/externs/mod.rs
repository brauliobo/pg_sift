//! C-ABI data shared by aggregate execution and `sift-ffi` (externs).
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    pub fn bms_copy(a: *const sift_abi::PgBitmapset) -> *mut sift_abi::PgBitmapset;
    pub fn bms_del_member(a: *mut sift_abi::PgBitmapset, x: c_int) -> *mut sift_abi::PgBitmapset;
    pub fn sift_gpu_pg_cursor(es: *const sift_pg_base::sys::pg::EState, eflags: c_int) -> u32;
    pub fn sift_tgv_two_state_tail(st: *mut sift_abi::PgCustomScanState) -> *mut u8;
}
#[cfg(feature = "host-pg")]
sift_pg_base::pg_try_status_fns! {
    pub sift_apc_rank_cxt_new(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char, out: *mut *mut sift_abi::HostMemCtx) => {
        let p = if parent.is_null() { sift_pg_base::pg::externs::CurrentMemoryContext } else { parent };
        *out = crate::host::sift_mem_allocset_create(p, name);
    };
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::{
    BufFileCreateTemp, ExecEndNode, InitMaterializedSRF, add_column_to_pathtarget, create_empty_pathtarget,
    get_opfamily_proc, lappend_oid, makeTargetEntry, set_pathtarget_cost_width, tuplesort_begin_heap, tuplesort_end,
    tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot, tuplestore_begin_heap, tuplestore_end,
    tuplestore_puttupleslot,
};
#[cfg(feature = "host-pg")]
pub mod vector;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_ile_state(
        node: *mut sift_abi::PgNode,
        field: u64,
        arg2: u64,
        arg3: *mut u8,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[cfg(feature = "host-pg")]
mod two;
#[cfg(feature = "host-pg")]
pub(crate) use crate::shared::externs::two::*;
