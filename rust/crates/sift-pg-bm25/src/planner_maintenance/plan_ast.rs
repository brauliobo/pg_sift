//! Thin ergonomic Rust wrappers over PG AST / List / Bitmapset / Catalog /
//! Path / Plan flat leaf ops (`sift_bm25_pg_op(20..=25, ...)`) for `planner_maintenance/plan*`.

use super::pg_args;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{Bm25PgCall, pg_op, pg_syms as pg};
use pg::pg_try;
use sift_pg_base::sys::pg_layout;

/* ---- Normalized PG NodeTag discriminants returned by op(20, 0) ---- */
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

#[derive(Copy, Clone, Default)]
pub(crate) struct SiftCatalogOids {
    pub am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct PlannerGlobals {
    pub enable_scan: bool,
    pub parallel_scan: bool,
    pub rls_scores: bool,
    pub filter_pushdown: i32,
    pub enable_bitmapscan: bool,
    pub work_mem: i32,
    pub max_parallel_workers_per_gather: i32,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub random_page_cost: f64,
    pub seq_page_cost: f64,
    pub parallel_setup_cost: f64,
}

#[inline]
pub(crate) fn rel_info(rel: *mut c_void, kind: i64) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 0, pg_args([rel]).ints([kind]))
}

pub(crate) fn root_info(root: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, pg_args([root]).ints([0]))
}

pub(crate) fn idx_info(index: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, pg_args([index]).ints([2]))
}

pub(crate) fn index_clause_info(ic: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, pg_args([ic]).ints([7]))
}

pub(crate) fn node_inspect(node: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    if node.is_null() {
        return Ok(Bm25PgCall::zeroed());
    }
    pg_op(20, 0, pg_args([node]))
}

#[inline]
pub(crate) fn list_len(list: *mut c_void) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    Ok(pg_op(20, 1, pg_args([list]).ints([0]))?.i[2].max(0) as usize)
}

#[inline]
pub(crate) fn list_nth(list: *mut c_void, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, pg_args([list]).ints([1, idx as i64]))?.p[1])
}

#[inline]
pub(crate) fn list_nth_int(list: *mut c_void, idx: usize) -> Result<i32, SiftError> {
    Ok(pg_op(20, 1, pg_args([list]).ints([2, idx as i64]))?.i[3] as i32)
}

#[inline]
pub(crate) fn list_nth_oid(list: *mut c_void, idx: usize) -> Result<u32, SiftError> {
    Ok(pg_op(20, 1, pg_args([list]).ints([3, idx as i64]))?.u[0] as u32)
}

#[inline]
pub(crate) fn list_append(list: *mut c_void, elem: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::lappend(list, elem) })
}

#[inline]
pub(crate) fn list_concat(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::list_concat(a, b) })
}

#[inline]
pub(crate) fn list_concat_unique(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::list_concat_unique(a, b) })
}

#[inline]
pub(crate) fn list_delete_ptr(
    list: *mut c_void,
    elem: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::list_delete_ptr(list, elem) })
}

#[inline]
pub(crate) fn list_copy_head(list: *mut c_void, len: usize) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::list_copy_head(list, len as i32) })
}

#[inline]
pub(crate) fn list_truncate(list: *mut c_void, len: usize) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::list_truncate(list, len as i32) })
}

#[inline]
pub(crate) fn copy_object(obj: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::copyObjectImpl(obj) })
}

#[inline]
pub(crate) fn node_equal(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    pg_try(|| unsafe { pg::equal(a, b) })
}

#[inline]
pub(crate) fn list_set_nth(
    list: *mut c_void,
    idx: usize,
    val: *mut c_void,
) -> Result<(), SiftError> {
    let _ = pg_op(20, 1, pg_args([list, val]).ints([16, idx as i64]))?;
    Ok(())
}

#[inline]
pub(crate) fn list_set_nth_int(list: *mut c_void, idx: usize, val: i32) -> Result<(), SiftError> {
    let _ = pg_op(
        20,
        1,
        pg_args([list]).ints([17, idx as i64, i64::from(val)]),
    )?;
    Ok(())
}

/* ---- Bitmapset ops (op 20, sub 2) ---- */

