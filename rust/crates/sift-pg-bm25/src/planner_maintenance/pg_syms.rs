//! Verified PostgreSQL server `extern "C"` symbols called exclusively inside
//! `SIFT_HOST_TRY` (`guarded_call`), eliminating ~1,500 LOC of trivial C leaf wrappers.

pub(crate) use crate::bm25_host::{sift_agg_adaptive_branch, sift_agg_semi_paths};
use core::ffi::{c_char, c_int, c_void};

use sift_host::SiftError;

pub(crate) use sift_abi::pg::BYTEAOID;

pub(crate) use crate::bm25_host::sift_agg_refuse;
pub(crate) use crate::consts::SIFT_SEG_WBUF_SEALED;
use crate::index_access::guarded_call;
pub(crate) use crate::pg::externs::GetCurrentTransactionId;
#[cfg(feature = "testing")]
pub(crate) use crate::pg::externs::MemoryContextMemAllocated;
pub(crate) use crate::pg::externs::bms_is_member;
pub(crate) use crate::pg::externs::{
    BufferGetBlockNumber, ConditionalLockPage, FreeErrorData, FreeExecutorState,
    GetCurrentSubTransactionId, GetCurrentTimestamp, GetUserId, IndexGetRelation,
    MemoryContextDelete, RecoveryInProgress, UnlockPage, UnlockReleaseBuffer, bms_is_subset,
    bms_next_member, get_element_type, get_func_name, get_op_opfamily_strategy, get_opclass_family,
    get_rel_name, get_rel_relkind, index_close, pfree, pgstat_progress_parallel_incr_param,
    pgstat_progress_update_multi_param, pgstat_progress_update_param, relation_close, table_close,
    try_relation_open,
};
pub(crate) use crate::pg::server::pg_verifymbstr;
pub(crate) use crate::pg::server::{
    BufFileReadExact, BufFileSeek, ChangeVarNodes, CreateExprContext, CreateTemplateTupleDesc,
    ExecDropSingleTupleTableSlot, ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, FileSetDeleteAll, FileSetInit, FreeExprContext, MakeSingleTupleTableSlot,
    TupleDescInitEntry, add_path, bms_add_member, contain_subplans, contain_volatile_functions,
    copyObjectImpl, cstring_to_text_with_len, equal, estimate_num_groups, exprCollation, exprType,
    fmgr_info, get_commutator, get_func_namespace, get_sortgroupclause_expr, get_typlenbyval,
    index_open, lappend, lappend_int, list_concat, list_concat_copy, list_copy, list_copy_head,
    list_member, pull_var_clause, relation_open, shm_mq_attach, shm_mq_create, shm_mq_set_receiver,
    shm_mq_set_sender, table_open, table_slot_create,
};
pub(crate) use sift_pg_base::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO, TIDOID,
};
pub(crate) use sift_pg_core::sys::runtime::spool::sift_spool_arena_init;

pub(crate) const ACL_SELECT: u64 = 1 << 1;
pub(crate) const RELKIND_HAS_STORAGE_I: u8 = b'i';
pub(crate) const BYTEA_LESS_OP: u32 = 1957;
pub(crate) const TUPLESORT_RANDOMACCESS: c_int = 1;

