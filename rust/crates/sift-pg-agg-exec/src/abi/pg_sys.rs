pub use crate::pg::externs::{
    BufFileClose, MemoryContextAllocExtended, MemoryContextMemAllocated, MemoryContextReset,
    bms_is_member, get_func_name, get_hash_memory_limit, index_close, table_close, work_mem,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{
    Aggref, ArrayType, CaseExpr, Const, CustomPath, ExprState, FmgrInfo, FuncExpr,
    IndexFetchTableData, IndexPath, IndexRuntimeKeyInfo, LimitPath, MinimalTupleData, NullTest,
    OpExpr, ParallelContext, Param, ParamListInfoData, Path, PwtScopeUsage, Query, RestrictInfo,
    ScalarArrayOpExpr, ScanKeyData, SiftAggRelSource, SiftParMemBudget, SiftRsScanState,
    SortGroupClause, String, TargetEntry, Var, WindowClause, WindowFunc, WindowFuncRunCondition,
};
use sift_abi::{
    HostCallInfo, HostPlannerInfo, HostSlot, HostSnap, PgList, PgNode, SiftErrBuf, SiftStatus,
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
pub use sift_pg_base::pg::server::{GetMemoryChunkSpace, WaitForParallelWorkersToAttach};
unsafe extern "C" {
    #[link_name = "sift_pg_try_call"]
    pub fn sift_pwt_try_call(
        f: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub static MyProc: *mut sift_abi::handles::PgProc;
    pub static MyLatch: *mut c_void;
    pub static parallel_setup_cost: f64;
    pub static parallel_tuple_cost: f64;
    pub static debug_parallel_query: c_int;
    pub static cpu_tuple_cost: f64;
    pub static cpu_operator_cost: f64;
    pub static TTSOpsVirtual: sift_abi::handles::TupleTableSlotOps;
    pub static TTSOpsMinimalTuple: sift_abi::handles::TupleTableSlotOps;
    /* ---- Sift exported globals ---- */
    pub static sift_parallel_scan: bool;
    pub static sift_agg_par_min_rows: c_int;
    #[cfg(feature = "testing")]
    pub static sift_test_phase_gate: c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_exec_dict_stats: crate::abi::par::CSiftExecDictStats;
    pub fn DirectFunctionCall1Coll(
        func: unsafe extern "C" fn(*mut HostCallInfo) -> u64,
        coll: u32,
        a: u64,
    ) -> u64;
    pub fn DirectFunctionCall2Coll(
        func: unsafe extern "C" fn(*mut HostCallInfo) -> u64,
        coll: u32,
        a: u64,
        b: u64,
    ) -> u64;
}
sift_pg_base::pg_extern! {
    pub fn sift_fast_parent(ctx: *mut sift_abi::HostMemCtx) -> u64;
    pub fn sift_fast_owner(chunk: *mut c_void) -> u64;
    pub fn sift_fast_lock_init(lock: *mut u8) -> u64;
    pub fn sift_fast_lock_acquire(lock: *mut u8) -> u64;
    pub fn sift_fast_lock_release(lock: *mut u8) -> u64;
    pub fn sift_fast_barrier() -> u64;
    pub fn sift_fast_phase(index: u64) -> u64;
    pub fn sift_fast_clear(slot: *mut sift_abi::HostSlot) -> u64;
    pub fn sift_fast_store(slot: *mut HostSlot) -> u64;
    #[link_name = "sift_pg_list_length"]
    pub fn sift_fast_length(list: *mut sift_abi::PgList) -> u64;
    pub fn sift_fast_item(list: *mut sift_abi::PgList, index: u64) -> u64;
    pub fn sift_fast_integer(list: *mut sift_abi::PgList, index: u64) -> u64;
    pub fn sift_fast_window_tag(window: u64) -> u64;
    pub fn sift_fast_tag(node: *mut sift_abi::PgNode) -> u64;
    pub fn sift_fast_mvcc(snap: *mut HostSnap) -> u64;
    pub fn sift_fast_disabled(path: *mut Path) -> u64;
    pub fn sift_fast_size(datum: *mut c_void) -> u64;
    pub fn sift_fast_string(node: *mut String) -> u64;
    pub fn sift_fast_natts(rel: *mut sift_abi::HostRel) -> u64;
    pub fn sift_fast_window_path() -> u64;
    pub fn sift_fast_window_plan() -> u64;
    pub fn sift_fast_topn_path() -> u64;
    pub fn sift_fast_topn_plan() -> u64;
    pub fn sift_fast_plan_state(node: *mut sift_abi::PgCustomScanState) -> u64;
    pub fn sift_fast_state(node: *mut SiftRsScanState) -> u64;
    pub fn sift_fast_set_state(node: *mut SiftRsScanState, state: *mut c_void) -> u64;
    pub fn sift_fast_tuple(node: *mut sift_abi::HostSlot, out: *mut u64) -> u64;
    pub fn sift_fast_scan(node: *mut sift_abi::PgCustomScanState, out: *mut u64) -> u64;
    pub fn sift_fast_flags(node: *mut sift_abi::PgExplainState) -> u64;
    pub fn sift_fast_relation(node: *mut sift_abi::HostRel, out: *mut u64) -> u64;
    pub fn sift_fast_workers(node: *mut ParallelContext, out: *mut u64) -> u64;
    pub fn sift_fast_worker(node: *mut ParallelContext, index: u64) -> u64;
    pub fn sift_fast_estate(node: *mut sift_abi::PgExecutorState, out: *mut u64) -> u64;
    pub fn sift_fast_budget_join(budget: *mut SiftParMemBudget, slot: u64) -> u64;
    pub fn sift_fast_budget_leave(budget: *mut SiftParMemBudget, slot: u64) -> u64;
    pub fn sift_fast_budget_close(budget: *mut SiftParMemBudget, slot: u64) -> u64;
    pub fn sift_fast_grant(b: *mut SiftParMemBudget) -> u64;
    pub fn sift_pwt_log(level: c_int, message: *const c_char);
    pub fn sift_pwt_error(code: c_int, message: *const c_char, detail: *const c_char, hint: *const c_char);
    pub fn sift_pwt_invariant(message: *const c_char);
    pub fn sift_pwt_chunk(ctx: *mut ParallelContext, bytes: usize);
    pub fn sift_pwt_keys(ctx: *mut ParallelContext, count: c_int);
    pub fn sift_pwt_usage_size() -> usize;
    pub fn sift_pwt_end(usage: *mut PwtScopeUsage);
    pub fn sift_pwt_accum(usage: *mut PwtScopeUsage, worker: usize);
    pub fn sift_pwt_type(oid: u32, flags: c_int, info: *mut FmgrInfo, ctx: *mut sift_abi::HostMemCtx, equality: bool, r: *mut u64);
    pub fn sift_pwt_bytes(data: *const u8, len: usize) -> u64;
    pub fn sift_pwt_unpack(value: u64, r: *mut u64);
    pub fn sift_pwt_copy(slot: *mut sift_abi::HostSlot, source: *mut sift_abi::HostSlot);
    pub fn sift_pwt_minimal(slot: *mut sift_abi::HostSlot) -> *mut MinimalTupleData;
    pub fn sift_pwt_attribute(slot: *mut sift_abi::HostSlot, att: c_int, r: *mut u64);
    pub fn sift_pwt_deform(slot: *mut sift_abi::HostSlot);
    pub fn sift_pwt_fetch(heap: *mut sift_abi::HostRel, slot: *mut HostSlot, address: u64, snap: *mut HostSnap) -> bool;
    pub fn sift_pwt_index_fetch(scan: *mut IndexFetchTableData, slot: *mut HostSlot, address: u64, snap: *mut HostSnap) -> bool;
    pub fn sift_pwt_release(slot: *mut sift_abi::HostSlot, buffer: *mut i32);
    pub fn sift_pwt_buffer_fetch(heap: *mut sift_abi::HostRel, slot: *mut HostSlot, address: u64, snap: *mut HostSnap, buffer: *mut i32, current: *mut u32) -> bool;
    pub fn sift_pwt_statistic(relid: u32, att: c_int, r: *mut u64);
    pub fn sift_pwt_index_att(indexid: u32, att: c_int) -> c_int;
    pub fn sift_pwt_combinable(agg: *mut Aggref) -> bool;
    pub fn sift_pwt_search(key: *mut ScanKeyData, att: c_int, array: *mut ArrayType);
    pub fn sift_pwt_key_read(keys: *mut IndexRuntimeKeyInfo, idx: c_int, r: *mut u64);
    pub fn sift_pwt_key_set(keys: *mut IndexRuntimeKeyInfo, idx: c_int, value: u64, isnull: bool);
    pub fn sift_pwt_rescan(state: *mut sift_abi::PgCustomScanState);
    pub fn sift_pwt_progress(rel: *mut sift_abi::HostRel, limit: u64);
    pub fn sift_pwt_finalize(desc: *mut sift_abi::PgTupleDesc);
    pub fn sift_plan_read_var(p: *const Var, r: *mut u64);
    pub fn sift_plan_read_constant(p: *const Const, r: *mut u64);
    pub fn sift_plan_read_param(p: *const Param, r: *mut u64);
    pub fn sift_plan_read_operator(p: *const OpExpr, r: *mut u64);
    pub fn sift_plan_read_function(p: *const FuncExpr, r: *mut u64);
    pub fn sift_plan_read_nulltest(p: *const NullTest, r: *mut u64);
    pub fn sift_plan_read_scalar_array(p: *const ScalarArrayOpExpr, r: *mut u64);
    pub fn sift_plan_read_case(p: *const CaseExpr, r: *mut u64);
    pub fn sift_plan_read_target(p: *const TargetEntry, r: *mut u64);
    pub fn sift_plan_read_window(p: *const WindowFunc, r: *mut u64);
    pub fn sift_plan_read_condition(p: *const WindowFuncRunCondition, r: *mut u64);
    pub fn sift_plan_read_clause(p: *const WindowClause, r: *mut u64);
    pub fn sift_plan_read_sort(p: *const SortGroupClause, r: *mut u64);
    pub fn sift_plan_read_restrict(p: *const RestrictInfo, r: *mut u64);
    pub fn sift_plan_read_aggregate(p: *const Aggref, r: *mut u64);
    pub fn sift_plan_read_path(p: *const Path, r: *mut u64);
    pub fn sift_plan_read_path_data(pt: *const Path, r: *mut u64);
    pub fn sift_plan_read_relation(p: *const sift_abi::HostRelOptInfo, r: *mut u64);
    pub fn sift_plan_read_rel_target(p: *const sift_abi::HostRelOptInfo, r: *mut u64);
    pub fn sift_plan_read_root(p: *const sift_abi::HostPlannerInfo, r: *mut u64);
    pub fn sift_plan_query_properties(p: *const Query, r: *mut u64);
    pub fn sift_plan_read_grouping(p: *const sift_abi::HostPlannerInfo, r: *mut u64);
    pub fn sift_plan_read_unwrap(p: *const sift_abi::PgNode, r: *mut u64);
    pub fn sift_plan_param(params: *mut ParamListInfoData, id: c_int, r: *mut u64);
    pub fn sift_plan_rte(root: *mut HostPlannerInfo, estate: *mut sift_abi::PgExecutorState, index: u32, att: c_int, r: *mut u64);
    pub fn sift_plan_distinct(root: *mut HostPlannerInfo, expr: *mut sift_abi::PgNode, r: *mut u64);
    pub fn sift_plan_qual_cost(expr: *mut sift_abi::PgNode, root: *mut HostPlannerInfo) -> f64;
    pub fn sift_plan_price(path: *mut Path, startup: f64, total: f64);
    pub fn sift_plan_copy(path: *const CustomPath) -> *mut CustomPath;
    pub fn sift_plan_parallel(path: *mut CustomPath, workers: c_int, startup: f64, total: f64, paths: *mut sift_abi::PgList, private_data: *mut sift_abi::PgList);
    pub fn sift_plan_keys(path: *mut Path, keys: *mut sift_abi::PgList);
    pub fn sift_plan_limit(limit: *mut LimitPath, pushed: *mut CustomPath, private_data: *mut sift_abi::PgList, offset: *mut sift_abi::PgNode);
    pub fn sift_plan_width(root: *const HostPlannerInfo, relid: u32, att: i16, width: i32) -> i32;
    pub fn sift_plan_index_cost(root: *mut HostPlannerInfo, path: *mut IndexPath) -> f64;
    pub fn sift_plan_init(node: *mut sift_abi::PgNode, root: *mut HostPlannerInfo) -> *mut sift_abi::PgNode;
    pub fn sift_plan_nulltest(expr: *mut NullTest, var: *mut Var) -> *mut sift_abi::PgNode;
    pub fn sift_plan_operator(expr: *mut OpExpr, var: *mut Var, op: u32, rhs: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    pub fn sift_plan_array(expr: *mut ScalarArrayOpExpr, var: *mut Var, rhs: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    pub fn sift_plan_eval(state: *mut ExprState, ctx: *mut sift_abi::PgExprContext, r: *mut u64);
    pub fn sift_plan_reset(ctx: *mut sift_abi::PgExprContext);
    pub fn sift_plan_slot(ctx: *mut sift_abi::PgExprContext, slot: *mut HostSlot);
    pub fn sift_plan_row(node: *mut sift_abi::PgNode, place: *mut c_void, arg: *mut c_void) -> *mut sift_abi::PgNode;
    pub fn sift_plan_source_cost(root: *mut HostPlannerInfo, rel: *const sift_abi::HostRelOptInfo, exprs: *mut sift_abi::PgList, source: *const SiftAggRelSource, r: *mut u64);
    pub fn sift_plan_sort_cost(root: *mut HostPlannerInfo, cost: f64, rows: f64, width: c_int, memory: c_int, limit: f64, r: *mut u64);
    pub fn repalloc(p: *mut u8, sz: usize) -> *mut u8;
    pub fn repalloc_huge(p: *mut u8, sz: usize) -> *mut u8;
    pub fn pstrdup(s: *const c_char) -> *mut c_char;
    pub fn quote_identifier(s: *const c_char) -> *const c_char;
    pub fn float_overflow_error() -> !;
    pub fn BarrierArriveAndWait(b: *mut sift_abi::handles::Barrier, ev: u32) -> bool;
    pub fn SharedFileSetInit(sfs: *mut sift_abi::PgSharedFileSet, seg: *mut sift_abi::handles::DsmSegment);
    pub fn SharedFileSetAttach(sfs: *mut sift_abi::PgSharedFileSet, seg: *mut sift_abi::handles::DsmSegment);
    pub fn SharedFileSetDeleteAll(sfs: *mut sift_abi::PgSharedFileSet);
    pub fn BufFileCreateFileSet(fs: *mut sift_abi::handles::FileSet, name: *const c_char) -> *mut sift_abi::HostBufFile;
    pub fn BufFileOpenFileSet(fs: *mut sift_abi::handles::FileSet, name: *const c_char, mode: c_int, missing_ok: bool) -> *mut sift_abi::HostBufFile;
    pub fn BufFileRead(bf: *mut sift_abi::HostBufFile, ptr: *mut u8, sz: usize) -> usize;
    pub fn WaitLatch(latch: *mut c_void, wake: c_int, timeout: i64, ev: u32) -> c_int;
    pub fn ResetLatch(latch: *mut c_void);
    pub fn dsm_find_mapping(h: u32) -> *mut sift_abi::handles::DsmSegment;
    pub fn EnterParallelMode();
    pub fn ExitParallelMode();
    pub fn CreateParallelContext(lib: *const c_char, func: *const c_char, nw: c_int) -> *mut sift_abi::handles::ParallelContext;
    pub fn ReinitializeParallelWorkers(pcxt: *mut sift_abi::handles::ParallelContext, nw: c_int);
    pub fn InitializeParallelDSM(pcxt: *mut sift_abi::handles::ParallelContext);
    pub fn LaunchParallelWorkers(pcxt: *mut sift_abi::handles::ParallelContext);
    pub fn WaitForParallelWorkersToFinish(pcxt: *mut sift_abi::handles::ParallelContext);
    pub fn DestroyParallelContext(pcxt: *mut sift_abi::handles::ParallelContext);
    pub fn shm_toc_allocate(toc: *mut c_void, sz: usize) -> *mut c_void;
    pub fn shm_toc_insert(toc: *mut c_void, key: u64, addr: *mut c_void);
    pub fn shm_toc_lookup(toc: *mut c_void, key: u64, no_err: bool) -> *mut c_void;
    pub fn EstimateSnapshotSpace(snap: *mut HostSnap) -> usize;
    pub fn SerializeSnapshot(snap: *mut HostSnap, dst: *mut c_char);
    pub fn RestoreSnapshot(src: *mut c_char) -> *mut sift_abi::HostSnap;
    pub fn RegisterSnapshot(snap: *mut HostSnap) -> *mut HostSnap;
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
    pub fn FunctionCall1Coll(finfo: *mut sift_abi::handles::FmgrInfo, coll: u32, a: u64) -> u64;
    pub fn FunctionCall2Coll(finfo: *mut sift_abi::handles::FmgrInfo, coll: u32, a: u64, b: u64) -> u64;
    pub fn int64_to_numeric(v: i64) -> *mut c_void;
    pub fn int8_numeric(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_scale(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_mul(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_lt(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_abs(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_int8(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_div(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_round(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_sqrt(fcinfo: *mut HostCallInfo) -> u64;
    pub fn numeric_is_nan(num: *mut c_void) -> bool;
    pub fn numeric_is_inf(num: *mut c_void) -> bool;
    pub fn varstr_cmp(a: *const c_char, alen: c_int, b: *const c_char, blen: c_int, coll: u32) -> c_int;
    pub fn TupleDescInitEntryCollation(td: *mut sift_abi::PgTupleDesc, attno: i16, coll: u32);
    pub fn ExecStoreMinimalTuple(mt: *mut sift_abi::handles::MinimalTupleData, sl: *mut HostSlot, free: bool) -> *mut sift_abi::HostSlot;
    pub fn get_opcode(opno: u32) -> u32;
    pub fn get_opname(opno: u32) -> *mut c_char;
    pub fn get_equality_op_for_ordering_op(opno: u32, rev: *mut bool) -> u32;
    fn get_ordering_op_properties(opno: u32, of: *mut u32, oi: *mut u32, strat: *mut c_int) -> bool;
    pub fn lcons(datum: *mut c_void, list: *mut PgList) -> *mut PgList;
    pub fn list_copy_tail(l: *const PgList, nskip: c_int) -> *mut PgList;
    pub fn exprTypmod(expr: *const PgNode) -> i32;
    pub fn makeBoolConst(val: bool, isnull: bool) -> *mut PgNode;
    pub fn makeString(s: *mut c_char) -> *mut sift_abi::handles::String;
    pub fn is_parallel_safe(root: *mut HostPlannerInfo, node: *mut sift_abi::PgNode) -> bool;
    pub fn get_sortgroupclause_tle(sgc: *mut sift_abi::handles::SortGroupClause, tlist: *mut sift_abi::PgList) -> *mut sift_abi::handles::TargetEntry;
    pub fn get_sortgroupref_clause_noerr(sref: u32, clauses: *mut sift_abi::PgList) -> *mut sift_abi::handles::SortGroupClause;
    pub fn get_sortgrouplist_exprs(clauses: *mut sift_abi::PgList, tlist: *mut sift_abi::PgList) -> *mut sift_abi::PgList;
    pub fn make_pathkeys_for_sortclauses(root: *mut HostPlannerInfo, clauses: *mut PgList, tlist: *mut sift_abi::PgList) -> *mut sift_abi::PgList;
    pub fn create_projection_path(root: *mut HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, subpath: *mut sift_abi::handles::Path, target: *mut sift_abi::handles::PathTarget) -> *mut c_void;
    pub fn create_gather_path(root: *mut HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, subpath: *mut sift_abi::handles::Path, target: *mut sift_abi::handles::PathTarget, req_outer: *mut c_void, rows: *mut f64) -> *mut sift_abi::handles::GatherPath;
    pub fn create_gather_merge_path(root: *mut HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, subpath: *mut sift_abi::handles::Path, target: *mut sift_abi::handles::PathTarget, pathkeys: *mut sift_abi::PgList, req_outer: *mut c_void, rows: *mut f64) -> *mut c_void;
    pub fn ExecInitExpr(node: *mut sift_abi::handles::Expr, parent: *mut sift_abi::handles::PlanState) -> *mut sift_abi::handles::ExprState;
    pub fn ExecShutdownNode(node: *mut sift_abi::handles::PlanState);
    pub fn ExplainPropertyUInteger(qlabel: *const c_char, unit: *const c_char, value: u64, es: *mut sift_abi::PgExplainState);
}
unsafe extern "C" {
    pub static proc_exit_inprogress: bool;
    pub static sift_gpu_cache_mb: c_int;
    pub static sift_gpu_device: *const c_char;
    pub static sift_gpu_mode: c_int;
}
pub(crate) fn ordering_op_properties(
    opno: u32,
) -> Result<Option<(u32, u32, c_int)>, sift_host::SiftError> {
    let (mut family, mut input) = (0, 0);
    let mut strategy: c_int = 0;
    let found = unsafe {
        super::pg_leaves::c_try(|| {
            get_ordering_op_properties(opno, &raw mut family, &raw mut input, &raw mut strategy)
        })?
    };
    Ok(found.then_some((family, input, strategy)))
}
