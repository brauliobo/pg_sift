//! Verified PostgreSQL server `extern "C"` symbols called exclusively inside
//! `SIFT_HOST_TRY` (`guarded_call`), eliminating ~1,500 LOC of trivial C leaf wrappers.

use core::ffi::{c_char, c_int, c_void};

use sift_host::SiftError;

pub(crate) use sift_abi::pg::BYTEAOID;

pub(crate) use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO, TIDOID,
};
pub(crate) use crate::agg_pwt_ffi::pg_sys::{
    BufFileReadExact, BufFileSeek, ChangeVarNodes, CreateExprContext, CreateTemplateTupleDesc,
    ExecDropSingleTupleTableSlot, ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, FileSetDeleteAll, FileSetInit, FreeExprContext, MakeSingleTupleTableSlot,
    TupleDescInitEntry, add_path, bms_add_member, bms_is_member, contain_subplans,
    contain_volatile_functions, copyObjectImpl, create_gather_path, cstring_to_text_with_len,
    equal, estimate_num_groups, exprCollation, exprType, fmgr_info, get_commutator,
    get_func_namespace, get_sortgroupclause_expr, get_typlenbyval, index_open, lappend,
    lappend_int, list_concat, list_concat_copy, list_copy, list_copy_head, list_member,
    pull_var_clause, relation_open, shm_mq_attach, shm_mq_create, shm_mq_set_receiver,
    shm_mq_set_sender, table_open, table_slot_create,
};
pub(crate) use crate::agg_pwt_ffi::sift_externs::sift_agg_refuse;
pub(crate) use crate::bm25::consts::SIFT_SEG_WBUF_SEALED;
use crate::bm25::pg_a::guarded_call;
#[cfg(feature = "testing")]
pub(crate) use crate::pg::externs::MemoryContextMemAllocated;
pub(crate) use crate::pg::externs::{
    BufferGetBlockNumber, ConditionalLockPage, FreeErrorData, FreeExecutorState,
    GetCurrentSubTransactionId, GetCurrentTimestamp, GetUserId, IndexGetRelation,
    MemoryContextDelete, RecoveryInProgress, UnlockPage, UnlockReleaseBuffer, bms_is_subset,
    bms_next_member, get_element_type, get_func_name, get_op_opfamily_strategy, get_opclass_family,
    get_rel_name, get_rel_relkind, index_close, pfree, pgstat_progress_parallel_incr_param,
    pgstat_progress_update_multi_param, pgstat_progress_update_param, relation_close, table_close,
    try_relation_open,
};
pub(crate) use crate::r3_f1_ct_ffi::f1_host::pg_verifymbstr;
pub(crate) use crate::r3_tbl2_ffi::lock_esc::GetCurrentTransactionId;
pub(crate) use crate::sys::runtime::spool::sift_spool_arena_init;

pub(crate) const ACL_SELECT: u64 = 1 << 1;
pub(crate) const RELKIND_HAS_STORAGE_I: u8 = b'i';
pub(crate) const BYTEA_LESS_OP: u32 = 1957;
pub(crate) const TUPLESORT_RANDOMACCESS: c_int = 1;

