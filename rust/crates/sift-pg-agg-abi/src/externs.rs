//! C-ABI data shared by the aggregate planner and `sift-ffi` (externs).

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_abi::SiftStatus;
use sift_abi::{HostRel, SiftErrBuf};

unsafe extern "C" {
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub fn BufFileTell(file: *mut c_void, fileno: *mut core::ffi::c_int, offset: *mut i64);
    pub fn pnstrdup(in_str: *const c_char, len: usize) -> *mut c_char;
    pub fn index_endscan(scan: *mut c_void);
    pub fn sift_scope_am_pairs(index: *mut HostRel) -> *const core::ffi::c_char;
    pub fn sift_tgv_store_min_tuple(slot: *mut sift_abi::HostSlot, row: *const u8);
    pub fn sift_tgv_clear_slot(slot: *mut sift_abi::HostSlot);
    pub fn sift_tgv_bsort_tuple_cmp(
        tuple_ctx: *mut c_void,
        a: *const u8,
        ak0: u64,
        anull: bool,
        b: *const u8,
        bk0: u64,
        bnull: bool,
        cmp_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_tgv_bsort_put_slot_extract(
        tuple_ctx: *mut c_void,
        cx: *mut c_void,
        slot: *mut sift_abi::HostSlot,
        k0_out: *mut u64,
        flags_out: *mut u32,
        mt_out: *mut *mut u8,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

}

pub use sift_pg_base::pg::externs::{
    BufFileClose, MemoryContextAllocExtended, MemoryContextMemAllocated, MemoryContextReset,
    get_func_name, get_hash_memory_limit, index_close, sift_rs_owned_drop, table_close,
};

pub use sift_pg_base::pg::server::{
    AllocSetContextCreateInternal, BufFileReadExact, BufFileSeek, BufFileWrite, CreateExprContext,
    CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, ExplainPropertyBool,
    ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, FreeExprContext,
    MemoryContextAllocAligned, TupleDescInitEntry, cstring_to_text_with_len, estimate_num_groups,
    fmgr_info, get_func_namespace, index_open, table_open, table_slot_create,
};

pub use sift_pg_base::abi::externs::MemoryContextDelete;

pub use sift_pg_bm25::pg_b::pg_syms::{
    BuildIndexInfo, CreateExecutorState, ExecEndNode, ExplainPropertyFloat, GetActiveSnapshot,
    GetDefaultOpClass, InitMaterializedSRF, PredicateLockRelation, RelationGetNumberOfBlocksInFork,
    aclcheck_error, check_enable_rls, clauselist_selectivity, compute_parallel_worker,
    fmgr_info_cxt, pg_detoast_datum_packed, try_index_open, tuplesort_begin_heap, tuplesort_end,
    tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot, tuplestore_begin_heap,
    tuplestore_end, tuplestore_puttupleslot, tuplestore_putvalues,
};

pub use sift_pg_bm25::pg_a::host_a::sift_vis_nblocks;

pub use sift_pg_bm25::pg_a::host::ranges::BufFileCreateTemp;

pub use sift_pg_agg_exec::abi::state::sift_agg_state_tail;

pub use sift_pg_agg_exec::abi::pg_sys::{
    DirectFunctionCall1Coll, ExecInitExpr, ExecStoreMinimalTuple, ExplainPropertyUInteger,
    FunctionCall1Coll, FunctionCall2Coll, GetMemoryChunkSpace, TupleDescInitEntryCollation,
    create_gather_path, datumCopy, datumEstimateSpace, datumGetSize, datumRestore, datumSerialize,
    dsm_find_mapping, float_overflow_error, get_attname, getBaseType, numeric_int8, pstrdup,
    sift_pwt_try_call,
};

pub use sift_pg_base::pg::externs::work_mem;

pub use sift_pg_agg_exec::abi::externs::{
    sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_rs_own,
};

pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};

pub use sift_pg_agg_exec::common::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};

pub use sift_pg_table::types::sift_host_mcxt_register_cb;

pub use sift_pg_agg_exec::two::ops::{
    ExecStoreAllNullTuple, func_parallel, get_collation_isdeterministic,
};

pub use sift_pg_agg_exec::two::ops_exec::{
    ExecGetResultType, ExecIndexEvalRuntimeKeys, TupleDescCopyEntry,
};

pub use sift_pg_table::f2::leaf_fast::ActiveSnapshotSet;

pub use sift_pg_table::lock::ovf_hash::{dsa_free, dsa_get_address};

pub use sift_pg_agg_exec::shared::externs::{
    sift_apc_rank_cxt_new, sift_gpu_pg_cursor, vector_leaf,
};

unsafe extern "C" {
    pub fn sift_row_arithmetic(
        ctx: *mut c_void,
        code: u32,
        x: usize,
        y: usize,
        result: *mut usize,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_int4(
        ctx: *mut c_void,
        value: i32,
        result: *mut usize,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_int8(
        ctx: *mut c_void,
        value: i64,
        result: *mut usize,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_parse(
        ctx: *mut c_void,
        str: *const c_char,
        result: *mut usize,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_numeric(
        str: *const c_char,
        result: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_numeric_cmp(
        x: usize,
        y: usize,
        result: *mut c_int,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_string_cmp(
        x: *const u8,
        nx: c_int,
        y: *const u8,
        ny: c_int,
        coll: u32,
        result: *mut c_int,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_like(
        ctx: *mut c_void,
        data: *const u8,
        length: u32,
        pattern: *mut c_void,
        coll: u32,
        icase: bool,
        hit: *mut bool,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_regex(
        ctx: *mut c_void,
        data: *const u8,
        length: u32,
        pattern: *mut c_void,
        coll: u32,
        flags: c_int,
        cached: *mut *mut c_void,
        hit: *mut bool,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_json(
        ctx: *mut c_void,
        doc: usize,
        key: *const u8,
        length: u32,
        data: *mut *const u8,
        size: *mut u32,
        isnull: *mut bool,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_row_case(
        ctx: *mut c_void,
        data: *const u8,
        length: u32,
        coll: u32,
        upper: bool,
        result: *mut *const u8,
        size: *mut u32,
        failure: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
