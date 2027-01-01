use crate::planner_maintenance::{host, pg_syms as pg};
use core::ffi::c_void;
use core::ptr;
use pg::pg_try;
pub(crate) use sift_bm25::plan_ast_consts::*;
use sift_host::SiftError;
pub(crate) use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
pub(crate) use sift_pg_base::pg::planner::live as plan_live;
use sift_pg_base::sys::pg_layout;

pub(crate) type PlanRoot<'a> = PgRef<'a, sift_pg_sys::pg::PlannerInfo>;
pub(crate) type PlanRel<'a> = PgRef<'a, sift_pg_sys::pg::RelOptInfo>;
pub(crate) type PlanIndex<'a> = PgRef<'a, sift_pg_sys::pg::IndexOptInfo>;
pub(crate) type PlanNode<'a> = PgRef<'a, sift_pg_sys::pg::Node>;
pub(crate) type PlanList<'a> = PgListRef<'a, sift_pg_sys::pg::Node>;
pub(crate) type PlanStmt<'a> = PgRef<'a, sift_pg_sys::pg::PlannedStmt>;
pub(crate) type PlanQuery<'a> = PgRef<'a, sift_pg_sys::pg::Query>;
pub(crate) type PlanSet<'a> = PgSet<'a>;

#[inline(always)]
pub(crate) fn opt_node_ptr(n: Option<PlanNode<'_>>) -> *mut sift_abi::PgNode {
    sift_pg_base::pg::borrow::PgRefOpt::as_ptr(n).cast()
}
/* ---- Normalized PG NodeTag discriminants ---- */
/* ---- CustomScan / CustomPath private slot indices ---- */
pub(crate) use crate::consts::{SIFT_ATTR_MAXCOLS, SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED};
/* ---- PG OID / Strategy / Enum constants ---- */
pub(crate) use crate::seg_abi::{SIFT_AT_EQ, SIFT_AT_ISNULL, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_AT_NOTNULL};
pub(crate) use host::{catalog as catalog_oids, settings as planner_globals};
pub(crate) use host::{idx_info, index_clause_info, node_info as node_inspect, root_info};
pub(crate) use host::{
    list_int_at, list_iter, list_len, list_oid_first, list_pair, list_ptr_at, list_set_nth, list_set_nth_int,
};
pub(crate) use sift_abi::pg::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, OIDOID, TEXTOID};
pub(crate) use sift_pg_base::abi::consts::BTEQUAL_STRAT;
pub(crate) use sift_pg_base::abi::consts::INTERNALOID;
pub(crate) use sift_pg_base::abi::consts::{BTREE_AM_OID, TEXTARRAYOID};
pg_function!(list_append(list: *mut sift_abi::PgList, elem: *mut sift_abi::PgNode) -> *mut sift_abi::PgList => pg::lappend(list, elem.cast()));
pg_function!(list_concat(a: *mut sift_abi::PgList, b: *mut sift_abi::PgList) -> *mut sift_abi::PgList => pg::list_concat(a, b));
pg_function!(list_concat_unique(a: *mut sift_abi::PgList, b: *mut sift_abi::PgList) -> *mut sift_abi::PgList => pg::list_concat_unique(a, b));
pg_function!(list_delete_ptr(list: *mut sift_abi::PgList, elem: *mut sift_abi::PgNode) -> *mut sift_abi::PgList => pg::list_delete_ptr(list, elem.cast()));
pg_function!(list_copy_head(list: *mut sift_abi::PgList, len: usize) -> *mut sift_abi::PgList => pg::list_copy_head(list, len as i32));
pg_function!(list_truncate(list: *mut sift_abi::PgList, len: usize) -> *mut sift_abi::PgList => pg::list_truncate(list, len as i32));
pg_function!(copy_object(obj: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode => pg::copyObjectImpl(obj));
pg_function!(node_equal(a: *mut sift_abi::PgNode, b: *mut c_void) -> bool => pg::equal(a, b.cast()));
pg_function!(bms_is_member(x: i32, a: *mut sift_abi::PgBitmapset) -> bool => pg::bms_is_member(x, a));
pg_function!(bms_is_subset(a: *mut sift_abi::PgBitmapset, b: *mut sift_abi::PgBitmapset) -> bool => pg::bms_is_subset(a, b));
pg_function!(bms_add_member(a: *mut sift_abi::PgBitmapset, x: i32) -> *mut sift_abi::PgBitmapset => pg::bms_add_member(a, x));
pg_function!(bms_is_singleton(a: *mut sift_abi::PgBitmapset) -> bool => pg::bms_membership(a) == pg_layout().bms_singleton);
pg_function!(bms_singleton_member(a: *mut sift_abi::PgBitmapset) -> i32 => pg::bms_singleton_member(a));
pg_function!(bms_is_empty(a: *mut sift_abi::PgBitmapset) -> bool => a.is_null() || pg::bms_membership(a) == 0);
pg_function!(safe make_int8_const(v: i64) -> *mut sift_abi::PgNode => pg::make_const(INT8OID, -1, 0, 8, v as usize, false, true));
pg_function!(safe make_int4_const(v: i32) -> *mut sift_abi::PgNode => pg::make_const(INT4OID, -1, 0, 4, v as usize, false, true));
pg_function!(safe make_oid_const(v: u32) -> *mut sift_abi::PgNode => pg::make_const(OIDOID, -1, 0, 4, v as usize, false, true));
pg_function!(safe make_bool_const(v: bool) -> *mut sift_abi::PgNode => pg::make_const(BOOLOID, -1, 0, 1, usize::from(v), false, true));
pg_function!(safe make_float8_const(v: f64) -> *mut sift_abi::PgNode =>
    pg::make_const(FLOAT8OID, -1, 0, 8, v.to_bits() as usize, false, true));
#[inline]
pub(crate) fn make_int8_blob_const(set: &[i64]) -> Result<*mut sift_abi::PgNode, SiftError> {
    host::make_set(set)
}
#[inline]
pub(crate) fn strip_relabel(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { crate::bm25::sift_strip_relabel(node) })
}
#[inline]
pub(crate) fn strip_implicit(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { pg::strip_implicit_coercions(node) })
}
