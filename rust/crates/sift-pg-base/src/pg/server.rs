use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::SiftPageEdit;
use sift_abi::{
    HostCallInfo, HostMemCtx, HostPlannerInfo, HostRel, HostRelOptInfo, HostSlot, HostSnap,
    PgBitmapset, PgDsaArea, PgExecutorState, PgExplainState, PgExprContext, PgList, PgNode,
    PgTupleDesc, SiftErrBuf, SiftStatus,
};
unsafe extern "C" {
    pub fn ActiveSnapshotSet() -> bool;
    pub fn AllocSetContextCreateInternal(
        parent: *mut HostMemCtx,
        name: *const c_char,
        min_sz: usize,
        init_sz: usize,
        max_sz: usize,
    ) -> *mut HostMemCtx;
    pub fn BufFileCreateTemp(inter_xact: bool) -> *mut sift_abi::HostBufFile;
    pub fn BufFileReadExact(bf: *mut sift_abi::HostBufFile, ptr: *mut u8, sz: usize);
    pub fn BufFileSeek(
        bf: *mut sift_abi::HostBufFile,
        fileno: c_int,
        off: i64,
        whence: c_int,
    ) -> c_int;
    pub fn BufFileWrite(bf: *mut sift_abi::HostBufFile, ptr: *const u8, sz: usize);
    pub fn BuildIndexInfo(index: *mut HostRel) -> *mut c_void;
    pub fn ChangeVarNodes(node: *mut PgNode, rt_index: c_int, new_index: c_int, sub: c_int);
    pub fn CreateExecutorState() -> *mut PgExecutorState;
    pub fn CreateExprContext(estate: *mut PgExecutorState) -> *mut PgExprContext;
    pub fn CreateTemplateTupleDesc(natts: c_int) -> *mut PgTupleDesc;
    pub fn ExecDropSingleTupleTableSlot(sl: *mut HostSlot);
    pub fn ExecEndNode(node: *mut PgNode);
    pub fn ExplainPropertyBool(label: *const c_char, val: bool, es: *mut PgExplainState);
    pub fn ExplainPropertyFloat(
        qlabel: *const c_char,
        unit: *const c_char,
        value: f64,
        ndigits: c_int,
        es: *mut PgExplainState,
    );
    pub fn ExplainPropertyInteger(
        label: *const c_char,
        unit: *const c_char,
        val: i64,
        es: *mut PgExplainState,
    );
    pub fn ExplainPropertyUInteger(
        label: *const c_char,
        unit: *const c_char,
        val: u64,
        es: *mut PgExplainState,
    );
    pub fn ExplainPropertyList(label: *const c_char, data: *mut PgList, es: *mut PgExplainState);
    pub fn ExplainPropertyText(label: *const c_char, val: *const c_char, es: *mut PgExplainState);
    pub fn FileSetDeleteAll(fs: *mut sift_abi::handles::FileSet);
    pub fn FileSetInit(fs: *mut sift_abi::handles::FileSet);
    pub fn FreeExprContext(ec: *mut PgExprContext, is_commit: bool);
    pub fn GetActiveSnapshot() -> *mut HostSnap;
    pub fn GetDefaultOpClass(type_id: u32, am_id: u32) -> u32;
    pub fn GetMemoryChunkSpace(p: *mut c_void) -> usize;
    pub fn InitMaterializedSRF(fcinfo: *mut HostCallInfo, flags: u32);
    pub fn MakeSingleTupleTableSlot(
        td: *mut PgTupleDesc,
        ops: *const sift_abi::handles::TupleTableSlotOps,
    ) -> *mut HostSlot;
    pub fn MemoryContextAlloc(cx: *mut HostMemCtx, sz: usize) -> *mut u8;
    pub fn MemoryContextAllocAligned(
        cx: *mut HostMemCtx,
        sz: usize,
        al: usize,
        flags: c_int,
    ) -> *mut u8;
    pub fn MemoryContextAllocZero(cx: *mut HostMemCtx, sz: usize) -> *mut u8;
    pub fn PredicateLockRelation(rel: *mut HostRel, snap: *mut HostSnap);
    pub fn RelationGetNumberOfBlocksInFork(rel: *mut HostRel, fork: c_int) -> u32;
    pub fn TupleDescInitEntry(
        td: *mut PgTupleDesc,
        attno: i16,
        name: *const c_char,
        oid: u32,
        typmod: i32,
        attdim: c_int,
    );
    pub fn WaitForParallelWorkersToAttach(pcxt: *mut sift_abi::handles::ParallelContext);
    pub fn aclcheck_error(aclerr: c_int, objtype: c_int, objectname: *const c_char);
    pub fn add_column_to_pathtarget(target: *mut c_void, expr: *mut PgNode, sortgroupref: u32);
    pub fn add_path(
        parent_rel: *mut sift_abi::HostRelOptInfo,
        new_path: *mut sift_abi::handles::Path,
    );
    pub fn bms_add_member(a: *mut PgBitmapset, x: c_int) -> *mut PgBitmapset;
    pub fn check_enable_rls(relid: u32, check_as_user: u32, no_error: bool) -> c_int;
    pub fn clauselist_selectivity(
        root: *mut HostPlannerInfo,
        clauses: *mut PgList,
        var_relid: c_int,
        jointype: c_int,
        sjinfo: *mut c_void,
    ) -> f64;
    pub fn compute_parallel_worker(
        rel: *mut HostRelOptInfo,
        heap_pages: f64,
        index_pages: f64,
        max_workers: c_int,
    ) -> c_int;
    pub fn contain_subplans(clause: *mut PgNode) -> bool;
    pub fn contain_volatile_functions(clause: *mut PgNode) -> bool;
    pub fn copyObjectImpl(from: *const PgNode) -> *mut PgNode;
    pub fn create_empty_pathtarget() -> *mut c_void;
    pub fn cstring_to_text_with_len(
        s: *const c_char,
        len: c_int,
    ) -> *mut sift_abi::handles::Varlena;
    pub fn dsa_free(area: *mut PgDsaArea, dp: u64);
    pub fn dsa_get_address(area: *mut PgDsaArea, dp: u64) -> *mut c_void;
    pub fn equal(a: *const PgNode, b: *const PgNode) -> bool;
    pub fn estimate_num_groups(
        root: *mut sift_abi::HostPlannerInfo,
        group_exprs: *mut PgList,
        input_rows: f64,
        pgset: *mut *mut PgList,
        estinfo: *mut sift_abi::handles::EstimationInfo,
    ) -> f64;
    pub fn exprCollation(expr: *const PgNode) -> u32;
    pub fn exprType(expr: *const PgNode) -> u32;
    pub fn fmgr_info(fnoid: u32, finfo: *mut sift_abi::handles::FmgrInfo);
    pub fn fmgr_info_cxt(function_id: u32, finfo: *mut c_void, mcxt: *mut HostMemCtx);
    pub fn get_atttypetypmodcoll(
        relid: u32,
        attnum: i16,
        typid: *mut u32,
        typmod: *mut i32,
        collid: *mut u32,
    );
    pub fn get_commutator(opno: u32) -> u32;
    pub fn get_func_namespace(fnoid: u32) -> u32;
    pub fn get_opfamily_proc(opfamily: u32, lefttype: u32, righttype: u32, procnum: i16) -> u32;
    pub fn get_rel_relam(relid: u32) -> u32;
    pub fn get_sortgroupclause_expr(
        sgc: *mut sift_abi::handles::SortGroupClause,
        tlist: *mut PgList,
    ) -> *mut PgNode;
    pub fn get_typlenbyval(typid: u32, len: *mut i16, byval: *mut bool);
    pub fn index_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn lappend(list: *mut PgList, datum: *mut c_void) -> *mut PgList;
    pub fn lappend_int(list: *mut PgList, datum: c_int) -> *mut PgList;
    pub fn lappend_oid(list: *mut PgList, datum: u32) -> *mut PgList;
    pub fn list_concat(a: *mut PgList, b: *const PgList) -> *mut PgList;
    pub fn list_concat_copy(a: *mut PgList, b: *const PgList) -> *mut PgList;
    pub fn list_copy(l: *const PgList) -> *mut PgList;
    pub fn list_copy_head(l: *const PgList, len: c_int) -> *mut PgList;
    pub fn list_member(l: *const PgList, d: *const c_void) -> bool;
    pub fn makeConst(
        consttype: u32,
        consttypmod: i32,
        constcollid: u32,
        constlen: c_int,
        constvalue: u64,
        constisnull: bool,
        constbyval: bool,
    ) -> *mut sift_abi::handles::Const;
    pub fn makeFuncExpr(
        funcid: u32,
        rettype: u32,
        args: *mut PgList,
        funccollid: u32,
        inputcollid: u32,
        fformat: u32,
    ) -> *mut sift_abi::handles::FuncExpr;
    pub fn makeTargetEntry(
        expr: *mut PgNode,
        resno: i16,
        resname: *mut c_char,
        resjunk: bool,
    ) -> *mut PgNode;
    pub fn pg_detoast_datum_packed(datum: *mut c_void) -> *mut c_void;
    pub fn pg_verifymbstr(mbstr: *const c_char, len: c_int, noError: bool) -> bool;
    pub fn pull_var_clause(node: *mut PgNode, flags: c_int) -> *mut PgList;
    pub fn relation_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn set_pathtarget_cost_width(root: *mut HostPlannerInfo, target: *mut c_void);
    pub fn shm_mq_attach(
        mq: *mut sift_abi::handles::ShmMq,
        seg: *mut sift_abi::handles::DsmSegment,
        bgwh: *mut sift_abi::handles::BackgroundWorkerHandle,
    ) -> *mut sift_abi::handles::ShmMqHandle;
    pub fn shm_mq_create(addr: *mut u8, sz: usize) -> *mut sift_abi::handles::ShmMq;
    pub fn shm_mq_receive(
        mqh: *mut sift_abi::handles::ShmMqHandle,
        nbytesp: *mut usize,
        datap: *mut *mut u8,
        nowait: bool,
    ) -> u32;
    pub fn shm_mq_send(
        mqh: *mut sift_abi::handles::ShmMqHandle,
        nbytes: usize,
        data: *const u8,
        nowait: bool,
        force_flush: bool,
    ) -> u32;
    pub fn shm_mq_set_receiver(
        mq: *mut sift_abi::handles::ShmMq,
        proc: *mut sift_abi::handles::PgProc,
    );
    pub fn shm_mq_set_sender(
        mq: *mut sift_abi::handles::ShmMq,
        proc: *mut sift_abi::handles::PgProc,
    );
    pub fn sift_host_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_page_edit_end(index: *mut HostRel, e: *mut SiftPageEdit, n: c_int);
    pub fn sift_r3_mcxt_delete(cx: *mut HostMemCtx);
    pub fn sift_r3_mcxt_reset(cx: *mut HostMemCtx);
    pub fn sift_rs_own(
        cx: *mut HostMemCtx,
        p: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    pub fn sift_vis_nblocks(heap: *mut HostRel) -> u32;
    pub fn table_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn table_slot_create(rel: *mut HostRel, reg: *mut *mut PgList) -> *mut HostSlot;
    pub fn try_index_open(relation_id: u32, lockmode: c_int) -> *mut HostRel;
    pub fn tuplesort_begin_heap(
        tup_desc: *mut PgTupleDesc,
        nkeys: c_int,
        att_nums: *mut i16,
        sort_operators: *mut u32,
        sort_collations: *mut u32,
        nulls_first_flags: *mut bool,
        work_mem: c_int,
        coordinate: *mut c_void,
        sortopt: c_int,
    ) -> *mut sift_abi::handles::Tuplesortstate;
    pub fn tuplesort_end(state: *mut sift_abi::handles::Tuplesortstate);
    pub fn tuplesort_gettupleslot(
        state: *mut sift_abi::handles::Tuplesortstate,
        forward: bool,
        copy: bool,
        slot: *mut HostSlot,
        abbrev: *mut usize,
    ) -> bool;
    pub fn tuplesort_performsort(state: *mut sift_abi::handles::Tuplesortstate);
    pub fn tuplesort_puttupleslot(
        state: *mut sift_abi::handles::Tuplesortstate,
        slot: *mut HostSlot,
    );
    pub fn tuplestore_begin_heap(
        random_access: bool,
        inter_xact: bool,
        max_kbytes: c_int,
    ) -> *mut sift_abi::handles::Tuplestorestate;
    pub fn tuplestore_end(state: *mut sift_abi::handles::Tuplestorestate);
    pub fn tuplestore_puttupleslot(
        state: *mut sift_abi::handles::Tuplestorestate,
        slot: *mut HostSlot,
    );
    pub fn tuplestore_putvalues(
        state: *mut sift_abi::handles::Tuplestorestate,
        tdesc: *mut PgTupleDesc,
        values: *mut usize,
        isnull: *mut bool,
    );
}
