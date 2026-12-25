//! Thin ergonomic Rust wrappers over PG AST / List / Bitmapset / Catalog /
//! Path / Plan flat leaf ops (`sift_bm25_pg_op(20..=25, ...)`) for `pg_b/plan*`.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{Bm25PgCall, pg_op};

/* ---- Normalized PG NodeTag discriminants returned by op(20, 0) ---- */
pub(crate) const NT_OTHER: i64 = 0;
pub(crate) const NT_VAR: i64 = 1;
pub(crate) const NT_CONST: i64 = 2;
pub(crate) const NT_PARAM: i64 = 3;
pub(crate) const NT_OPEXPR: i64 = 4;
pub(crate) const NT_FUNCEXPR: i64 = 5;
pub(crate) const NT_BOOLEXPR: i64 = 6;
pub(crate) const NT_NULLTEST: i64 = 7;
pub(crate) const NT_SAOP: i64 = 8;
pub(crate) const NT_RELABEL: i64 = 9;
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
pub(crate) const NT_QUERY: i64 = 38;
pub(crate) const NT_SUBPLAN: i64 = 39;
pub(crate) const NT_SUBLINK: i64 = 40;
pub(crate) const NT_CURRENTOF: i64 = 41;

/* ---- CustomScan / CustomPath private slot indices ---- */
pub(crate) const SIFT_PRIV_INDEX: i64 = 0;
pub(crate) const SIFT_PRIV_MODE: i64 = 1;
pub(crate) const SIFT_PRIV_K: i64 = 2;
pub(crate) const SIFT_PRIV_HEAP: i64 = 3;
pub(crate) const SIFT_PRIV_GATE: i64 = 4;
pub(crate) const SIFT_PRIV_GATE_TO: i64 = 5;
pub(crate) const SIFT_PRIV_LATE: i64 = 6;
pub(crate) const SIFT_PRIV_KEYOPS: i64 = 7;
pub(crate) const SIFT_PRIV_ATTR: i64 = 8;
pub(crate) const SIFT_PRIV_SEMI: i64 = 9;
pub(crate) const SIFT_PRIV_TIES: i64 = 10;
pub(crate) const SIFT_PRIV_GROUP: i64 = 11;
pub(crate) const SIFT_NPRIV: i64 = 12;

pub(crate) const SIFT_MODE_UNORDERED: i32 = 0;
pub(crate) const SIFT_MODE_RANKED: i32 = 1;
pub(crate) const SIFT_MODE_COUNT: i32 = 2;

pub(crate) const SIFT_PUSHDOWN_OFF: i32 = 0;
pub(crate) const SIFT_PUSHDOWN_FORCE: i32 = 2;

pub(crate) const SIFT_ATTR_MAXCOLS: usize = 8;

/* ---- PG OID / Strategy / Enum constants ---- */
pub(crate) use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT4OID, INT8OID, OIDOID, TEXTOID};
pub(crate) const TEXTARRAYOID: u32 = 1009;
pub(crate) const INTERNALOID: u32 = 2281;
pub(crate) const BTREE_AM_OID: u32 = 403;

pub(crate) const BTLESS_STRAT: i32 = 1;
pub(crate) const BTLESSEQUAL_STRAT: i32 = 2;
pub(crate) const BTEQUAL_STRAT: i32 = 3;
pub(crate) const BTGREATEREQUAL_STRAT: i32 = 4;
pub(crate) const BTGREATER_STRAT: i32 = 5;

pub(crate) const SIFT_AT_EQ: i32 = 0;
pub(crate) const SIFT_AT_NE: i32 = 1;
pub(crate) const SIFT_AT_NOT_IN: i32 = 7;
pub(crate) const SIFT_AT_ISNULL: i32 = 8;
pub(crate) const SIFT_AT_NOTNULL: i32 = 9;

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
    pg_op(21, 0, |c| {
        c.i[1] = kind;
        c.p[0] = rel;
    })
}

pub(crate) fn root_info(root: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })
}

pub(crate) fn idx_info(index: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = index;
    })
}

pub(crate) fn index_clause_info(ic: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    pg_op(21, 1, |c| {
        c.i[1] = 7;
        c.p[0] = ic;
    })
}

pub(crate) fn node_inspect(node: *mut c_void) -> Result<Bm25PgCall, SiftError> {
    if node.is_null() {
        return Ok(Bm25PgCall::zeroed());
    }
    pg_op(20, 0, |c| c.p[0] = node)
}

#[inline]
pub(crate) fn list_len(list: *mut c_void) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 0;
        c.p[0] = list;
    })?
    .i[2]
        .max(0) as usize)
}

#[inline]
pub(crate) fn list_nth(list: *mut c_void, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 1;
        c.p[0] = list;
        c.i[2] = idx as i64;
    })?
    .p[1])
}

#[inline]
pub(crate) fn list_nth_int(list: *mut c_void, idx: usize) -> Result<i32, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 2;
        c.p[0] = list;
        c.i[2] = idx as i64;
    })?
    .i[3] as i32)
}

#[inline]
pub(crate) fn list_nth_oid(list: *mut c_void, idx: usize) -> Result<u32, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 3;
        c.p[0] = list;
        c.i[2] = idx as i64;
    })?
    .u[0] as u32)
}

