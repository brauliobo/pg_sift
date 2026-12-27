//! PostgreSQL planner nodes, lists, and catalog access.
use crate::planner_maintenance::host;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::planner_maintenance::pg_syms as pg;
use pg::pg_try;
use sift_pg_base::sys::pg_layout;

/* ---- Normalized PG NodeTag discriminants ---- */
pub(crate) const NT_VAR: i64 = 1;
pub(crate) const NT_CONST: i64 = 2;
pub(crate) const NT_PARAM: i64 = 3;
pub(crate) const NT_OPEXPR: i64 = 4;
pub(crate) const NT_FUNCEXPR: i64 = 5;
pub(crate) const NT_BOOLEXPR: i64 = 6;
pub(crate) const NT_NULLTEST: i64 = 7;
pub(crate) const NT_SAOP: i64 = 8;
pub(crate) const NT_RESTRICTINFO: i64 = 10;
pub(crate) const NT_ARRAYEXPR: i64 = 11;
pub(crate) const NT_AGGREF: i64 = 12;
pub(crate) const NT_TARGETENTRY: i64 = 13;
pub(crate) const NT_LIMIT: i64 = 14;
pub(crate) const NT_CUSTOMSCAN: i64 = 15;
pub(crate) const NT_CUSTOMPATH: i64 = 16;
pub(crate) const NT_PROJECTIONPATH: i64 = 17;
pub(crate) const NT_APPENDPATH: i64 = 18;
pub(crate) const NT_MERGEAPPENDPATH: i64 = 19;
pub(crate) const NT_SORTPATH: i64 = 20;
pub(crate) const NT_GATHERPATH: i64 = 21;
pub(crate) const NT_BITMAPHEAPPATH: i64 = 22;
pub(crate) const NT_BITMAPANDPATH: i64 = 23;
pub(crate) const NT_BITMAPORPATH: i64 = 24;
pub(crate) const NT_INDEXPATH: i64 = 25;
pub(crate) const NT_RESULT: i64 = 26;
pub(crate) const NT_GATHER: i64 = 27;
pub(crate) const NT_GATHERMERGE: i64 = 28;
pub(crate) const NT_INCREMENTALSORT: i64 = 29;
pub(crate) const NT_MERGEAPPEND: i64 = 30;
pub(crate) const NT_APPEND: i64 = 31;
pub(crate) const NT_SUBQUERYSCAN: i64 = 32;
pub(crate) const NT_MODIFYTABLE: i64 = 33;
pub(crate) const NT_BITMAPHEAPSCAN: i64 = 34;
pub(crate) const NT_BITMAPINDEXSCAN: i64 = 35;
pub(crate) const NT_BITMAPAND: i64 = 36;
pub(crate) const NT_BITMAPOR: i64 = 37;

/* ---- CustomScan / CustomPath private slot indices ---- */
pub(crate) const SIFT_PRIV_MODE: i64 = 1;
pub(crate) const SIFT_PRIV_K: i64 = 2;
pub(crate) const SIFT_PRIV_GATE: i64 = 4;
pub(crate) const SIFT_PRIV_GATE_TO: i64 = 5;
pub(crate) const SIFT_PRIV_LATE: i64 = 6;
pub(crate) const SIFT_PRIV_KEYOPS: i64 = 7;
pub(crate) const SIFT_PRIV_TIES: i64 = 10;
pub(crate) const SIFT_PRIV_GROUP: i64 = 11;
pub(crate) const SIFT_NPRIV: i64 = 12;

pub(crate) use crate::consts::{
    SIFT_ATTR_MAXCOLS, SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED,
};

pub(crate) const SIFT_PUSHDOWN_OFF: i32 = 0;
pub(crate) const SIFT_PUSHDOWN_FORCE: i32 = 2;

/* ---- PG OID / Strategy / Enum constants ---- */
pub(crate) use sift_abi::pg::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, OIDOID, TEXTOID};
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::INTERNALOID;
pub(crate) use sift_pg_base::abi::consts::{BTREE_AM_OID, TEXTARRAYOID};

pub(crate) const BTLESS_STRAT: i32 = 1;
pub(crate) const BTLESSEQUAL_STRAT: i32 = 2;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::BTEQUAL_STRAT;
pub(crate) const BTGREATEREQUAL_STRAT: i32 = 4;
pub(crate) const BTGREATER_STRAT: i32 = 5;

pub(crate) use crate::seg_abi::{
    SIFT_AT_EQ, SIFT_AT_ISNULL, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_AT_NOTNULL,
};

pub(crate) use host::{catalog as catalog_oids, settings as planner_globals};
pub(crate) use host::{idx_info, index_clause_info, node_info as node_inspect, root_info};
pub(crate) use host::{
    list_len, list_nth, list_nth_int, list_nth_oid, list_set_nth, list_set_nth_int,
};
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
pg_function!(bms_next_member(a: *mut sift_abi::PgBitmapset, prev: i32) -> i32 => pg::bms_next_member(a, prev));
pg_function!(bms_is_empty(a: *mut sift_abi::PgBitmapset) -> bool => a.is_null() || pg::bms_membership(a) == 0);

pg_function!(make_int8_const(v: i64) -> *mut sift_abi::PgNode => pg::makeConst(INT8OID, -1, 0, 8, v as usize, false, true));
pg_function!(make_int4_const(v: i32) -> *mut sift_abi::PgNode => pg::makeConst(INT4OID, -1, 0, 4, v as usize, false, true));
pg_function!(make_oid_const(v: u32) -> *mut sift_abi::PgNode => pg::makeConst(OIDOID, -1, 0, 4, v as usize, false, true));
pg_function!(make_bool_const(v: bool) -> *mut sift_abi::PgNode => pg::makeConst(BOOLOID, -1, 0, 1, usize::from(v), false, true));
pg_function!(make_float8_const(v: f64) -> *mut sift_abi::PgNode =>
    pg::makeConst(FLOAT8OID, -1, 0, 8, v.to_bits() as usize, false, true));

#[inline]
pub(crate) fn make_int8_blob_const(set: &[i64]) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(host::make_set(
        if set.is_empty() {
            ptr::null_mut()
        } else {
            set.as_ptr().cast_mut().cast()
        },
        set.len() as i64,
    )?)
}

#[inline]
pub(crate) fn strip_relabel(
    node: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { crate::bm25::sift_strip_relabel(node) })
}

#[inline]
pub(crate) fn strip_implicit(
    node: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { pg::strip_implicit_coercions(node) })
}
