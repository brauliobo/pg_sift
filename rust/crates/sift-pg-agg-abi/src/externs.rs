use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub fn BufFileTell(file: *mut sift_abi::HostBufFile, fileno: *mut core::ffi::c_int, offset: *mut i64);
    pub fn index_endscan(scan: *mut sift_abi::HostIndexScan);
    pub fn sift_scope_am_pairs(index: *mut HostRel) -> *const core::ffi::c_char;
    pub fn sift_tgv_bsort_tuple_sort(
        tuple_ctx: *mut c_void,
        arena: *const u8,
        entries: *mut c_void,
        nrows: u64,
        key: *const c_void,
        run_comparisons_io: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
/// # Safety
/// `slot` must be a live minimal-tuple `TupleTableSlot` and `row` a live `MinimalTuple`.
#[inline]
pub unsafe fn sift_tgv_store_min_tuple(slot: *mut sift_abi::HostSlot, row: *const u8) {
    // SAFETY: caller upholds `slot` and `row` validity.
    unsafe { sift_pg_base::sys::pg::ExecStoreMinimalTuple(row.cast_mut().cast(), slot.cast(), false) };
}

/// # Safety
/// `slot` must be a live `TupleTableSlot`.
#[inline]
pub unsafe fn sift_tgv_clear_slot(slot: *mut sift_abi::HostSlot) {
    // SAFETY: every PostgreSQL `TupleTableSlotOps` provides a `clear` callback.
    unsafe {
        let s = slot.cast::<sift_pg_base::sys::pg::TupleTableSlot>();
        if let Some(clear) = (*(*s).tts_ops).clear {
            clear(s);
        }
    }
}

sift_pg_base::pg_status! {
    pub fn sift_tgv_bsort_tuple_cmp(tuple_ctx: *mut sift_abi::handles::BsTupleCtx, a: *const u8, ak0: u64, anull: bool, b: *const u8, bk0: u64, bnull: bool, cmp_out: *mut c_int);
    pub fn sift_tgv_bsort_put_slot_extract(tuple_ctx: *mut sift_abi::handles::BsTupleCtx, cx: *mut sift_abi::HostMemCtx, slot: *mut sift_abi::HostSlot, k0_out: *mut u64, flags_out: *mut u32, mt_out: *mut *mut u8, len_out: *mut u32);
}
pub use sift_pg_agg_exec::abi::externs::{sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_rs_own};
pub use sift_pg_agg_exec::abi::pg_sys::{
    DirectFunctionCall1Coll, ExplainPropertyUInteger, FunctionCall1Coll, FunctionCall2Coll, create_gather_path,
    datum_copy_try, datumEstimateSpace, datumGetSize, datumRestore, datumSerialize, dsm_find_mapping,
    float_overflow_error, get_attname, getBaseType, numeric_int8,
};
pub use sift_pg_agg_exec::common::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
pub use sift_pg_agg_exec::shared::externs::{sift_apc_rank_cxt_new, sift_gpu_pg_cursor};
pub use sift_pg_agg_exec::two::ops_exec::{ExecIndexEvalRuntimeKeys, TupleDescCopyEntry};
pub use sift_pg_base::abi::externs::MemoryContextDelete;
pub use sift_pg_base::pg::externs::{
    BufFileClose, MemoryContextAllocExtended, MemoryContextMemAllocated, MemoryContextReset, index_close,
    sift_rs_owned_drop, table_close, work_mem,
};
pub use sift_pg_base::pg::server::{
    BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileWrite, BuildIndexInfo, CreateExecutorState,
    CreateExprContext, ExecDropSingleTupleTableSlot, ExecEndNode, ExplainPropertyBool, ExplainPropertyFloat,
    ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, FreeExprContext, GetActiveSnapshot,
    InitMaterializedSRF, MemoryContextAllocAligned, PredicateLockRelation, RelationGetNumberOfBlocksInFork,
    aclcheck_error, clauselist_selectivity, compute_parallel_worker, cstring_to_text_with_len, dsa_free,
    dsa_get_address, estimate_num_groups, fmgr_info, fmgr_info_cxt, get_func_namespace, index_open,
    pg_detoast_datum_packed, sift_host_mcxt_register_cb, sift_vis_nblocks, table_open, table_slot_create,
    try_index_open, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort,
    tuplesort_puttupleslot, tuplestore_begin_heap, tuplestore_end, tuplestore_puttupleslot, tuplestore_putvalues,
};
pub use sift_pg_col::pg_prim::sift_cpg_mcxt_current;
