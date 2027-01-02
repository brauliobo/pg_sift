pub use crate::ast_pg::rank::{
    apply_cmp as sift_apc_rank_apply_cmp, detoast as sift_apc_rank_detoast, exec_child as sift_apc_rank_exec_child,
    slot_getattr as sift_apc_rank_slot_getattr, toast_raw_size as sift_apc_rank_toast_raw_size,
};
pub use crate::hooks::{
    mcxt_delete as sift_apc_bsort_ctx_delete, mcxt_pfree as sift_apc_bsort_pfree, mcxt_pfree as sift_apc_rank_pfree,
    mcxt_reset as sift_apc_rank_cxt_reset, ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes,
};
use core::ffi::{c_int, c_void};
use sift_abi::handles::BsTupleCtx;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_pg_agg_abi::externs::{
    sift_tgv_bsort_put_slot_extract, sift_tgv_clear_slot as sift_apc_bsort_clear_slot,
    sift_tgv_clear_slot as sift_apc_rank_clear_slot, sift_tgv_store_min_tuple as sift_apc_bsort_store_slot,
    sift_tgv_store_min_tuple as sift_apc_rank_store_tuple,
};
pub use sift_pg_agg_exec::shared::externs::sift_apc_rank_cxt_new;
unsafe extern "C" {
    pub fn sift_apc_bsort_tuple_free(tuple_ctx: *mut BsTupleCtx);
    pub fn sift_apc_bsort_par_run(
        nt: c_int,
        worker: unsafe extern "C" fn(c_int, *mut c_void),
        stop: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_rstat_skip();
}
sift_pg_base::pg_status! {
    pub fn sift_apc_bsort_ctx_new(
        parent: *mut sift_abi::HostMemCtx,
        cx_out: *mut *mut sift_abi::HostMemCtx,
        run_rows_out: *mut u32,
    );
    pub fn sift_bsort_tuple_init(
        cx: *mut sift_abi::HostMemCtx,
        desc: *mut sift_abi::PgTupleDesc,
        nkeys: c_int,
        attnos: *const i16,
        sortops: *const u32,
        collations: *const u32,
        nulls_first: *const bool,
        tuple_ctx_out: *mut *mut BsTupleCtx,
        key: *mut sift_pg_agg_exec::shared::plan::order_bsort::BsFirstKey,
    );
}

#[inline]
pub(super) fn phase_visit(which: u32) {
    // SAFETY: sift_ord_phase_visit bounds-checks `which` and updates a backend counter without raising.
    unsafe { ord_phase_visit(which) };
}

#[inline]
pub(super) fn work_mem_bytes() -> usize {
    ord_work_mem_bytes()
}
