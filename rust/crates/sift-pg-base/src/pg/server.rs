//! PostgreSQL server symbols (and two C page shims) shared by `sift-ffi` and `sift-pg-*` crates.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{
    HostMemCtx, HostRel, HostSlot, PgBitmapset, PgExplainState, PgExprContext, PgList, PgNode,
    PgTupleDesc,
};

unsafe extern "C" {
    pub fn AllocSetContextCreateInternal(
        parent: *mut HostMemCtx,
        name: *const c_char,
        min_sz: usize,
        init_sz: usize,
        max_sz: usize,
    ) -> *mut HostMemCtx;
    pub fn BufFileReadExact(bf: *mut c_void, ptr: *mut c_void, sz: usize);
    pub fn BufFileSeek(bf: *mut c_void, fileno: c_int, off: i64, whence: c_int) -> c_int;
    pub fn BufFileWrite(bf: *mut c_void, ptr: *const c_void, sz: usize);
    pub fn ChangeVarNodes(node: *mut c_void, rt_index: c_int, new_index: c_int, sub: c_int);
    pub fn CreateExprContext(estate: *mut sift_abi::PgExecutorState) -> *mut PgExprContext;
    pub fn CreateTemplateTupleDesc(natts: c_int) -> *mut PgTupleDesc;
    pub fn ExecDropSingleTupleTableSlot(sl: *mut HostSlot);
    pub fn ExplainPropertyBool(label: *const c_char, val: bool, es: *mut PgExplainState);
    pub fn ExplainPropertyInteger(
        label: *const c_char,
        unit: *const c_char,
        val: i64,
        es: *mut PgExplainState,
    );
    pub fn ExplainPropertyList(label: *const c_char, data: *mut c_void, es: *mut PgExplainState);
    pub fn ExplainPropertyText(label: *const c_char, val: *const c_char, es: *mut PgExplainState);
    pub fn FileSetDeleteAll(fs: *mut c_void);
    pub fn FileSetInit(fs: *mut c_void);
    pub fn FreeExprContext(ec: *mut PgExprContext, is_commit: bool);
    pub fn MakeSingleTupleTableSlot(td: *mut PgTupleDesc, ops: *const c_void) -> *mut HostSlot;
    pub fn MemoryContextAlloc(cx: *mut HostMemCtx, sz: usize) -> *mut c_void;
    pub fn MemoryContextAllocAligned(
        cx: *mut HostMemCtx,
        sz: usize,
        al: usize,
        flags: c_int,
    ) -> *mut c_void;
    pub fn MemoryContextAllocZero(cx: *mut HostMemCtx, sz: usize) -> *mut c_void;
    pub fn TupleDescInitEntry(
        td: *mut PgTupleDesc,
        attno: i16,
        name: *const c_char,
        oid: u32,
        typmod: i32,
        attdim: c_int,
    );
    pub fn add_path(parent_rel: *mut c_void, new_path: *mut c_void);
    pub fn bms_add_member(a: *mut PgBitmapset, x: c_int) -> *mut PgBitmapset;
    pub fn contain_subplans(clause: *mut PgNode) -> bool;
    pub fn contain_volatile_functions(clause: *mut PgNode) -> bool;
    pub fn copyObjectImpl(from: *const PgNode) -> *mut PgNode;
    pub fn cstring_to_text_with_len(s: *const c_char, len: c_int) -> *mut c_void;
    pub fn equal(a: *const PgNode, b: *const PgNode) -> bool;
    pub fn estimate_num_groups(
        root: *mut c_void,
        group_exprs: *mut c_void,
        input_rows: f64,
        pgset: *mut *mut c_void,
        estinfo: *mut c_void,
    ) -> f64;
    pub fn exprCollation(expr: *const PgNode) -> u32;
    pub fn exprType(expr: *const PgNode) -> u32;
    pub fn fmgr_info(fnoid: u32, finfo: *mut c_void);
    pub fn get_commutator(opno: u32) -> u32;
    pub fn get_func_namespace(fnoid: u32) -> u32;
    pub fn get_sortgroupclause_expr(sgc: *mut c_void, tlist: *mut c_void) -> *mut PgNode;
    pub fn get_typlenbyval(typid: u32, len: *mut i16, byval: *mut bool);
    pub fn index_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn lappend(list: *mut PgList, datum: *mut c_void) -> *mut PgList;
    pub fn lappend_int(list: *mut PgList, datum: c_int) -> *mut PgList;
    pub fn list_concat(a: *mut PgList, b: *const PgList) -> *mut PgList;
    pub fn list_concat_copy(a: *const PgList, b: *const PgList) -> *mut PgList;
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
    ) -> *mut PgNode;
    pub fn makeFuncExpr(
        funcid: u32,
        rettype: u32,
        args: *mut c_void,
        funccollid: u32,
        inputcollid: u32,
        fformat: u32,
    ) -> *mut PgNode;
    pub fn pg_verifymbstr(mbstr: *const c_char, len: c_int, noError: bool) -> bool;
    pub fn pull_var_clause(node: *mut PgNode, flags: c_int) -> *mut PgList;
    pub fn relation_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn shm_mq_attach(mq: *mut c_void, seg: *mut c_void, bgwh: *mut c_void) -> *mut c_void;
    pub fn shm_mq_create(addr: *mut c_void, sz: usize) -> *mut c_void;
    pub fn shm_mq_receive(
        mqh: *mut c_void,
        nbytesp: *mut usize,
        datap: *mut *mut c_void,
        nowait: bool,
    ) -> u32;
    pub fn shm_mq_send(
        mqh: *mut c_void,
        nbytes: usize,
        data: *const c_void,
        nowait: bool,
        force_flush: bool,
    ) -> u32;
    pub fn shm_mq_set_receiver(mq: *mut c_void, proc: *mut c_void);
    pub fn shm_mq_set_sender(mq: *mut c_void, proc: *mut c_void);
    pub fn sift_page_edit_end(index: *mut HostRel, e: *mut c_void, n: c_int);
    pub fn table_open(relid: u32, lock: c_int) -> *mut HostRel;
    pub fn table_slot_create(rel: *mut HostRel, reg: *mut *mut c_void) -> *mut HostSlot;
}
