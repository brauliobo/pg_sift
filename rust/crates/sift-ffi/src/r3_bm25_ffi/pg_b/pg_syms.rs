//! Verified PostgreSQL server `extern "C"` symbols called exclusively inside
//! `SIFT_HOST_TRY` (`guarded_call`), eliminating ~1,500 LOC of trivial C leaf wrappers.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::r3_bm25_ffi::pg_a::guarded_call;

pub(crate) const ACCESS_SHARE_LOCK: c_int = 1;
pub(crate) const ROW_EXCLUSIVE_LOCK: c_int = 3;
pub(crate) const EXCLUSIVE_LOCK: c_int = 7;
pub(crate) const ACL_SELECT: u64 = 1 << 1;
pub(crate) const RELKIND_HAS_STORAGE_I: u8 = b'i';
pub(crate) const BYTEAOID: u32 = 17;
pub(crate) const TIDOID: u32 = 27;
pub(crate) const BYTEA_LESS_OP: u32 = 1957;
pub(crate) const TUPLESORT_RANDOMACCESS: c_int = 1;
pub(crate) const SIFT_MAINT_LOCK_BLKNO: u32 = 0xFFFF_FFFE;
pub(crate) const SIFT_SEG_WBUF_SEALED: u8 = 2;

unsafe extern "C" {
    /* Lists & nodes */
    pub(crate) fn lappend(list: *mut c_void, datum: *mut c_void) -> *mut c_void;
    pub(crate) fn lappend_int(list: *mut c_void, datum: c_int) -> *mut c_void;
    pub(crate) fn lappend_oid(list: *mut c_void, datum: u32) -> *mut c_void;
    pub(crate) fn list_append_unique(list: *mut c_void, datum: *mut c_void) -> *mut c_void;
    pub(crate) fn list_concat(list1: *mut c_void, list2: *const c_void) -> *mut c_void;
    pub(crate) fn list_concat_unique(list1: *mut c_void, list2: *const c_void) -> *mut c_void;
    pub(crate) fn list_member(list: *const c_void, datum: *const c_void) -> bool;
    pub(crate) fn list_delete_ptr(list: *mut c_void, datum: *mut c_void) -> *mut c_void;
    pub(crate) fn list_copy(oldlist: *const c_void) -> *mut c_void;
    pub(crate) fn list_copy_head(oldlist: *const c_void, len: c_int) -> *mut c_void;
    pub(crate) fn list_truncate(list: *mut c_void, new_size: c_int) -> *mut c_void;
    pub(crate) fn copyObjectImpl(from: *const c_void) -> *mut c_void;
    pub(crate) fn equal(a: *const c_void, b: *const c_void) -> bool;

    /* Bitmapsets */
    pub(crate) fn bms_is_member(x: c_int, a: *const c_void) -> bool;
    pub(crate) fn bms_is_subset(a: *const c_void, b: *const c_void) -> bool;
    pub(crate) fn bms_overlap(a: *const c_void, b: *const c_void) -> bool;
    pub(crate) fn bms_add_member(a: *mut c_void, x: c_int) -> *mut c_void;
    pub(crate) fn bms_membership(a: *const c_void) -> c_int;
    pub(crate) fn bms_singleton_member(a: *const c_void) -> c_int;
    pub(crate) fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int;

    /* Expr / AST / Catalog / Planner */
    pub(crate) fn makeConst(
        consttype: u32,
        consttypmod: i32,
        constcollid: u32,
        constlen: c_int,
        constvalue: usize,
        constisnull: bool,
        constbyval: bool,
    ) -> *mut c_void;
    pub(crate) fn makeTargetEntry(
        expr: *mut c_void,
        resno: i16,
        resname: *mut c_char,
        resjunk: bool,
    ) -> *mut c_void;
    pub(crate) fn tlist_member(node: *mut c_void, targetlist: *mut c_void) -> *mut c_void;
    pub(crate) fn strip_implicit_coercions(node: *mut c_void) -> *mut c_void;
    pub(crate) fn get_element_type(typid: u32) -> u32;
    pub(crate) fn get_commutator(opno: u32) -> u32;
    pub(crate) fn get_negator(opno: u32) -> u32;
    pub(crate) fn GetDefaultOpClass(type_id: u32, am_id: u32) -> u32;
    pub(crate) fn get_opclass_family(opclass: u32) -> u32;
    pub(crate) fn get_op_opfamily_strategy(opno: u32, opfamily: u32) -> c_int;
    pub(crate) fn get_opfamily_member(
        opfamily: u32,
        lefttype: u32,
        righttype: u32,
        strategy: i16,
    ) -> u32;
    pub(crate) fn contain_volatile_functions(clause: *mut c_void) -> bool;
    pub(crate) fn contain_var_clause(node: *mut c_void) -> bool;
    pub(crate) fn contain_subplans(clause: *mut c_void) -> bool;
    pub(crate) fn contain_leaked_vars(clause: *mut c_void) -> bool;
    pub(crate) fn exprType(expr: *const c_void) -> u32;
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
    pub(crate) fn estimate_num_groups(
        root: *mut c_void,
        group_exprs: *mut c_void,
        input_rows: f64,
        pgset: *mut *mut c_void,
        estinfo: *mut c_void,
    ) -> f64;
    pub(crate) fn clamp_row_est(nrows: f64) -> f64;
    pub(crate) fn extract_actual_clauses(
        restrictinfo_list: *mut c_void,
        pseudoconstant: bool,
    ) -> *mut c_void;
    pub(crate) fn add_path(parent_rel: *mut c_void, new_path: *mut c_void);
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
    pub(crate) fn get_func_name(funcid: u32) -> *mut c_char;
    pub(crate) fn get_func_namespace(funcid: u32) -> u32;
    pub(crate) fn get_namespace_oid(nspname: *const c_char, missing_ok: bool) -> u32;
    pub(crate) fn get_rel_name(relid: u32) -> *mut c_char;
    pub(crate) fn get_typlenbyval(typid: u32, typlen: *mut i16, typbyval: *mut bool);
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
    pub(crate) fn pull_var_clause(node: *mut c_void, flags: c_int) -> *mut c_void;
    pub(crate) fn list_concat_copy(list1: *const c_void, list2: *const c_void) -> *mut c_void;
    pub(crate) fn StartTransactionCommand();
    pub(crate) fn SetCurrentStatementStartTimestamp();
    pub(crate) fn GetAccessStrategy(btype: c_int) -> *mut c_void;
    pub(crate) fn AllocSetContextCreateInternal(
        parent: *mut c_void,
        name: *const c_char,
        min_size: usize,
        init_size: usize,
        max_size: usize,
    ) -> *mut c_void;
    pub(crate) fn SharedFileSetAttach(fileset: *mut c_void, seg: *mut c_void);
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
    pub(crate) fn index_open(relid: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn index_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn table_open(relid: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn table_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn try_relation_open(relid: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn relation_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn IndexGetRelation(index_id: u32, missing_ok: bool) -> u32;
    pub(crate) fn BuildIndexInfo(index: *mut c_void) -> *mut c_void;
    pub(crate) fn RelationGetNumberOfBlocksInFork(rel: *mut c_void, fork: c_int) -> u32;
    pub(crate) fn pg_verifymbstr(mbstr: *const c_char, len: c_int, no_error: bool) -> bool;
    pub(crate) fn unpack_sql_state(sql_state: c_int) -> *mut c_char;
    pub(crate) fn MemoryContextMemAllocated(context: *mut c_void, recurse: bool) -> usize;
    pub(crate) fn create_empty_pathtarget() -> *mut c_void;
    pub(crate) fn add_column_to_pathtarget(
        target: *mut c_void,
        expr: *mut c_void,
        sortgroupref: u32,
    );
    pub(crate) fn set_pathtarget_cost_width(root: *mut c_void, target: *mut c_void);
    pub(crate) fn create_gather_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        target: *mut c_void,
        required_outer: *mut c_void,
        rows: *mut f64,
    ) -> *mut c_void;
    pub(crate) fn mark_partial_aggref(agg: *mut c_void, aggsplit: c_int);
    pub(crate) fn construct_array(
        elems: *mut usize,
        nelems: c_int,
        elmtype: u32,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
    ) -> *mut c_void;
    pub(crate) fn exprCollation(expr: *const c_void) -> u32;
    pub(crate) fn UnlockReleaseBuffer(buffer: i32);
    pub(crate) fn ConditionalLockPage(rel: *mut c_void, blkno: u32, lockmode: c_int) -> bool;
    pub(crate) fn UnlockPage(rel: *mut c_void, blkno: u32, lockmode: c_int);
    pub(crate) fn CommitTransactionCommand();
    pub(crate) fn PopActiveSnapshot();
    pub(crate) fn FreeErrorData(edata: *mut c_void);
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
    pub(crate) fn BufFileSeek(file: *mut c_void, fileno: c_int, offset: i64, whence: c_int)
    -> c_int;
    pub(crate) fn BufFileReadExact(file: *mut c_void, ptr: *mut c_void, size: usize);
    pub(crate) fn ExecDropSingleTupleTableSlot(slot: *mut c_void);
    pub(crate) fn FreeExecutorState(estate: *mut c_void);
    pub(crate) fn LockTuple(relation: *mut c_void, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn UnlockTuple(relation: *mut c_void, tid: *mut c_void, lockmode: c_int);
    pub(crate) fn SpeculativeInsertionWait(xid: u32, token: u32);
    pub(crate) fn XactLockTableWait(
        xid: u32,
        rel: *mut c_void,
        ctid: *mut c_void,
        oper: c_int,
    );
    pub(crate) fn getTypeOutputInfo(typid: u32, typ_output: *mut u32, typ_is_varlena: *mut bool);
    pub(crate) fn fmgr_info_cxt(function_id: u32, finfo: *mut c_void, mcxt: *mut c_void);
    pub(crate) fn OutputFunctionCall(flinfo: *mut c_void, val: usize) -> *mut c_char;
    pub(crate) fn OidOutputFunctionCall(function_id: u32, val: usize) -> *mut c_char;
    pub(crate) fn check_enable_rls(relid: u32, check_as_user: u32, no_error: bool) -> c_int;
    pub(crate) fn pg_class_aclcheck(table_oid: u32, roleid: u32, mode: u64) -> c_int;
    pub(crate) fn GetUserId() -> u32;
    pub(crate) fn pg_mbcliplen(mbstr: *const c_char, len: c_int, limit: c_int) -> c_int;
    pub(crate) fn pgstat_progress_update_param(index: c_int, val: i64);
    pub(crate) fn pgstat_progress_parallel_incr_param(index: c_int, incr: i64);
    pub(crate) fn pgstat_progress_update_multi_param(
        nparam: c_int,
        index: *const c_int,
        val: *const i64,
    );
    pub(crate) fn FileSetInit(fileset: *mut c_void);
    pub(crate) fn FileSetDeleteAll(fileset: *mut c_void);
    pub(crate) fn shm_mq_create(mq: *mut c_void, size: usize) -> *mut c_void;
    pub(crate) fn shm_mq_set_receiver(mq: *mut c_void, proc: *mut c_void);
    pub(crate) fn shm_mq_set_sender(mq: *mut c_void, proc: *mut c_void);
    pub(crate) fn shm_mq_attach(
        mq: *mut c_void,
        seg: *mut c_void,
        handle: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn shm_mq_send(
        mqh: *mut c_void,
        nbytes: usize,
        data: *const c_void,
        nowait: bool,
        force_flush: bool,
    ) -> c_int;
    pub(crate) fn shm_mq_receive(
        mqh: *mut c_void,
        nbytesp: *mut usize,
        datap: *mut *mut c_void,
        nowait: bool,
    ) -> c_int;
    pub(crate) fn shm_mq_detach(mqh: *mut c_void);
    pub(crate) fn makeFuncExpr(
        funcid: u32,
        funcresulttype: u32,
        args: *mut c_void,
        funccollid: u32,
        inputcollid: u32,
        fformat: c_int,
    ) -> *mut c_void;
    pub(crate) fn vacuum_delay_point(is_analyze: bool);
    pub(crate) fn sift_spool_arena_init(arena: *mut c_void, budget: usize);
    pub(crate) fn NewGUCNestLevel() -> c_int;
    pub(crate) fn set_config_option(
        name: *const c_char,
        value: *const c_char,
        context: c_int,
        source: c_int,
        action: c_int,
        change_val: bool,
        elevel: c_int,
        is_reload: bool,
    ) -> c_int;
    pub(crate) fn AtEOXact_GUC(is_commit: bool, nest_level: c_int);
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
    pub(crate) fn get_rel_relkind(relid: u32) -> c_char;
    pub(crate) fn pull_vars_of_level(node: *mut c_void, levelsup: c_int) -> *mut c_void;
    pub(crate) fn ChangeVarNodes(
        node: *mut c_void,
        rt_index: c_int,
        new_index: c_int,
        sublevels_up: c_int,
    );
    pub(crate) fn relation_open(relation_id: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn try_index_open(relation_id: u32, lockmode: c_int) -> *mut c_void;
    pub(crate) fn CreateExecutorState() -> *mut c_void;
    pub(crate) fn table_slot_create(relation: *mut c_void, reglist: *mut *mut c_void)
    -> *mut c_void;
    pub(crate) fn ExplainPropertyText(qlabel: *const c_char, value: *const c_char, es: *mut c_void);
    pub(crate) fn ExplainPropertyInteger(
        qlabel: *const c_char,
        unit: *const c_char,
        value: i64,
        es: *mut c_void,
    );
    pub(crate) fn ExplainPropertyBool(qlabel: *const c_char, value: bool, es: *mut c_void);
    pub(crate) fn ExplainPropertyFloat(
        qlabel: *const c_char,
        unit: *const c_char,
        value: f64,
        ndigits: c_int,
        es: *mut c_void,
    );
    pub(crate) fn ExplainPropertyList(qlabel: *const c_char, data: *mut c_void, es: *mut c_void);
    pub(crate) fn tbm_free(tbm: *mut c_void);
    pub(crate) fn PrefetchBuffer(reln: *mut c_void, fork_num: c_int, block_num: u32);
    pub(crate) fn CreateExprContext(estate: *mut c_void) -> *mut c_void;
    pub(crate) fn FreeExprContext(econtext: *mut c_void, is_commit: bool);
    pub(crate) fn ExecEndNode(node: *mut c_void);
    pub(crate) fn CreateTemplateTupleDesc(natts: c_int) -> *mut c_void;
    pub(crate) fn TupleDescInitEntry(
        desc: *mut c_void,
        attribute_number: i16,
        attribute_name: *const c_char,
        oidtypeid: u32,
        typmod: i32,
        attdim: c_int,
    );
    pub(crate) fn MakeSingleTupleTableSlot(tupdesc: *mut c_void, tts_ops: *const c_void)
    -> *mut c_void;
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
    pub(crate) fn cstring_to_text_with_len(s: *const c_char, len: c_int) -> *mut c_void;
    pub(crate) fn MemoryContextDelete(context: *mut c_void);
    pub(crate) fn MemoryContextAllocZero(context: *mut c_void, size: usize) -> *mut c_void;
    pub(crate) fn palloc0(size: usize) -> *mut c_void;
    pub(crate) fn pfree(pointer: *mut c_void);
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
    pub(crate) fn GetCurrentTimestamp() -> i64;
    pub(crate) fn GetCurrentSubTransactionId() -> u32;
    pub(crate) fn GetCurrentTransactionId() -> u32;
    pub(crate) fn GetTransactionSnapshot() -> *mut c_void;
    pub(crate) fn PushActiveSnapshot(snap: *mut c_void);
    pub(crate) fn RecoveryInProgress() -> bool;
    pub(crate) fn BufferGetBlockNumber(buffer: i32) -> u32;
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
    pub(crate) fn get_sortgroupclause_expr(
        clause: *mut c_void,
        targetlist: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn cstring_to_text(s: *const c_char) -> *mut c_void;
    pub(crate) fn palloc(size: usize) -> *mut c_void;
    pub(crate) fn fmgr_info(function_id: u32, finfo: *mut c_void);
    pub(crate) fn compute_bitmap_pages(
        root: *mut c_void,
        baserel: *mut c_void,
        bitmapqual: *mut c_void,
        loop_count: f64,
        cost: *mut f64,
        tuple: *mut f64,
    ) -> f64;
    pub(crate) fn cost_bitmap_tree_node(
        path: *mut c_void,
        cost: *mut f64,
        selec: *mut f64,
    );
    pub(crate) fn tbm_calculate_entries(maxbytes: usize) -> i64;
    pub(crate) fn sift_agg_adaptive_branch(root: *mut c_void) -> c_int;
    pub(crate) fn sift_agg_refuse(
        arm: *const c_char,
        why: c_int,
        detail: *const c_char,
        scan: f64,
        normal: f64,
    );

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

/// Helper for `pg_op_st` style status-returning execution.
#[inline]
pub(crate) unsafe fn pg_try_st(err: *mut SiftErrBuf, f: impl FnMut()) -> sift_abi::SiftStatus {
    // SAFETY: delegates to `guarded_status`.
    unsafe { crate::r3_bm25_ffi::pg_a::guarded_status(err, f) }
}