#[inline]
pub(crate) fn list_append(list: *mut c_void, elem: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 4;
        c.p[0] = list;
        c.p[1] = elem;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_append_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 5;
        c.p[0] = list;
        c.u[0] = u64::from(oid);
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_append_unique(
    list: *mut c_void,
    elem: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 6;
        c.p[0] = list;
        c.p[1] = elem;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_concat(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 7;
        c.p[0] = a;
        c.p[1] = b;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_concat_unique(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 8;
        c.p[0] = a;
        c.p[1] = b;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_member(list: *mut c_void, elem: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 9;
        c.p[0] = list;
        c.p[1] = elem;
    })?
    .b[0])
}

#[inline]
pub(crate) fn list_delete_ptr(
    list: *mut c_void,
    elem: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 10;
        c.p[0] = list;
        c.p[1] = elem;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_copy(list: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 11;
        c.p[0] = list;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_copy_head(list: *mut c_void, len: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 12;
        c.p[0] = list;
        c.i[2] = len as i64;
    })?
    .p[0])
}

#[inline]
pub(crate) fn list_truncate(list: *mut c_void, len: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 13;
        c.p[0] = list;
        c.i[2] = len as i64;
    })?
    .p[0])
}

#[inline]
pub(crate) fn copy_object(obj: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 14;
        c.p[0] = obj;
    })?
    .p[0])
}

#[inline]
pub(crate) fn node_equal(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 1, |c| {
        c.i[1] = 15;
        c.p[0] = a;
        c.p[1] = b;
    })?
    .b[0])
}

#[inline]
pub(crate) fn list_set_nth(
    list: *mut c_void,
    idx: usize,
    val: *mut c_void,
) -> Result<(), SiftError> {
    let _ = pg_op(20, 1, |c| {
        c.i[1] = 16;
        c.p[0] = list;
        c.i[2] = idx as i64;
        c.p[1] = val;
    })?;
    Ok(())
}

#[inline]
pub(crate) fn list_set_nth_int(list: *mut c_void, idx: usize, val: i32) -> Result<(), SiftError> {
    let _ = pg_op(20, 1, |c| {
        c.i[1] = 17;
        c.p[0] = list;
        c.i[2] = idx as i64;
        c.i[3] = i64::from(val);
    })?;
    Ok(())
}

/* ---- Bitmapset ops (op 20, sub 2) ---- */

#[inline]
pub(crate) fn bms_is_member(x: i32, a: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 0;
        c.i[2] = i64::from(x);
        c.p[0] = a;
    })?
    .b[0])
}

#[inline]
pub(crate) fn bms_is_subset(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 1;
        c.p[0] = a;
        c.p[1] = b;
    })?
    .b[0])
}

#[inline]
pub(crate) fn bms_overlap(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 2;
        c.p[0] = a;
        c.p[1] = b;
    })?
    .b[0])
}

#[inline]
pub(crate) fn bms_add_member(a: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 3;
        c.p[0] = a;
        c.i[2] = i64::from(x);
    })?
    .p[0])
}

#[inline]
pub(crate) fn bms_is_singleton(a: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 4;
        c.p[0] = a;
    })?
    .i[2]
        == 1)
}

#[inline]
pub(crate) fn bms_singleton_member(a: *mut c_void) -> Result<i32, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 5;
        c.p[0] = a;
    })?
    .i[2] as i32)
}

#[inline]
pub(crate) fn bms_next_member(a: *mut c_void, prev: i32) -> Result<i32, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 6;
        c.p[0] = a;
        c.i[2] = i64::from(prev);
    })?
    .i[3] as i32)
}

#[inline]
pub(crate) fn bms_is_empty(a: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(20, 2, |c| {
        c.i[1] = 7;
        c.p[0] = a;
    })?
    .b[0])
}

/* ---- Const / Node constructors (op 20, sub 3) ---- */

#[inline]
pub(crate) fn make_int8_const(v: i64) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 0;
        c.i[2] = v;
    })?
    .p[0])
}

#[inline]
pub(crate) fn make_int4_const(v: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 1;
        c.i[2] = i64::from(v);
    })?
    .p[0])
}

#[inline]
pub(crate) fn make_oid_const(v: u32) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 2;
        c.u[0] = u64::from(v);
    })?
    .p[0])
}

#[inline]
pub(crate) fn make_bool_const(v: bool) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 3;
        c.b[0] = v;
    })?
    .p[0])
}

#[inline]
pub(crate) fn make_float8_const(v: f64) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 4;
        c.f[0] = v;
    })?
    .p[0])
}

#[inline]
pub(crate) fn make_int8_blob_const(set: &[i64]) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 5;
        c.p[0] = if set.is_empty() {
            ptr::null_mut()
        } else {
            set.as_ptr().cast_mut().cast()
        };
        c.i[2] = set.len() as i64;
    })?
    .p[0])
}

#[inline]
pub(crate) fn strip_relabel(node: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 6;
        c.p[0] = node;
    })?
    .p[0])
}

#[inline]
pub(crate) fn strip_implicit(node: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(pg_op(20, 3, |c| {
        c.i[1] = 7;
        c.p[0] = node;
    })?
    .p[0])
}

#[inline]
pub(crate) fn catalog_oids() -> Result<SiftCatalogOids, SiftError> {
    let r = pg_op(20, 4, |c| c.i[1] = 0)?;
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
    let r = pg_op(20, 4, |c| c.i[1] = 1)?;
    let r2 = pg_op(20, 4, |c| c.i[1] = 2)?;
    Ok(PlannerGlobals {
        enable_scan: r.b[0],
        parallel_scan: r.b[1],
        rls_scores: r.b[2],
        enable_bitmapscan: r.b[3],
        filter_pushdown: r.i[2] as i32,
        work_mem: r.i[3] as i32,
        max_parallel_workers_per_gather: r.i[4] as i32,
        cpu_operator_cost: r.f[0],
        cpu_tuple_cost: r.f[1],
        random_page_cost: r.f[2],
        seq_page_cost: r.f[3],
        parallel_setup_cost: r2.f[0],
    })
}
