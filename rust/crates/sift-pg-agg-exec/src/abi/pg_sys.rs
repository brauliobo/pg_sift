//! PostgreSQL server & `agg_exec_pg_pwt.c` `extern "C"` declarations.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::{
    HostCallInfo, HostPlannerInfo, HostSlot, HostSnap, PgList, PgNode, SiftErrBuf, SiftStatus,
};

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
    pub fn sift_fast_parent(ctx: *mut c_void) -> u64;
    pub fn sift_fast_owner(chunk: *mut c_void) -> u64;
    pub fn sift_fast_lock_init(lock: *mut c_void) -> u64;
    pub fn sift_fast_lock_acquire(lock: *mut c_void) -> u64;
    pub fn sift_fast_lock_release(lock: *mut c_void) -> u64;
    pub fn sift_fast_barrier() -> u64;
    pub fn sift_fast_phase(index: u64) -> u64;
    pub fn sift_fast_clear(slot: *mut c_void) -> u64;
    pub fn sift_fast_store(slot: *mut HostSlot) -> u64;
    #[link_name = "sift_pg_list_length"]
    pub fn sift_fast_length(list: *mut c_void) -> u64;
    pub fn sift_fast_item(list: *mut c_void, index: u64) -> u64;
    pub fn sift_fast_integer(list: *mut c_void, index: u64) -> u64;
    pub fn sift_fast_window_tag(window: u64) -> u64;
    pub fn sift_fast_tag(node: *mut c_void) -> u64;
    pub fn sift_fast_mvcc(snap: *mut HostSnap) -> u64;
    pub fn sift_fast_disabled(path: *mut c_void) -> u64;
    pub fn sift_fast_size(datum: *mut c_void) -> u64;
    pub fn sift_fast_string(node: *mut c_void) -> u64;
    pub fn sift_fast_natts(rel: *mut c_void) -> u64;
    pub fn sift_fast_window_path() -> u64;
    pub fn sift_fast_window_plan() -> u64;
    pub fn sift_fast_topn_path() -> u64;
    pub fn sift_fast_topn_plan() -> u64;
    pub fn sift_fast_plan_state(node: *mut c_void) -> u64;
    pub fn sift_fast_state(node: *mut c_void) -> u64;
    pub fn sift_fast_set_state(node: *mut c_void, state: *mut c_void) -> u64;
    pub fn sift_fast_tuple(node: *mut c_void, out: *mut c_void) -> u64;
    pub fn sift_fast_scan(node: *mut c_void, out: *mut c_void) -> u64;
    pub fn sift_fast_flags(node: *mut c_void) -> u64;
    pub fn sift_fast_relation(node: *mut c_void, out: *mut c_void) -> u64;
    pub fn sift_fast_workers(node: *mut c_void, out: *mut c_void) -> u64;
    pub fn sift_fast_worker(node: *mut c_void, index: u64) -> u64;
    pub fn sift_fast_estate(node: *mut c_void, out: *mut c_void) -> u64;
    pub fn sift_fast_budget_join(budget: *mut c_void, slot: u64) -> u64;
    pub fn sift_fast_budget_leave(budget: *mut c_void, slot: u64) -> u64;
    pub fn sift_fast_budget_close(budget: *mut c_void, slot: u64) -> u64;
    pub fn sift_fast_grant(b: *mut c_void) -> u64;
    pub fn sift_pwt_log(level: c_int, message: *const c_char);
    pub fn sift_pwt_error(
        code: c_int,
        message: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
    );
    pub fn sift_pwt_invariant(message: *const c_char);
    pub fn sift_pwt_chunk(ctx: *mut c_void, bytes: usize);
    pub fn sift_pwt_keys(ctx: *mut c_void, count: c_int);
    pub fn sift_pwt_usage_size() -> usize;
    pub fn sift_pwt_end(usage: *mut c_void);
    pub fn sift_pwt_accum(usage: *mut c_void, worker: usize);
    pub fn sift_pwt_type(
        oid: u32,
        flags: c_int,
        info: *mut c_void,
        ctx: *mut c_void,
        equality: bool,
        r: *mut u64,
    );
    pub fn sift_pwt_bytes(data: *const c_void, len: usize) -> u64;
    pub fn sift_pwt_unpack(value: u64, r: *mut u64);
    pub fn sift_pwt_copy(slot: *mut c_void, source: *mut c_void);
    pub fn sift_pwt_minimal(slot: *mut c_void) -> *mut c_void;
    pub fn sift_pwt_attribute(slot: *mut c_void, att: c_int, r: *mut u64);
    pub fn sift_pwt_deform(slot: *mut c_void);
    pub fn sift_pwt_fetch(
        heap: *mut c_void,
        slot: *mut HostSlot,
        address: u64,
        snap: *mut HostSnap,
    ) -> bool;
    pub fn sift_pwt_index_fetch(
        scan: *mut c_void,
        slot: *mut HostSlot,
        address: u64,
        snap: *mut HostSnap,
    ) -> bool;
    pub fn sift_pwt_release(slot: *mut c_void, buffer: *mut c_void);
    pub fn sift_pwt_buffer_fetch(
        heap: *mut c_void,
        slot: *mut HostSlot,
        address: u64,
        snap: *mut HostSnap,
        buffer: *mut c_void,
        current: *mut c_void,
    ) -> bool;
    pub fn sift_pwt_statistic(relid: u32, att: c_int, r: *mut u64);
    pub fn sift_pwt_index_att(indexid: u32, att: c_int) -> c_int;
    pub fn sift_pwt_combinable(agg: *mut c_void) -> bool;
    pub fn sift_pwt_search(key: *mut c_void, att: c_int, array: *mut c_void);
    pub fn sift_pwt_key_read(keys: *mut c_void, idx: c_int, r: *mut u64);
    pub fn sift_pwt_key_set(keys: *mut c_void, idx: c_int, value: u64, isnull: bool);
    pub fn sift_pwt_rescan(state: *mut c_void);
    pub fn sift_pwt_progress(rel: *mut c_void, limit: u64);
    pub fn sift_pwt_finalize(desc: *mut c_void);
    pub fn sift_plan_read_var(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_constant(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_param(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_operator(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_function(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_nulltest(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_scalar_array(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_case(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_target(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_window(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_condition(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_clause(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_sort(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_restrict(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_aggregate(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_path(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_path_data(pt: *const c_void, r: *mut u64);
    pub fn sift_plan_read_relation(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_rel_target(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_root(p: *const c_void, r: *mut u64);
    pub fn sift_plan_query_properties(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_grouping(p: *const c_void, r: *mut u64);
    pub fn sift_plan_read_unwrap(p: *const c_void, r: *mut u64);
    pub fn sift_plan_param(params: *mut c_void, id: c_int, r: *mut u64);
    pub fn sift_plan_rte(
        root: *mut HostPlannerInfo,
        estate: *mut sift_abi::PgExecutorState,
        index: u32,
        att: c_int,
        r: *mut u64,
    );
    pub fn sift_plan_distinct(root: *mut HostPlannerInfo, expr: *mut c_void, r: *mut u64);
    pub fn sift_plan_qual_cost(expr: *mut c_void, root: *mut HostPlannerInfo) -> f64;
    pub fn sift_plan_price(path: *mut c_void, startup: f64, total: f64);
    pub fn sift_plan_copy(path: *const c_void) -> *mut c_void;
    pub fn sift_plan_parallel(
        path: *mut c_void,
        workers: c_int,
        startup: f64,
        total: f64,
        paths: *mut c_void,
        private_data: *mut c_void,
    );
    pub fn sift_plan_keys(path: *mut c_void, keys: *mut c_void);
    pub fn sift_plan_limit(
        limit: *mut c_void,
        pushed: *mut c_void,
        private_data: *mut c_void,
        offset: *mut c_void,
    );
    pub fn sift_plan_width(root: *const HostPlannerInfo, relid: u32, att: i16, width: i32) -> i32;
    pub fn sift_plan_index_cost(root: *mut HostPlannerInfo, path: *mut c_void) -> f64;
    pub fn sift_plan_init(node: *mut c_void, root: *mut HostPlannerInfo) -> *mut c_void;
    pub fn sift_plan_nulltest(expr: *mut c_void, var: *mut c_void) -> *mut c_void;
    pub fn sift_plan_operator(
        expr: *mut c_void,
        var: *mut c_void,
        op: u32,
        rhs: *mut c_void,
    ) -> *mut c_void;
    pub fn sift_plan_array(expr: *mut c_void, var: *mut c_void, rhs: *mut c_void) -> *mut c_void;
    pub fn sift_plan_eval(state: *mut c_void, ctx: *mut c_void, r: *mut u64);
    pub fn sift_plan_reset(ctx: *mut c_void);
    pub fn sift_plan_slot(ctx: *mut c_void, slot: *mut HostSlot);
    pub fn sift_plan_row(node: *mut c_void, place: *mut c_void, arg: *mut c_void) -> *mut c_void;
    pub fn sift_plan_source_cost(
        root: *mut HostPlannerInfo,
        rel: *const c_void,
        exprs: *mut c_void,
        source: *const c_void,
        r: *mut u64,
    );
    pub fn sift_plan_sort_cost(
        root: *mut HostPlannerInfo,
        cost: f64,
        rows: f64,
        width: c_int,
        memory: c_int,
        limit: f64,
        r: *mut u64,
    );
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
    pub fn EstimateSnapshotSpace(snap: *mut HostSnap) -> usize;
    pub fn SerializeSnapshot(snap: *mut HostSnap, dst: *mut c_char);
    pub fn RestoreSnapshot(src: *mut c_char) -> *mut c_void;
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
    pub fn FunctionCall1Coll(finfo: *mut c_void, coll: u32, a: u64) -> u64;
    pub fn FunctionCall2Coll(finfo: *mut c_void, coll: u32, a: u64, b: u64) -> u64;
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
    pub fn varstr_cmp(
        a: *const c_char,
        alen: c_int,
        b: *const c_char,
        blen: c_int,
        coll: u32,
    ) -> c_int;
    pub fn TupleDescInitEntryCollation(td: *mut sift_abi::PgTupleDesc, attno: i16, coll: u32);
    pub fn ExecStoreMinimalTuple(mt: *mut c_void, sl: *mut HostSlot, free: bool) -> *mut c_void;
    pub fn get_opcode(opno: u32) -> u32;
    pub fn get_opname(opno: u32) -> *mut c_char;
    pub fn get_equality_op_for_ordering_op(opno: u32, rev: *mut bool) -> u32;
    fn get_ordering_op_properties(opno: u32, of: *mut u32, oi: *mut u32, strat: *mut c_int)
    -> bool;
    pub fn lcons(datum: *mut c_void, list: *mut PgList) -> *mut PgList;
    pub fn list_copy_tail(l: *const PgList, nskip: c_int) -> *mut PgList;
    pub fn exprTypmod(expr: *const PgNode) -> i32;
    pub fn makeBoolConst(val: bool, isnull: bool) -> *mut PgNode;
    pub fn makeString(s: *mut c_char) -> *mut c_void;
    pub fn is_parallel_safe(root: *mut HostPlannerInfo, node: *mut c_void) -> bool;
    pub fn get_sortgroupclause_tle(sgc: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub fn get_sortgroupref_clause_noerr(sref: u32, clauses: *mut c_void) -> *mut c_void;
    pub fn get_sortgrouplist_exprs(clauses: *mut c_void, tlist: *mut c_void) -> *mut c_void;
    pub fn make_pathkeys_for_sortclauses(
        root: *mut HostPlannerInfo,
        clauses: *mut PgList,
        tlist: *mut c_void,
    ) -> *mut c_void;
    pub fn create_projection_path(
        root: *mut HostPlannerInfo,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
    ) -> *mut c_void;
    pub fn create_gather_path(
        root: *mut HostPlannerInfo,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        req_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub fn create_gather_merge_path(
        root: *mut HostPlannerInfo,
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
        es: *mut sift_abi::PgExplainState,
    );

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