unsafe extern "C" {
    /* Lists & nodes */
    pub(crate) fn lappend_oid(list: *mut c_void, datum: u32) -> *mut c_void;
    pub(crate) fn list_append_unique(list: *mut c_void, datum: *mut c_void) -> *mut c_void;
    pub(crate) fn list_concat_unique(list1: *mut c_void, list2: *const c_void) -> *mut c_void;
    pub(crate) fn list_delete_ptr(list: *mut c_void, datum: *mut c_void) -> *mut c_void;
    pub(crate) fn list_truncate(list: *mut c_void, new_size: c_int) -> *mut c_void;

    /* Bitmapsets */
    pub(crate) fn bms_overlap(a: *const c_void, b: *const c_void) -> bool;
    pub(crate) fn bms_membership(a: *const c_void) -> c_int;
    pub(crate) fn bms_singleton_member(a: *const c_void) -> c_int;

    /* Expr / AST / Catalog / Planner */
    pub(crate) fn makeTargetEntry(
        expr: *mut c_void,
        resno: i16,
        resname: *mut c_char,
        resjunk: bool,
    ) -> *mut c_void;
    pub(crate) fn tlist_member(node: *mut c_void, targetlist: *mut c_void) -> *mut c_void;
    pub(crate) fn strip_implicit_coercions(node: *mut c_void) -> *mut c_void;
    pub(crate) fn get_negator(opno: u32) -> u32;
    pub(crate) fn GetDefaultOpClass(type_id: u32, am_id: u32) -> u32;
    pub(crate) fn get_opfamily_member(
        opfamily: u32,
        lefttype: u32,
        righttype: u32,
        strategy: i16,
    ) -> u32;
    pub(crate) fn contain_var_clause(node: *mut c_void) -> bool;
    pub(crate) fn contain_leaked_vars(clause: *mut c_void) -> bool;
    pub(crate) fn restriction_is_securely_promotable(
        restrictinfo: *mut c_void,
        rel: *mut c_void,
    ) -> bool;
    pub(crate) fn adjust_appendrel_attrs_multilevel(
        root: *mut c_void,
        node: *mut c_void,
        childrel: *mut c_void,
        parentrel: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn pull_varnos(root: *mut c_void, node: *mut c_void) -> *mut c_void;
    pub(crate) fn clauselist_selectivity(
        root: *mut c_void,
        clauses: *mut c_void,
        var_relid: c_int,
        jointype: c_int,
        sjinfo: *mut c_void,
    ) -> f64;
    pub(crate) fn estimate_array_length(root: *mut c_void, arrayexpr: *mut c_void) -> f64;
    pub(crate) fn clamp_row_est(nrows: f64) -> f64;
    pub(crate) fn extract_actual_clauses(
        restrictinfo_list: *mut c_void,
        pseudoconstant: bool,
    ) -> *mut c_void;
    pub(crate) fn add_partial_path(parent_rel: *mut c_void, new_path: *mut c_void);
    pub(crate) fn compute_parallel_worker(
        rel: *mut c_void,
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
    pub(crate) fn get_atttypetypmodcoll(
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
    ) -> *mut c_void;
    pub(crate) fn make_opclause(
        opno: u32,
        opresulttype: u32,
        opretset: bool,
        leftop: *mut c_void,
        rightop: *mut c_void,
        opcollid: u32,
        inputcollid: u32,
    ) -> *mut c_void;
    pub(crate) fn set_opfuncid(opexpr: *mut c_void);
    pub(crate) fn clause_selectivity(
        root: *mut c_void,
        clause: *mut c_void,
        var_relid: c_int,
        jointype: c_int,
        sjinfo: *mut c_void,
    ) -> f64;
    pub(crate) fn bm25_pg_start_xact_cmd();
    pub(crate) fn GetAccessStrategy(btype: c_int) -> *mut c_void;
    pub(crate) fn pg_detoast_datum_packed(datum: *mut c_void) -> *mut c_void;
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
    pub(crate) fn BuildIndexInfo(index: *mut c_void) -> *mut c_void;
    pub(crate) fn RelationGetNumberOfBlocksInFork(rel: *mut c_void, fork: c_int) -> u32;
    pub(crate) fn create_empty_pathtarget() -> *mut c_void;
    pub(crate) fn add_column_to_pathtarget(
        target: *mut c_void,
        expr: *mut c_void,
        sortgroupref: u32,
    );
    pub(crate) fn set_pathtarget_cost_width(root: *mut c_void, target: *mut c_void);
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
    pub(crate) fn CopyErrorData() -> *mut c_void;
    pub(crate) fn FlushErrorState();
    pub(crate) fn AbortCurrentTransaction();
    pub(crate) fn SearchSysCache3(
        cache_id: c_int,
        key1: usize,
        key2: usize,
        key3: usize,
    ) -> *mut c_void;
    pub(crate) fn ReleaseSysCache(tuple: *mut c_void);
    pub(crate) fn LockTuple(relation: *mut c_void, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn UnlockTuple(relation: *mut c_void, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn SpeculativeInsertionWait(xid: u32, token: u32);
    pub(crate) fn XactLockTableWait(xid: u32, rel: *mut c_void, ctid: *mut c_void, oper: c_int);
    pub(crate) fn getTypeOutputInfo(typid: u32, typ_output: *mut u32, typ_is_varlena: *mut bool);
    pub(crate) fn fmgr_info_cxt(function_id: u32, finfo: *mut c_void, mcxt: *mut c_void);
    pub(crate) fn OutputFunctionCall(flinfo: *mut c_void, val: usize) -> *mut c_char;
    pub(crate) fn OidOutputFunctionCall(function_id: u32, val: usize) -> *mut c_char;
    pub(crate) fn check_enable_rls(relid: u32, check_as_user: u32, no_error: bool) -> c_int;
    pub(crate) fn pg_class_aclcheck(table_oid: u32, roleid: u32, mode: u64) -> c_int;
    pub(crate) fn pg_mbcliplen(mbstr: *const c_char, len: c_int, limit: c_int) -> c_int;
    pub(crate) fn shm_mq_detach(mqh: *mut c_void);
    pub(crate) fn vacuum_delay_point(is_analyze: bool);
    pub(crate) fn tuplestore_putvalues(
        state: *mut c_void,
        tdesc: *mut c_void,
        values: *mut usize,
        isnull: *mut bool,
    );
    pub(crate) fn find_all_inheritors(
        parentrelId: u32,
        lockmode: c_int,
        numparents: *mut *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn pull_vars_of_level(node: *mut c_void, levelsup: c_int) -> *mut c_void;
    pub(crate) fn try_index_open(relation_id: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn CreateExecutorState() -> *mut c_void;
    pub(crate) fn ExplainPropertyFloat(
        qlabel: *const c_char,
        unit: *const c_char,
        value: f64,
        ndigits: c_int,
        es: *mut c_void,
    );
    pub(crate) fn ExecEndNode(node: *mut c_void);
    pub(crate) fn FreeTupleDesc(tupdesc: *mut c_void);
    pub(crate) fn tuplesort_begin_heap(
        tup_desc: *mut c_void,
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
    pub(crate) fn tuplesort_puttupleslot(state: *mut c_void, slot: *mut c_void);
    pub(crate) fn tuplesort_gettupleslot(
        state: *mut c_void,
        forward: bool,
        copy: bool,
        slot: *mut c_void,
        abbrev: *mut usize,
    ) -> bool;
    pub(crate) fn tuplestore_begin_heap(
        random_access: bool,
        inter_xact: bool,
        max_kbytes: c_int,
    ) -> *mut c_void;
    pub(crate) fn tuplestore_puttupleslot(state: *mut c_void, slot: *mut c_void);
    pub(crate) fn tuplestore_rescan(state: *mut c_void);
    pub(crate) fn tuplestore_end(state: *mut c_void);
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
    pub(crate) fn aclcheck_error(aclerr: c_int, objtype: c_int, objectname: *const c_char);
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
    pub(crate) fn tuplesort_performsort(state: *mut c_void);
    pub(crate) fn tuplesort_end(state: *mut c_void);
    pub(crate) fn InitMaterializedSRF(fcinfo: *mut c_void, flags: u32);
    pub(crate) fn PredicateLockRelation(rel: *mut c_void, snap: *mut c_void);
    pub(crate) fn GetActiveSnapshot() -> *mut c_void;
    pub(crate) fn GetTransactionSnapshot() -> *mut c_void;
    pub(crate) fn PushActiveSnapshot(snap: *mut c_void);
    pub(crate) fn get_opfamily_proc(
        opfamily: u32,
        lefttype: u32,
        righttype: u32,
        procnum: i16,
    ) -> u32;
    pub(crate) fn get_typlenbyvalalign(
        typid: u32,
        typlen: *mut i16,
        typbyval: *mut bool,
        typalign: *mut c_char,
    );
    pub(crate) fn cstring_to_text(s: *const c_char) -> *mut c_void;
    pub(crate) fn compute_bitmap_pages(
        root: *mut c_void,
        baserel: *mut c_void,
        bitmapqual: *mut c_void,
        loop_count: f64,
        cost: *mut f64,
        tuple: *mut f64,
    ) -> f64;
    pub(crate) fn cost_bitmap_tree_node(path: *mut c_void, cost: *mut f64, selec: *mut f64);
    pub(crate) fn tbm_calculate_entries(maxbytes: usize) -> i64;
    pub(crate) fn sift_agg_adaptive_branch(root: *mut c_void) -> c_int;

    /* Non-Rust C helpers in sibling host_pg files (NOT exported by sift-ffi) */
    pub(crate) fn sift_attr_datum(typid: u32, d: usize) -> i64;
    pub(crate) fn bm25a_rel_must_exist(relid: u32) -> u32;
    pub(crate) fn bm25a_relid_is_sift_table(relid: u32) -> bool;
    pub(crate) fn sift_agg_semi_paths(
        rt: *mut c_void,
        jr: *mut c_void,
        ore: *mut c_void,
        ire: *mut c_void,
        jt: c_int,
        ex: *mut c_void,
    );
    pub(crate) fn sift_maint_after_seal(index: *mut c_void, async_ok: bool);
    pub(crate) fn sift_maint_self_promote(index: *mut c_void);
    pub(crate) fn sift_maint_make_room(index: *mut c_void) -> bool;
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
) -> *mut c_void {
    unsafe {
        crate::agg_pwt_ffi::pg_sys::AllocSetContextCreateInternal(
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
pub(crate) unsafe fn MemoryContextAllocZero(context: *mut c_void, size: usize) -> *mut c_void {
    unsafe { crate::agg_pwt_ffi::pg_sys::MemoryContextAllocZero(context.cast(), size) }
}

#[inline]
pub(crate) unsafe fn palloc(size: usize) -> *mut c_void {
    unsafe {
        crate::agg_pwt_ffi::pg_sys::MemoryContextAlloc(
            crate::pg::externs::CurrentMemoryContext.cast(),
            size,
        )
    }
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
) -> *mut c_void {
    unsafe {
        crate::agg_pwt_ffi::pg_sys::makeConst(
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
) -> *mut c_void {
    unsafe {
        crate::agg_pwt_ffi::pg_sys::makeFuncExpr(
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
    unsafe {
        crate::agg_pwt_ffi::pg_sys::shm_mq_send(mqh, nbytes, data, nowait, force_flush) as c_int
    }
}

#[inline]
pub(crate) unsafe fn shm_mq_receive(
    mqh: *mut c_void,
    nbytesp: *mut usize,
    datap: *mut *mut c_void,
    nowait: bool,
) -> c_int {
    unsafe { crate::agg_pwt_ffi::pg_sys::shm_mq_receive(mqh, nbytesp, datap, nowait) as c_int }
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
