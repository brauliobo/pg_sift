use super::{
    CreateTrigStmt, Datum, HeapTuple, ItemPointerData, LOCKMODE, List, Node, ObjectAddress, Oid, Relation, TupleDesc,
};
use core::ffi::{c_char, c_int, c_long};

of_live! {
    RelationGetRelid(relation: Relation) -> Oid => (*relation).rd_id;
    RelationGetDescr(relation: Relation) -> TupleDesc => (*relation).rd_att;
    RelationGetRelationName(relation: Relation) -> *const c_char => (&raw const (*(*relation).rd_rel).relname.data).cast();
    RelationGetNumberOfAttributes(relation: Relation) -> i16 => (*(*relation).rd_rel).relnatts;
}

/// # Safety
/// `index` must be open. Can raise an error.
#[inline(always)]
pub unsafe fn pgstat_count_index_scan(index: Relation) {
    // SAFETY: caller passes an open relation.
    unsafe {
        if super::table::pgstat_should_count_relation(index) {
            (*(*index).pgstat_info).counts.numscans += 1;
        }
    }
}

unsafe extern "C-unwind" {
    pub fn list_delete_first(list: *mut List) -> *mut List;
    pub fn makeFromExpr(fromlist: *mut List, quals: *mut Node) -> *mut super::FromExpr;
    pub fn makeVarFromTargetEntry(varno: c_int, tle: *mut super::TargetEntry) -> *mut super::Var;
    pub fn op_hashjoinable(opno: Oid, inputtype: Oid) -> bool;
    pub fn match_index_to_operand(operand: *mut Node, indexcol: c_int, index: *mut super::IndexOptInfo) -> bool;
    pub fn numeric_add(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn numeric_uminus(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn textlike(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn texticlike(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn jsonb_object_field_text(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn pg_mb2wchar_with_len(from: *const c_char, to: *mut super::pg_wchar, len: c_int) -> c_int;
    pub fn RE_compile_and_cache(text_re: *mut super::text, cflags: c_int, collation: Oid) -> *mut super::pg_regex_t;
    pub fn str_toupper(buff: *const c_char, nbytes: usize, collid: Oid) -> *mut c_char;
    pub fn CatalogTupleUpdate(heap_rel: Relation, otid: *mut ItemPointerData, tup: HeapTuple);
    pub fn CatalogTupleInsert(heap_rel: Relation, tup: HeapTuple);
    pub fn CatalogTupleDelete(heap_rel: Relation, tid: *mut ItemPointerData);
    pub fn recordDependencyOn(depender: *const ObjectAddress, referenced: *const ObjectAddress, behavior: c_int);
    pub fn recordDependencyOnExpr(depender: *const ObjectAddress, expr: *mut Node, rtable: *mut List, behavior: c_int);
    pub fn deleteDependencyRecordsForSpecific(
        class_id: Oid,
        object_id: Oid,
        dep_type: c_int,
        ref_class_id: Oid,
        ref_object_id: Oid,
    ) -> c_long;
    pub fn CreateTriggerFiringOn(
        stmt: *mut CreateTrigStmt,
        query_string: *const c_char,
        rel_oid: Oid,
        ref_rel_oid: Oid,
        constraint_oid: Oid,
        index_oid: Oid,
        funcoid: Oid,
        parent_trigger_oid: Oid,
        when_clause: *mut Node,
        is_internal: bool,
        in_partition: bool,
        trigger_fires_when: c_char,
    ) -> ObjectAddress;
    pub fn performDeletion(object: *const ObjectAddress, behavior: c_int, flags: c_int);
    pub fn index_set_state_flags(index_id: Oid, action: c_int);
    pub fn heap_create_with_catalog(
        relname: *const c_char,
        relnamespace: Oid,
        reltablespace: Oid,
        relid: Oid,
        reltypeid: Oid,
        reloftypeid: Oid,
        ownerid: Oid,
        accessmtd: Oid,
        tupdesc: TupleDesc,
        cooked_constraints: *mut List,
        relkind: c_char,
        relpersistence: c_char,
        shared_relation: bool,
        mapped_relation: bool,
        oncommit: c_int,
        reloptions: Datum,
        use_user_acl: bool,
        allow_system_table_mods: bool,
        is_internal: bool,
        relrewrite: Oid,
        typaddress: *mut ObjectAddress,
    ) -> Oid;
    pub fn ATExecChangeOwner(relation_oid: Oid, new_owner_id: Oid, recursing: bool, lockmode: LOCKMODE);
    pub fn MemoryContextAllocHuge(context: super::MemoryContext, size: usize) -> *mut core::ffi::c_void;
    pub fn CacheInvalidateHeapTuple(relation: Relation, tuple: HeapTuple, newtuple: HeapTuple);
    pub fn SubTransGetTopmostTransaction(xid: super::TransactionId) -> super::TransactionId;
    pub static mut max_prepared_xacts: c_int;
}
