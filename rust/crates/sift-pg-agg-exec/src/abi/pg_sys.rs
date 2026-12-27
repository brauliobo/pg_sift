//! PostgreSQL server & `agg_exec_pg_pwt.c` `extern "C"` declarations.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

pub use crate::pg::externs::{
    BufFileClose, MemoryContextAllocExtended, MemoryContextMemAllocated, MemoryContextReset,
    bms_is_member, get_func_name, get_hash_memory_limit, index_close, table_close, work_mem,
};
pub use sift_pg_base::abi::externs::MemoryContextDelete;

pub use sift_pg_base::pg::server::{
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
    pub fn sift_pwt_try_call(
        f: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pwt_fast(op: u32, a0: u64, a1: u64, a2: u64) -> u64;
    pub fn sift_pwt_pg_op(op: u32, a: *const u64, r: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pwt_plan_op(
        op: u32,
        a: *const u64,
        r: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub static MyProc: *mut c_void;
    pub static MyLatch: *mut c_void;
    pub static parallel_setup_cost: f64;
    pub static parallel_tuple_cost: f64;
    pub static debug_parallel_query: c_int;
    pub static cpu_tuple_cost: f64;
    pub static cpu_operator_cost: f64;
    pub static TTSOpsVirtual: c_void;
    pub static TTSOpsMinimalTuple: c_void;

    /* ---- Sift exported globals ---- */
    pub static sift_parallel_scan: bool;
    pub static sift_agg_par_min_rows: c_int;
    #[cfg(feature = "testing")]
    pub static sift_test_phase_gate: c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_exec_dict_stats: crate::abi::par::CSiftExecDictStats;

    pub fn repalloc(p: *mut c_void, sz: usize) -> *mut c_void;
    pub fn repalloc_huge(p: *mut c_void, sz: usize) -> *mut c_void;
    pub fn GetMemoryChunkSpace(p: *mut c_void) -> usize;
    pub fn pstrdup(s: *const c_char) -> *mut c_char;
    pub fn quote_identifier(s: *const c_char) -> *const c_char;
    pub fn float_overflow_error() -> !;
    pub fn BarrierArriveAndWait(b: *mut c_void, ev: u32) -> bool;
    pub fn SharedFileSetInit(sfs: *mut c_void, seg: *mut c_void);
    pub fn SharedFileSetAttach(sfs: *mut c_void, seg: *mut c_void);
    pub fn SharedFileSetDeleteAll(sfs: *mut c_void);
    pub fn BufFileCreateFileSet(fs: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn BufFileOpenFileSet(
        fs: *mut c_void,
        name: *const c_char,
        mode: c_int,
        missing_ok: bool,
    ) -> *mut c_void;
    pub fn BufFileRead(bf: *mut c_void, ptr: *mut c_void, sz: usize) -> usize;
    pub fn WaitLatch(latch: *mut c_void, wake: c_int, timeout: i64, ev: u32) -> c_int;
    pub fn ResetLatch(latch: *mut c_void);
    pub fn dsm_find_mapping(h: u32) -> *mut c_void;
    pub fn EnterParallelMode();
    pub fn ExitParallelMode();
    pub fn CreateParallelContext(lib: *const c_char, func: *const c_char, nw: c_int)
    -> *mut c_void;
    pub fn ReinitializeParallelWorkers(pcxt: *mut c_void, nw: c_int);
    pub fn InitializeParallelDSM(pcxt: *mut c_void);
    pub fn LaunchParallelWorkers(pcxt: *mut c_void);
    pub fn WaitForParallelWorkersToAttach(pcxt: *mut c_void);
    pub fn WaitForParallelWorkersToFinish(pcxt: *mut c_void);
    pub fn DestroyParallelContext(pcxt: *mut c_void);
    pub fn shm_toc_allocate(toc: *mut c_void, sz: usize) -> *mut c_void;
    pub fn shm_toc_insert(toc: *mut c_void, key: u64, addr: *mut c_void);
    pub fn shm_toc_lookup(toc: *mut c_void, key: u64, no_err: bool) -> *mut c_void;
    pub fn EstimateSnapshotSpace(snap: *mut c_void) -> usize;
    pub fn SerializeSnapshot(snap: *mut c_void, dst: *mut c_char);
    pub fn RestoreSnapshot(src: *mut c_char) -> *mut c_void;
    pub fn RegisterSnapshot(snap: *mut c_void) -> *mut c_void;
    pub fn InstrStartParallelQuery();
    pub fn nodeToString(n: *const c_void) -> *mut c_char;
    pub fn stringToNode(s: *const c_char) -> *mut c_void;
    pub fn getBaseType(typid: u32) -> u32;
    pub fn get_typavgwidth(typid: u32, typmod: i32) -> i32;
    pub fn get_attavgwidth(relid: u32, attno: i16) -> i32;
    pub fn get_attname(relid: u32, attno: i16, missing_ok: bool) -> *mut c_char;
    pub fn datumCopy(val: u64, byval: bool, len: c_int) -> u64;
    pub fn datumGetSize(val: u64, byval: bool, len: c_int) -> usize;
    pub fn datumEstimateSpace(val: u64, isnull: bool, byval: bool, len: c_int) -> usize;
    pub fn datumSerialize(val: u64, isnull: bool, byval: bool, len: c_int, start: *mut *mut c_char);
    pub fn datumRestore(start: *mut *mut c_char, isnull: *mut bool) -> u64;
    pub fn FunctionCall1Coll(finfo: *mut c_void, coll: u32, a: u64) -> u64;
    pub fn FunctionCall2Coll(finfo: *mut c_void, coll: u32, a: u64, b: u64) -> u64;
    pub fn DirectFunctionCall1Coll(
        func: unsafe extern "C" fn(*mut sift_abi::HostCallInfo) -> u64,
        coll: u32,
        a: u64,
    ) -> u64;
    pub fn DirectFunctionCall2Coll(
        func: unsafe extern "C" fn(*mut sift_abi::HostCallInfo) -> u64,
        coll: u32,
        a: u64,
        b: u64,
    ) -> u64;
    pub fn int64_to_numeric(v: i64) -> *mut c_void;
    pub fn int8_numeric(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_scale(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_mul(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_lt(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_abs(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_int8(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_div(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_round(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_sqrt(fcinfo: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_is_nan(num: *mut c_void) -> bool;
    pub fn numeric_is_inf(num: *mut c_void) -> bool;
    pub fn varstr_cmp(
        a: *const c_char,
        alen: c_int,
        b: *const c_char,
        blen: c_int,
        coll: u32,
    ) -> c_int;
    pub fn TupleDescInitEntryCollation(td: *mut c_void, attno: i16, coll: u32);
    pub fn ExecStoreMinimalTuple(mt: *mut c_void, sl: *mut c_void, free: bool) -> *mut c_void;
    pub fn get_opcode(opno: u32) -> u32;
    pub fn get_opname(opno: u32) -> *mut c_char;
    pub fn get_equality_op_for_ordering_op(opno: u32, rev: *mut bool) -> u32;
    fn get_ordering_op_properties(opno: u32, of: *mut u32, oi: *mut u32, strat: *mut c_int)
    -> bool;
    pub fn lcons(datum: *mut c_void, list: *mut c_void) -> *mut c_void;
    pub fn list_copy_tail(l: *const c_void, nskip: c_int) -> *mut c_void;
    pub fn exprTypmod(expr: *const c_void) -> i32;
    pub fn makeBoolConst(val: bool, isnull: bool) -> *mut c_void;
    pub fn makeString(s: *mut c_char) -> *mut c_void;
    pub fn is_parallel_safe(root: *mut c_void, node: *mut c_void) -> bool;
    pub fn get_sortgroupclause_tle(sgc: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub fn get_sortgroupref_clause_noerr(sref: u32, clauses: *mut c_void) -> *mut c_void;
    pub fn get_sortgrouplist_exprs(clauses: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub fn make_pathkeys_for_sortclauses(
        root: *mut c_void,
        clauses: *mut c_void,
        tlist: *mut c_void,
    ) -> *mut c_void;
    pub fn create_projection_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
    ) -> *mut c_void;
    pub fn create_gather_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        req_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub fn create_gather_merge_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        pathkeys: *mut c_void,
        req_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub fn ExecInitExpr(node: *mut c_void, parent: *mut c_void) -> *mut c_void;
    pub fn ExecShutdownNode(node: *mut c_void);
    pub fn ExplainPropertyUInteger(
        qlabel: *const c_char,
        unit: *const c_char,
        value: u64,
        es: *mut c_void,
    );

}

unsafe extern "C" {
    pub static proc_exit_inprogress: bool;
    pub static sift_gpu_cache_mb: c_int;
    pub static sift_gpu_device: *const c_char;
    pub static sift_gpu_mode: c_int;
}

pub(crate) unsafe fn ordering_op_properties(
    opno: u32,
) -> Result<Option<(u32, u32, c_int)>, sift_host::SiftError> {
    let mut family = 0;
    let mut input = 0;
    // PG 17 writes an int16, PG 18+ a CompareType. Both write the low bytes on little-endian hosts.
    let mut strategy: c_int = 0;
    // SAFETY: all three outputs are live and aligned for either server ABI.
    let found = unsafe {
        super::pg_leaves::c_try(|| {
            get_ordering_op_properties(opno, &raw mut family, &raw mut input, &raw mut strategy)
        })?
    };
    Ok(found.then_some((family, input, strategy)))
}
