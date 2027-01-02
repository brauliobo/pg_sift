use super::{Datum, List, Node, Oid, Relation, TupleDesc};
use core::ffi::{c_char, c_int};

of_live! {
    RelationGetRelid(relation: Relation) -> Oid => (*relation).rd_id;
    RelationGetDescr(relation: Relation) -> TupleDesc => (*relation).rd_att;
    RelationGetRelationName(relation: Relation) -> *const c_char => (&raw const (*(*relation).rd_rel).relname.data).cast();
    RelationGetNumberOfAttributes(relation: Relation) -> i16 => (*(*relation).rd_rel).relnatts;
}

unsafe extern "C-unwind" {
    /// # Safety
    /// `index` must be open. Can raise an error.
    #[link_name = "sift_shim_count_index_scan"]
    pub fn pgstat_count_index_scan(index: Relation);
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
}