#[inline]
pub(crate) fn bms_is_member(x: i32, a: *mut c_void) -> Result<bool, SiftError> {
    pg_try(|| unsafe { pg::bms_is_member(x, a) })
}

#[inline]
pub(crate) fn bms_is_subset(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    pg_try(|| unsafe { pg::bms_is_subset(a, b) })
}

#[inline]
pub(crate) fn bms_add_member(a: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::bms_add_member(a, x) })
}

#[inline]
pub(crate) fn bms_is_singleton(a: *mut c_void) -> Result<bool, SiftError> {
    pg_try(|| unsafe { pg::bms_membership(a) == pg_layout().bms_singleton })
}

#[inline]
pub(crate) fn bms_singleton_member(a: *mut c_void) -> Result<i32, SiftError> {
    pg_try(|| unsafe { pg::bms_singleton_member(a) })
}

#[inline]
pub(crate) fn bms_next_member(a: *mut c_void, prev: i32) -> Result<i32, SiftError> {
    pg_try(|| unsafe { pg::bms_next_member(a, prev) })
}

#[inline]
pub(crate) fn bms_is_empty(a: *mut c_void) -> Result<bool, SiftError> {
    pg_try(|| unsafe { a.is_null() || pg::bms_membership(a) == 0 })
}

/* ---- Const / Node constructors (op 20, sub 3) ---- */

#[inline]
pub(crate) fn make_int8_const(v: i64) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::makeConst(INT8OID, -1, 0, 8, v as usize, false, true) })
}

#[inline]
pub(crate) fn make_int4_const(v: i32) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::makeConst(INT4OID, -1, 0, 4, v as usize, false, true) })
}

#[inline]
pub(crate) fn make_oid_const(v: u32) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::makeConst(OIDOID, -1, 0, 4, v as usize, false, true) })
}

#[inline]
pub(crate) fn make_bool_const(v: bool) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::makeConst(BOOLOID, -1, 0, 1, usize::from(v), false, true) })
}

#[inline]
pub(crate) fn make_float8_const(v: f64) -> Result<*mut c_void, SiftError> {
    pg_try(|| unsafe { pg::makeConst(FLOAT8OID, -1, 0, 8, v.to_bits() as usize, false, true) })
}

#[inline]
pub(crate) fn make_int8_blob_const(set: &[i64]) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(
        20,
        3,
        pg_args([if set.is_empty() {
            ptr::null_mut()
        } else {
            set.as_ptr().cast_mut().cast()
        }])
        .ints([5, set.len() as i64]),
    )?
    .p[0])
}

#[inline]
pub(crate) fn strip_relabel(node: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { crate::bm25_host::sift_strip_relabel(node) })
}

#[inline]
pub(crate) fn strip_implicit(node: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_try(|| unsafe { pg::strip_implicit_coercions(node) })
}

#[inline]
pub(crate) fn catalog_oids() -> Result<SiftCatalogOids, SiftError> {
    let r = pg_op(20, 4, pg_args([]).ints([0]))?;
    Ok(SiftCatalogOids {
        am: r.u[0] as u32,
        match_op: r.u[1] as u32,
        match_func: r.u[2] as u32,
        match_idx_func: r.u[3] as u32,
        score_func: r.u[4] as u32,
        max_score_func: r.u[5] as u32,
    })
}

#[inline]
pub(crate) fn planner_globals() -> Result<PlannerGlobals, SiftError> {
    let r = pg_op(20, 4, pg_args([]).ints([1]))?;
    let r2 = pg_op(20, 4, pg_args([]).ints([2]))?;
    let [enable_scan, parallel_scan, rls_scores, enable_bitmapscan] = r.b;
    let [
        cpu_operator_cost,
        cpu_tuple_cost,
        random_page_cost,
        seq_page_cost,
    ] = r.f;
    Ok(PlannerGlobals {
        enable_scan,
        parallel_scan,
        rls_scores,
        enable_bitmapscan,
        filter_pushdown: r.i[2] as i32,
        work_mem: r.i[3] as i32,
        max_parallel_workers_per_gather: r.i[4] as i32,
        cpu_operator_cost,
        cpu_tuple_cost,
        random_page_cost,
        seq_page_cost,
        parallel_setup_cost: r2.f[0],
    })
}