unsafe extern "C" {
    /* Lists & nodes */
    pub fn lappend_oid(list: *mut sift_abi::PgList, datum: u32) -> *mut sift_abi::PgList;
    pub(crate) fn list_append_unique(
        list: *mut sift_abi::PgList,
        datum: *mut c_void,
    ) -> *mut sift_abi::PgList;
    pub(crate) fn list_concat_unique(
        list1: *mut sift_abi::PgList,
        list2: *const sift_abi::PgList,
    ) -> *mut sift_abi::PgList;
    pub(crate) fn list_delete_ptr(
        list: *mut sift_abi::PgList,
        datum: *mut c_void,
    ) -> *mut sift_abi::PgList;
    pub(crate) fn list_truncate(
        list: *mut sift_abi::PgList,
        new_size: c_int,
    ) -> *mut sift_abi::PgList;

    /* Bitmapsets */
    pub(crate) fn bms_overlap(
        a: *const sift_abi::PgBitmapset,
        b: *const sift_abi::PgBitmapset,
    ) -> bool;
    pub(crate) fn bms_membership(a: *const sift_abi::PgBitmapset) -> c_int;
    pub(crate) fn bms_singleton_member(a: *const sift_abi::PgBitmapset) -> c_int;

    /* Expr / AST / Catalog / Planner */
    pub fn makeTargetEntry(
        expr: *mut sift_abi::PgNode,
        resno: i16,
        resname: *mut c_char,
        resjunk: bool,
    ) -> *mut sift_abi::PgNode;
    pub(crate) fn tlist_member(
        node: *mut sift_abi::PgNode,
        targetlist: *mut sift_abi::PgList,
    ) -> *mut c_void;
    pub(crate) fn strip_implicit_coercions(node: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    pub(crate) fn get_negator(opno: u32) -> u32;
    pub fn GetDefaultOpClass(type_id: u32, am_id: u32) -> u32;
    pub(crate) fn get_opfamily_member(
        opfamily: u32,
        lefttype: u32,
        righttype: u32,
        strategy: i16,
    ) -> u32;
    pub(crate) fn contain_var_clause(node: *mut sift_abi::PgNode) -> bool;
    pub(crate) fn contain_leaked_vars(clause: *mut sift_abi::PgNode) -> bool;
    pub(crate) fn restriction_is_securely_promotable(
        restrictinfo: *mut sift_abi::PgNode,
        rel: *mut sift_abi::HostRelOptInfo,
    ) -> bool;
    pub(crate) fn adjust_appendrel_attrs_multilevel(
        root: *mut sift_abi::HostPlannerInfo,
        node: *mut sift_abi::PgNode,
        childrel: *mut c_void,
        parentrel: *mut c_void,
    ) -> *mut sift_abi::PgNode;
    pub(crate) fn pull_varnos(
        root: *mut sift_abi::HostPlannerInfo,
        node: *mut sift_abi::PgNode,
    ) -> *mut sift_abi::PgBitmapset;
    pub fn clauselist_selectivity(
        root: *mut sift_abi::HostPlannerInfo,
        clauses: *mut sift_abi::PgList,
        var_relid: c_int,
        jointype: c_int,
        sjinfo: *mut c_void,
    ) -> f64;
    pub(crate) fn estimate_array_length(
        root: *mut sift_abi::HostPlannerInfo,
        arrayexpr: *mut sift_abi::PgNode,
    ) -> f64;
    pub(crate) fn clamp_row_est(nrows: f64) -> f64;
    pub(crate) fn extract_actual_clauses(
        restrictinfo_list: *mut sift_abi::PgList,
        pseudoconstant: bool,
    ) -> *mut sift_abi::PgNode;
    pub(crate) fn add_partial_path(
        parent_rel: *mut sift_abi::HostRelOptInfo,
        new_path: *mut sift_abi::PgNode,
    );
    pub fn compute_parallel_worker(
        rel: *mut sift_abi::HostRelOptInfo,
        heap_pages: f64,
        index_pages: f64,
        max_workers: c_int,
    ) -> c_int;
    pub(crate) fn get_tablespace_page_costs(
        spcid: u32,
        spc_random_page_cost: *mut f64,
        spc_seq_page_cost: *mut f64,
    );
    pub(crate) fn get_namespace_oid(nspname: *const c_char, missing_ok: bool) -> u32;
    pub fn get_atttypetypmodcoll(
        relid: u32,
        attnum: i16,
        typid: *mut u32,
        typmod: *mut i32,
        collid: *mut u32,
    );
    pub(crate) fn makeVar(
        varno: c_int,
        varattno: i16,
        vartype: u32,
        vartypmod: i32,
        varcollid: u32,
        varlevelsup: u32,
    ) -> *mut sift_abi::PgNode;
    pub(crate) fn make_opclause(
        opno: u32,
        opresulttype: u32,
        opretset: bool,
        leftop: *mut c_void,
        rightop: *mut sift_abi::PgNode,
        opcollid: u32,
        inputcollid: u32,
    ) -> *mut sift_abi::PgNode;
    pub(crate) fn set_opfuncid(opexpr: *mut sift_abi::PgNode);
    pub(crate) fn clause_selectivity(
        root: *mut sift_abi::HostPlannerInfo,
        clause: *mut sift_abi::PgNode,
        var_relid: c_int,
        jointype: c_int,
        sjinfo: *mut c_void,
    ) -> f64;
    pub(crate) fn bm25_pg_start_xact_cmd();
    pub(crate) fn GetAccessStrategy(btype: c_int) -> *mut c_void;
    pub fn pg_detoast_datum_packed(datum: *mut c_void) -> *mut c_void;
    pub(crate) fn deconstruct_array(
        array: *mut c_void,
        elmtype: u32,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
        elemsp: *mut *mut usize,
        nullsp: *mut *mut bool,
        nelemsp: *mut c_int,
    );

    /* Storage / Relations / Locks / Xact / Memory / Sort */
    pub fn BuildIndexInfo(index: *mut sift_abi::HostRel) -> *mut c_void;
    pub fn RelationGetNumberOfBlocksInFork(rel: *mut sift_abi::HostRel, fork: c_int) -> u32;
    pub fn create_empty_pathtarget() -> *mut c_void;
    pub fn add_column_to_pathtarget(
        target: *mut c_void,
        expr: *mut sift_abi::PgNode,
        sortgroupref: u32,
    );
    pub fn set_pathtarget_cost_width(root: *mut sift_abi::HostPlannerInfo, target: *mut c_void);
    pub(crate) fn mark_partial_aggref(agg: *mut c_void, aggsplit: c_int);
    pub(crate) fn construct_array(
        elems: *mut usize,
        nelems: c_int,
        elmtype: u32,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
    ) -> *mut c_void;
    pub(crate) fn CommitTransactionCommand();
    pub(crate) fn PopActiveSnapshot();
    pub(crate) fn CopyErrorData() -> *mut sift_abi::PgErrorData;
    pub(crate) fn FlushErrorState();
    pub(crate) fn AbortCurrentTransaction();
    pub(crate) fn SearchSysCache3(
        cache_id: c_int,
        key1: usize,
        key2: usize,
        key3: usize,
    ) -> *mut c_void;
    pub(crate) fn ReleaseSysCache(tuple: *mut c_void);
    pub(crate) fn LockTuple(relation: *mut sift_abi::HostRel, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn UnlockTuple(relation: *mut sift_abi::HostRel, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn SpeculativeInsertionWait(xid: u32, token: u32);
    pub(crate) fn XactLockTableWait(
        xid: u32,
        rel: *mut sift_abi::HostRel,
        ctid: *mut c_void,
        oper: c_int,
    );
    pub(crate) fn getTypeOutputInfo(typid: u32, typ_output: *mut u32, typ_is_varlena: *mut bool);
    pub fn fmgr_info_cxt(function_id: u32, finfo: *mut c_void, mcxt: *mut sift_abi::HostMemCtx);
    pub(crate) fn OutputFunctionCall(flinfo: *mut sift_abi::HostMemCtx, val: usize) -> *mut c_char;
    pub(crate) fn OidOutputFunctionCall(function_id: u32, val: usize) -> *mut c_char;
    pub fn check_enable_rls(relid: u32, check_as_user: u32, no_error: bool) -> c_int;
    pub(crate) fn pg_class_aclcheck(table_oid: u32, roleid: u32, mode: u64) -> c_int;
    pub(crate) fn pg_mbcliplen(mbstr: *const c_char, len: c_int, limit: c_int) -> c_int;
    pub(crate) fn shm_mq_detach(mqh: *mut c_void);
    pub(crate) fn vacuum_delay_point(is_analyze: bool);
    pub fn tuplestore_putvalues(
        state: *mut c_void,
        tdesc: *mut c_void,
        values: *mut usize,
        isnull: *mut bool,
    );
    pub(crate) fn find_all_inheritors(
        parentrelId: u32,
        lockmode: c_int,
        numparents: *mut *mut c_void,
    ) -> *mut sift_abi::PgList;
    pub(crate) fn pull_vars_of_level(
        node: *mut sift_abi::PgNode,
        levelsup: c_int,
    ) -> *mut sift_abi::PgList;
    pub fn try_index_open(relation_id: u32, lockmode: c_int) -> *mut sift_abi::HostRel;
    pub fn CreateExecutorState() -> *mut sift_abi::PgExecutorState;
    pub fn ExplainPropertyFloat(
        qlabel: *const c_char,
        unit: *const c_char,
        value: f64,
        ndigits: c_int,
        es: *mut sift_abi::PgExplainState,
    );
    pub fn ExecEndNode(node: *mut sift_abi::PgNode);
    pub(crate) fn FreeTupleDesc(tupdesc: *mut sift_abi::PgTupleDesc);
    pub fn tuplesort_begin_heap(
        tup_desc: *mut sift_abi::PgTupleDesc,
        nkeys: c_int,
        att_nums: *mut i16,
        sort_operators: *mut u32,
        sort_collations: *mut u32,
        nulls_first_flags: *mut bool,
        work_mem: c_int,
        coordinate: *mut c_void,
        sortopt: c_int,
    ) -> *mut c_void;
    pub(crate) fn tuplesort_set_bound(state: *mut c_void, bound: i64);
    pub fn tuplesort_puttupleslot(state: *mut c_void, slot: *mut sift_abi::HostSlot);
    pub fn tuplesort_gettupleslot(
        state: *mut c_void,
        forward: bool,
        copy: bool,
        slot: *mut sift_abi::HostSlot,
        abbrev: *mut usize,
    ) -> bool;
    pub fn tuplestore_begin_heap(
        random_access: bool,
        inter_xact: bool,
        max_kbytes: c_int,
    ) -> *mut c_void;
    pub fn tuplestore_puttupleslot(state: *mut c_void, slot: *mut sift_abi::HostSlot);
    pub(crate) fn tuplestore_rescan(state: *mut c_void);
    pub fn tuplestore_end(state: *mut c_void);
    pub(crate) fn SPI_connect() -> c_int;
    pub(crate) fn SPI_execute_with_args(
        src: *const c_char,
        nargs: c_int,
        argtypes: *mut u32,
        values: *mut usize,
        nulls: *const c_char,
        read_only: bool,
        tcount: i64,
    ) -> c_int;
    pub(crate) fn SPI_finish() -> c_int;
    pub fn aclcheck_error(aclerr: c_int, objtype: c_int, objectname: *const c_char);
    pub(crate) fn get_relkind_objtype(relkind: c_char) -> c_int;
    pub(crate) fn palloc0(size: usize) -> *mut c_void;
    pub(crate) fn tuplesort_begin_datum(
        datum_type: u32,
        sort_op: u32,
        sort_coll: u32,
        nulls_first: bool,
        work_mem: c_int,
        coord: *mut c_void,
        sortopt: c_int,
    ) -> *mut c_void;
    pub fn tuplesort_performsort(state: *mut c_void);
    pub fn tuplesort_end(state: *mut c_void);
    pub fn InitMaterializedSRF(fcinfo: *mut sift_abi::HostCallInfo, flags: u32);
    pub fn PredicateLockRelation(rel: *mut sift_abi::HostRel, snap: *mut sift_abi::HostSnap);
    pub fn GetActiveSnapshot() -> *mut sift_abi::HostSnap;
    pub(crate) fn GetTransactionSnapshot() -> *mut sift_abi::HostSnap;
    pub(crate) fn PushActiveSnapshot(snap: *mut sift_abi::HostSnap);
    pub fn get_opfamily_proc(opfamily: u32, lefttype: u32, righttype: u32, procnum: i16) -> u32;
    pub(crate) fn get_typlenbyvalalign(
        typid: u32,
        typlen: *mut i16,
        typbyval: *mut bool,
        typalign: *mut c_char,
    );
    pub(crate) fn cstring_to_text(s: *const c_char) -> *mut c_void;
    pub(crate) fn compute_bitmap_pages(
        root: *mut sift_abi::HostPlannerInfo,
        baserel: *mut sift_abi::HostRelOptInfo,
        bitmapqual: *mut sift_abi::PgNode,
        loop_count: f64,
        cost: *mut f64,
        tuple: *mut f64,
    ) -> f64;
    pub(crate) fn cost_bitmap_tree_node(
        path: *mut sift_abi::PgNode,
        cost: *mut f64,
        selec: *mut f64,
    );
    pub(crate) fn bm25_pg_tbm_calculate_entries(maxbytes: usize) -> u64;

    /* Non-Rust C helpers in sibling host_pg files (NOT exported by sift-ffi) */
    pub(crate) fn sift_attr_datum(typid: u32, d: usize) -> i64;
    pub(crate) fn bm25a_rel_must_exist(relid: u32) -> u32;
    pub(crate) fn bm25a_relid_is_sift_table(relid: u32) -> bool;
    pub(crate) fn sift_maint_after_seal(index: *mut sift_abi::HostRel, async_ok: bool);
    pub(crate) fn sift_maint_self_promote(index: *mut sift_abi::HostRel);
    pub(crate) fn sift_maint_make_room(index: *mut sift_abi::HostRel) -> bool;
}

/* ---- Typed thin wrappers over canonical `agg_pwt_ffi::pg_sys` / `pg::externs` ---- */

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn AllocSetContextCreateInternal(
    parent: *mut c_void,
    name: *const c_char,
    min_size: usize,
    init_size: usize,
    max_size: usize,
) -> *mut sift_abi::HostMemCtx {
    unsafe {
        crate::pg::server::AllocSetContextCreateInternal(
            parent.cast(),
            name,
            min_size,
            init_size,
            max_size,
        )
        .cast()
    }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn MemoryContextAllocZero(
    context: *mut sift_abi::HostMemCtx,
    size: usize,
) -> *mut c_void {
    unsafe { crate::pg::server::MemoryContextAllocZero(context, size) }
}

#[inline]
pub(crate) unsafe fn palloc(size: usize) -> *mut c_void {
    unsafe { crate::pg::server::MemoryContextAlloc(crate::pg::externs::CurrentMemoryContext, size) }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn makeConst(
    consttype: u32,
    consttypmod: i32,
    constcollid: u32,
    constlen: c_int,
    constvalue: usize,
    constisnull: bool,
    constbyval: bool,
) -> *mut sift_abi::PgNode {
    unsafe {
        crate::pg::server::makeConst(
            consttype,
            consttypmod,
            constcollid,
            constlen,
            constvalue as u64,
            constisnull,
            constbyval,
        )
    }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn makeFuncExpr(
    funcid: u32,
    funcresulttype: u32,
    args: *mut c_void,
    funccollid: u32,
    inputcollid: u32,
    fformat: c_int,
) -> *mut sift_abi::PgNode {
    unsafe {
        crate::pg::server::makeFuncExpr(
            funcid,
            funcresulttype,
            args,
            funccollid,
            inputcollid,
            fformat as u32,
        )
    }
}

#[inline]
pub(crate) unsafe fn shm_mq_send(
    mqh: *mut c_void,
    nbytes: usize,
    data: *const c_void,
    nowait: bool,
    force_flush: bool,
) -> c_int {
    unsafe { crate::pg::server::shm_mq_send(mqh, nbytes, data, nowait, force_flush) as c_int }
}

#[inline]
pub(crate) unsafe fn shm_mq_receive(
    mqh: *mut c_void,
    nbytesp: *mut usize,
    datap: *mut *mut c_void,
    nowait: bool,
) -> c_int {
    unsafe { crate::pg::server::shm_mq_receive(mqh, nbytesp, datap, nowait) as c_int }
}

/// Unpacks a PostgreSQL 5-character SQLSTATE code into a `palloc`'d NUL-terminated string.
#[inline]
pub(crate) unsafe fn unpack_sql_state(sql_state: c_int) -> *mut c_char {
    let mut code = sql_state as u32;
    let buf = unsafe { palloc(6) }.cast::<u8>();
    for i in 0..5 {
        unsafe { *buf.add(i) = ((code & 0x3F) as u8).wrapping_add(b'0') };
        code >>= 6;
    }
    unsafe { *buf.add(5) = 0 };
    buf.cast()
}

#[inline]
pub(crate) unsafe fn sift_rel_must_exist(relid: u32) -> u32 {
    unsafe { bm25a_rel_must_exist(relid) }
}

#[inline]
pub(crate) unsafe fn sift_relid_is_sift_table(relid: u32) -> bool {
    unsafe { bm25a_relid_is_sift_table(relid) }
}

#[inline]
pub(crate) unsafe fn sift_vacuum_delay_point() {
    unsafe { vacuum_delay_point(false) };
}

/// Runs a Copy-only closure inside C `SIFT_HOST_TRY` (`bm25a_call_try`).
#[inline]
pub(crate) fn pg_try<T>(f: impl FnMut() -> T) -> Result<T, SiftError> {
    guarded_call(f)
}
