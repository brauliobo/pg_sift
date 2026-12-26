//! PostgreSQL server & `agg_exec_pg_pwt.c` `extern "C"` declarations.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) use crate::abi::externs::MemoryContextDelete;
pub(crate) use crate::pg::externs::{
    BufFileClose, MemoryContextAllocExtended, MemoryContextMemAllocated, MemoryContextReset,
    get_func_name, get_hash_memory_limit, index_close, table_close, work_mem,
};

pub(crate) use sift_pg_base::pg::server::{
    AllocSetContextCreateInternal, BufFileReadExact, BufFileSeek, BufFileWrite, ChangeVarNodes,
    CreateExprContext, CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, ExplainPropertyBool,
    ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, FileSetDeleteAll,
    FileSetInit, FreeExprContext, MakeSingleTupleTableSlot, MemoryContextAlloc,
    MemoryContextAllocAligned, MemoryContextAllocZero, TupleDescInitEntry, add_path,
    bms_add_member, contain_subplans, contain_volatile_functions, copyObjectImpl,
    cstring_to_text_with_len, equal, estimate_num_groups, exprCollation, exprType, fmgr_info,
    get_commutator, get_func_namespace, get_sortgroupclause_expr, get_typlenbyval, index_open,
    lappend, lappend_int, list_concat, list_concat_copy, list_copy, list_copy_head, list_member,
    makeConst, makeFuncExpr, pull_var_clause, relation_open, shm_mq_attach, shm_mq_create,
    shm_mq_receive, shm_mq_send, shm_mq_set_receiver, shm_mq_set_sender, table_open,
    table_slot_create,
};

