pub use crate::hooks::{
    mcxt_delete as sift_apc_bsort_ctx_delete, mcxt_delete as sift_apc_rank_cxt_delete,
    mcxt_pfree as sift_apc_bsort_pfree, mcxt_pfree as sift_apc_rank_pfree, mcxt_reset as sift_apc_rank_cxt_reset,
    ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes,
};
use core::ffi::{c_int, c_void};
use sift_abi::handles::BsTupleCtx;
use sift_abi::{HostSlot, SiftErrBuf, SiftStatus};
pub use sift_pg_agg_abi::externs::{
    sift_tgv_bsort_put_slot_extract, sift_tgv_clear_slot as sift_apc_bsort_clear_slot,
    sift_tgv_clear_slot as sift_apc_rank_clear_slot, sift_tgv_store_min_tuple as sift_apc_bsort_store_slot,
    sift_tgv_store_min_tuple as sift_apc_rank_store_tuple,
};
pub use sift_pg_agg_exec::shared::externs::sift_apc_rank_cxt_new;
pub use sift_pg_base::pg::externs::sift_pg_minimal_slot;
use sift_pg_sys::pg::{PlanState, SortSupportData};
unsafe extern "C" {
    pub fn sift_apc_bsort_tuple_free(tuple_ctx: *mut BsTupleCtx);
    pub fn sift_apc_bsort_par_run(
        nt: c_int,
        worker: unsafe extern "C" fn(c_int, *mut c_void),
        stop: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_slot_drop(slot: *mut HostSlot);
    pub fn sift_apc_rank_rstat_skip();
}
sift_pg_base::pg_status! {
    pub fn sift_apc_bsort_ctx_new(
        parent: *mut sift_abi::HostMemCtx,
        cx_out: *mut *mut sift_abi::HostMemCtx,
        run_rows_out: *mut u32,
    );
    pub fn sift_apc_rank_apply_cmp(ssup: *mut SortSupportData, da: usize, db: usize, cmp_out: *mut c_int);
    pub fn sift_apc_rank_detoast(cxt: *mut sift_abi::HostMemCtx, d: usize, out: *mut usize);
    pub fn sift_apc_rank_toast_raw_size(d: usize, out: *mut usize);
    pub fn sift_apc_rank_slot_getattr(
        slot: *mut HostSlot,
        tup: *mut u8,
        att: i16,
        val_out: *mut usize,
        null_out: *mut bool,
    );
    pub fn sift_apc_rank_exec_child(
        child: *mut PlanState,
        maxatt: i16,
        tupcxt: *mut sift_abi::HostMemCtx,
        ts: *mut sift_abi::handles::SiftBlockSort,
        nkeys: c_int,
        atts: *const i16,
        tup_out: *mut *mut u8,
        tup_len_out: *mut u32,
        vals_out: *mut usize,
        nulls_out: *mut bool,
        got_row_out: *mut bool,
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
    // SAFETY: reads PostgreSQL's work_mem GUC on the backend thread without raising.
    unsafe { ord_work_mem_bytes() }
}