unsafe extern "C" {
    pub(crate) fn sift_pwt_try_call(
        f: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pwt_fast(op: u32, a0: u64, a1: u64, a2: u64) -> u64;
    pub(crate) fn sift_pwt_pg_op(
        op: u32,
        a: *const u64,
        r: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pwt_plan_op(
        op: u32,
        a: *const u64,
        r: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) static MyProc: *mut c_void;
    pub(crate) static MyLatch: *mut c_void;
    pub(crate) static parallel_setup_cost: f64;
    pub(crate) static parallel_tuple_cost: f64;
    pub(crate) static debug_parallel_query: c_int;
    pub(crate) static cpu_tuple_cost: f64;
    pub(crate) static cpu_operator_cost: f64;
    pub(crate) static TTSOpsVirtual: c_void;
    pub(crate) static TTSOpsMinimalTuple: c_void;

    /* ---- Sift exported globals ---- */
    pub(crate) static sift_parallel_scan: bool;
    pub(crate) static sift_agg_par_min_rows: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static sift_test_phase_gate: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_exec_dict_stats: crate::agg::exec::abi::par::CSiftExecDictStats;

    pub(crate) fn repalloc(p: *mut c_void, sz: usize) -> *mut c_void;
    pub(crate) fn repalloc_huge(p: *mut c_void, sz: usize) -> *mut c_void;
    pub(crate) fn GetMemoryChunkSpace(p: *mut c_void) -> usize;
    pub(crate) fn pstrdup(s: *const c_char) -> *mut c_char;
    pub(crate) fn quote_identifier(s: *const c_char) -> *const c_char;
    pub(crate) fn float_overflow_error() -> !;
    pub(crate) fn BarrierArriveAndWait(b: *mut c_void, ev: u32) -> bool;
    pub(crate) fn SharedFileSetInit(sfs: *mut c_void, seg: *mut c_void);
    pub(crate) fn SharedFileSetAttach(sfs: *mut c_void, seg: *mut c_void);
    pub(crate) fn SharedFileSetDeleteAll(sfs: *mut c_void);
    pub(crate) fn BufFileCreateFileSet(fs: *mut c_void, name: *const c_char) -> *mut c_void;
    pub(crate) fn BufFileOpenFileSet(
        fs: *mut c_void,
        name: *const c_char,
        mode: c_int,
        missing_ok: bool,
    ) -> *mut c_void;
    pub(crate) fn BufFileRead(bf: *mut c_void, ptr: *mut c_void, sz: usize) -> usize;
    pub(crate) fn WaitLatch(latch: *mut c_void, wake: c_int, timeout: i64, ev: u32) -> c_int;
    pub(crate) fn ResetLatch(latch: *mut c_void);
    pub(crate) fn dsm_find_mapping(h: u32) -> *mut c_void;
    pub(crate) fn EnterParallelMode();
    pub(crate) fn ExitParallelMode();
    pub(crate) fn CreateParallelContext(
        lib: *const c_char,
        func: *const c_char,
        nw: c_int,
    ) -> *mut c_void;
    pub(crate) fn ReinitializeParallelWorkers(pcxt: *mut c_void, nw: c_int);
    pub(crate) fn InitializeParallelDSM(pcxt: *mut c_void);
    pub(crate) fn LaunchParallelWorkers(pcxt: *mut c_void);
    pub(crate) fn WaitForParallelWorkersToAttach(pcxt: *mut c_void);
    pub(crate) fn WaitForParallelWorkersToFinish(pcxt: *mut c_void);
    pub(crate) fn DestroyParallelContext(pcxt: *mut c_void);
    pub(crate) fn shm_toc_allocate(toc: *mut c_void, sz: usize) -> *mut c_void;
    pub(crate) fn shm_toc_insert(toc: *mut c_void, key: u64, addr: *mut c_void);
    pub(crate) fn shm_toc_lookup(toc: *mut c_void, key: u64, no_err: bool) -> *mut c_void;
    pub(crate) fn EstimateSnapshotSpace(snap: *mut c_void) -> usize;
    pub(crate) fn SerializeSnapshot(snap: *mut c_void, dst: *mut c_char);
    pub(crate) fn RestoreSnapshot(src: *mut c_char) -> *mut c_void;
    pub(crate) fn RegisterSnapshot(snap: *mut c_void) -> *mut c_void;
    pub(crate) fn InstrStartParallelQuery();
    pub(crate) fn nodeToString(n: *const c_void) -> *mut c_char;
    pub(crate) fn stringToNode(s: *const c_char) -> *mut c_void;
    pub(crate) fn getBaseType(typid: u32) -> u32;
    pub(crate) fn get_typavgwidth(typid: u32, typmod: i32) -> i32;
    pub(crate) fn get_attavgwidth(relid: u32, attno: i16) -> i32;
    pub(crate) fn get_attname(relid: u32, attno: i16, missing_ok: bool) -> *mut c_char;
    pub(crate) fn datumCopy(val: u64, byval: bool, len: c_int) -> u64;
    pub(crate) fn datumGetSize(val: u64, byval: bool, len: c_int) -> usize;
    pub(crate) fn datumEstimateSpace(val: u64, isnull: bool, byval: bool, len: c_int) -> usize;
    pub(crate) fn datumSerialize(
        val: u64,
        isnull: bool,
        byval: bool,
        len: c_int,
        start: *mut *mut c_char,
    );
    pub(crate) fn datumRestore(start: *mut *mut c_char, isnull: *mut bool) -> u64;
    pub(crate) fn FunctionCall1Coll(finfo: *mut c_void, coll: u32, a: u64) -> u64;
    pub(crate) fn FunctionCall2Coll(finfo: *mut c_void, coll: u32, a: u64, b: u64) -> u64;
    pub(crate) fn DirectFunctionCall1Coll(
        func: unsafe extern "C" fn(*mut c_void) -> u64,
        coll: u32,
        a: u64,
    ) -> u64;
    pub(crate) fn DirectFunctionCall2Coll(
        func: unsafe extern "C" fn(*mut c_void) -> u64,
        coll: u32,
        a: u64,
        b: u64,
    ) -> u64;
    pub(crate) fn int64_to_numeric(v: i64) -> *mut c_void;
    pub(crate) fn int8_numeric(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_scale(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_mul(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_lt(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_abs(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_int8(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_div(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_round(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_sqrt(fcinfo: *mut c_void) -> u64;
    pub(crate) fn numeric_is_nan(num: *mut c_void) -> bool;
    pub(crate) fn numeric_is_inf(num: *mut c_void) -> bool;
    pub(crate) fn varstr_cmp(
        a: *const c_char,
        alen: c_int,
        b: *const c_char,
        blen: c_int,
        coll: u32,
    ) -> c_int;
    pub(crate) fn TupleDescInitEntryCollation(td: *mut c_void, attno: i16, coll: u32);
    pub(crate) fn ExecStoreMinimalTuple(
        mt: *mut c_void,
        sl: *mut c_void,
        free: bool,
    ) -> *mut c_void;
    pub(crate) fn get_opcode(opno: u32) -> u32;
    pub(crate) fn get_opname(opno: u32) -> *mut c_char;
    pub(crate) fn get_equality_op_for_ordering_op(opno: u32, rev: *mut bool) -> u32;
    pub(crate) fn get_ordering_op_properties(
        opno: u32,
        of: *mut u32,
        oi: *mut u32,
        strat: *mut i16,
    ) -> bool;
    pub(crate) fn lcons(datum: *mut c_void, list: *mut c_void) -> *mut c_void;
    pub(crate) fn list_copy_tail(l: *const c_void, nskip: c_int) -> *mut c_void;
    pub(crate) fn exprTypmod(expr: *const c_void) -> i32;
    pub(crate) fn makeBoolConst(val: bool, isnull: bool) -> *mut c_void;
    pub(crate) fn makeString(s: *mut c_char) -> *mut c_void;
    pub(crate) fn is_parallel_safe(root: *mut c_void, node: *mut c_void) -> bool;
    pub(crate) fn get_sortgroupclause_tle(sgc: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub(crate) fn get_sortgroupref_clause_noerr(sref: u32, clauses: *mut c_void) -> *mut c_void;
    pub(crate) fn get_sortgrouplist_exprs(clauses: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub(crate) fn make_pathkeys_for_sortclauses(
        root: *mut c_void,
        clauses: *mut c_void,
        tlist: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn create_projection_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn create_gather_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        req_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub(crate) fn create_gather_merge_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        pathkeys: *mut c_void,
        req_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub(crate) fn ExecInitExpr(node: *mut c_void, parent: *mut c_void) -> *mut c_void;
    pub(crate) fn ExecShutdownNode(node: *mut c_void);
    pub(crate) fn ExplainPropertyUInteger(
        qlabel: *const c_char,
        unit: *const c_char,
        value: u64,
        es: *mut c_void,
    );

}

unsafe extern "C" {
    pub(crate) static proc_exit_inprogress: bool;
    pub(crate) static sift_gpu_cache_mb: c_int;
    pub(crate) static sift_gpu_device: *const c_char;
    pub(crate) static sift_gpu_mode: c_int;
}
