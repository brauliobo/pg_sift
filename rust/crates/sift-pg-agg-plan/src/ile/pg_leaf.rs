use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::{host_try, run_ffi};
use crate::hooks::{pg_children, pg_op};
use crate::plan::cte::leaf::{p_list_nth_int, p_list_nth_oid};

pub type IleMutCb = unsafe extern "C" fn(
    node: *mut c_void,
    ctx: *mut c_void,
    res_out: *mut *mut c_void,
    recurse_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub use sift_pg_agg_exec::shared::externs::sift_ile_pg_op;

unsafe extern "C" {
    fn sift_ile_tree_mutate(
        node: *mut c_void,
        is_query: bool,
        flags: c_int,
        cb: IleMutCb,
        ctx: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Raw fallible `sift_ile_pg_op` call forwarding directly into a caller-supplied `SiftErrBuf`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub unsafe fn ile_op_raw_err(
    op: u32,
    inp: &[u64; 10],
    out: &mut [u64; 8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_ile_pg_op` runs under `SIFT_HOST_TRY`, reads `inp[..10]`, writes `out[..8]`.
    unsafe { sift_ile_pg_op(op, inp.as_ptr(), out.as_mut_ptr(), err) }
}

/// Calls `sift_ile_pg_op` with up to 10 `u64` inputs and returns 8 `u64` outputs.
#[inline]
pub fn ile_op_raw(op: u32, inp: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut ibuf = [0u64; 10];
    let n = inp.len().min(ibuf.len());
    ibuf[..n].copy_from_slice(&inp[..n]);
    let mut out = [0u64; 8];
    host_try(|eb| {
        // SAFETY: `sift_ile_pg_op` runs under `SIFT_HOST_TRY`, reads `ibuf[..10]`, writes `out[..8]`.
        unsafe { sift_ile_pg_op(op, ibuf.as_ptr(), out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

#[inline]
pub fn ile_op(op: u32, inp: &[u64]) -> Result<u64, SiftError> {
    Ok(ile_op_raw(op, inp)?[0])
}

#[inline]
pub fn ile_op_ptr(op: u32, inp: &[u64]) -> Result<*mut c_void, SiftError> {
    Ok(ile_op(op, inp)? as usize as *mut c_void)
}

#[inline]
pub fn ile_op_bool(op: u32, inp: &[u64]) -> Result<bool, SiftError> {
    Ok(ile_op(op, inp)? != 0)
}

#[inline]
pub fn ile_op_f64(op: u32, inp: &[u64]) -> Result<f64, SiftError> {
    Ok(f64::from_bits(ile_op(op, inp)?))
}

#[inline]
pub fn ptr_u64<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub fn u64_ptr<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

/// Action returned by a Rust tree mutator callback passed to [`tree_mutate`].
#[derive(Debug)]
pub enum MutAction {
    Replace(*mut c_void),
    Recurse,
}

/// Runs PostgreSQL `expression_tree_mutator` / `query_tree_mutator` with a Rust callback.
pub fn tree_mutate<F>(
    node: *mut c_void,
    is_query: bool,
    flags: c_int,
    mut f: F,
) -> Result<*mut c_void, SiftError>
where
    F: FnMut(*mut c_void) -> Result<MutAction, SiftError>,
{
    unsafe extern "C" fn tramp<F>(
        node: *mut c_void,
        ctx: *mut c_void,
        res_out: *mut *mut c_void,
        recurse_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus
    where
        F: FnMut(*mut c_void) -> Result<MutAction, SiftError>,
    {
        // SAFETY: `ctx` points to the live `F` closure on the caller's stack; `err` is writable.
        unsafe {
            run_ffi(err, || {
                let func = &mut *ctx.cast::<F>();
                match func(node)? {
                    MutAction::Replace(p) => {
                        *res_out = p;
                        *recurse_out = false;
                    }
                    MutAction::Recurse => {
                        *res_out = ptr::null_mut();
                        *recurse_out = true;
                    }
                }
                Ok(())
            })
        }
    }

    let mut out: *mut c_void = ptr::null_mut();
    let f_ptr = (&raw mut f).cast::<c_void>();
    host_try(|eb| {
        // SAFETY: `sift_ile_tree_mutate` runs under `SIFT_HOST_TRY`; `f` stays live for the call.
        unsafe { sift_ile_tree_mutate(node, is_query, flags, tramp::<F>, f_ptr, &mut out, eb) }
    })?;
    Ok(out)
}

/* ---- Shared AST / List / Catalog convenience wrappers ---- */

#[inline]
pub fn list_len(l: *const c_void) -> Result<i32, SiftError> {
    if l.is_null() {
        return Ok(0);
    }
    Ok(pg_op(1, ptr_u64(l), 0, 0)? as i32)
}

#[inline]
pub fn list_nth(l: *const c_void, idx: i32) -> Result<*mut c_void, SiftError> {
    Ok(u64_ptr(pg_op(2, ptr_u64(l), 0, i64::from(idx))?))
}

#[inline]
pub fn list_nth_int(l: *const c_void, idx: i32) -> Result<i32, SiftError> {
    Ok(p_list_nth_int(ptr_u64(l), idx as usize))
}

#[inline]
pub fn list_nth_oid(l: *const c_void, idx: i32) -> Result<u32, SiftError> {
    Ok(p_list_nth_oid(ptr_u64(l), idx as usize))
}

#[inline]
pub fn list_append(l: *mut c_void, item: *mut c_void) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(1, &[ptr_u64(l), ptr_u64(item)])
}

#[inline]
pub fn list_append_int(l: *mut c_void, v: i32) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(2, &[ptr_u64(l), v as i64 as u64])
}

#[inline]
pub fn list_concat(a: *mut c_void, b: *const c_void) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(4, &[ptr_u64(a), ptr_u64(b)])
}

#[inline]
pub fn list_copy(l: *const c_void) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(5, &[ptr_u64(l)])
}

#[inline]
pub fn node_tag(n: *const c_void) -> Result<i32, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(pg_op(9, ptr_u64(n), 0, 0)? as i32)
}

#[inline]
pub fn copy_object(n: *const c_void) -> Result<*mut c_void, SiftError> {
    Ok(u64_ptr(pg_op(4, ptr_u64(n), 0, 0)?))
}

#[inline]
pub fn nodes_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    Ok(pg_op(3, ptr_u64(a), ptr_u64(b), 0)? != 0)
}

#[inline]
pub fn expr_type(n: *const c_void) -> Result<u32, SiftError> {
    Ok(pg_op(6, ptr_u64(n), 0, 0)? as u32)
}

#[inline]
pub fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    Ok(pg_op(6, u64::from(oid), 0, 3)? as u32)
}

#[inline]
pub fn children_of(n: *const c_void, kind: c_int, flags: c_int) -> Result<Vec<u64>, SiftError> {
    pg_children(ptr_u64(n), kind, flags, false)
}

#[inline]
pub fn cstr_ref<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller provides a valid NUL-terminated C string from PG catalog/AST.
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }
}

#[inline]
pub fn pg_alloc_in(cx: *mut c_void, sz: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(
        if zero { 402 } else { 401 },
        &[ptr_u64(cx), sz.max(1) as u64],
    )
}

#[inline]
pub fn pg_free(p: *mut c_void) -> Result<(), SiftError> {
    if !p.is_null() {
        ile_op(403, &[ptr_u64(p)])?;
    }
    Ok(())
}

#[inline]
pub fn mcxt_switch(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    ile_op_ptr(400, &[ptr_u64(cx)])
}

#[inline]
pub fn pg_globals() -> Result<PgGlobals, SiftError> {
    let w = ile_op_raw(202, &[])?;
    let [
        cpu_operator_cost,
        cpu_tuple_cost,
        seq_page_cost,
        granule_rows,
    ] = [w[0], w[1], w[2], w[3]].map(f64::from_bits);
    let flag = |bit: u32| (w[4] & (1u64 << bit)) != 0;
    Ok(PgGlobals {
        cpu_operator_cost,
        cpu_tuple_cost,
        seq_page_cost,
        granule_rows,
        enable_indexscan: flag(0),
        enable_bitmapscan: flag(1),
        enable_indexonlyscan: flag(2),
        parallel_leader_participation: flag(3),
        planning_without_sift_agg: flag(4),
        max_parallel_workers_per_gather: (w[4] >> 32) as u32 as i32,
    })
}

#[derive(Copy, Clone, Debug)]
pub struct PgGlobals {
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub seq_page_cost: f64,
    pub granule_rows: f64,
    pub enable_indexscan: bool,
    pub enable_bitmapscan: bool,
    pub enable_indexonlyscan: bool,
    pub parallel_leader_participation: bool,
    pub planning_without_sift_agg: bool,
    pub max_parallel_workers_per_gather: i32,
}

/// Returns `(left, right, opno, inputcollid)` if `n` is a binary `OpExpr`.
#[inline]
pub fn opexpr_binary(
    n: *const c_void,
) -> Result<Option<(*mut c_void, *mut c_void, u32, u32)>, SiftError> {
    if n.is_null() || node_tag(n)? != TAG_OPEXPR {
        return Ok(None);
    }
    let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(n), 0, 1)?);
    if list_len(args)? != 2 {
        return Ok(None);
    }
    let opno = pg_op(12, ptr_u64(n), 0, 0)? as u32;
    let coll = pg_op(12, ptr_u64(n), 0, 2)? as u32;
    Ok(Some((list_nth(args, 0)?, list_nth(args, 1)?, opno, coll)))
}

/// Returns `(lo, hi)` written to nullable out-pointers.
#[inline]
pub unsafe fn write_opt_pair(val: Option<(i64, i64)>, lo_out: *mut i64, hi_out: *mut i64) -> bool {
    let Some((lo, hi)) = val else {
        return false;
    };
    // SAFETY: out pointers are nullable or writable.
    unsafe {
        if !lo_out.is_null() {
            *lo_out = lo;
        }
        if !hi_out.is_null() {
            *hi_out = hi;
        }
    }
    true
}

/// Returns `(lhs, rhs, opno, inputcollid)` if `n` is a 2-arg `OR` `ScalarArrayOpExpr`.
#[inline]
pub fn saop_or_binary(
    n: *const c_void,
) -> Result<Option<(*mut c_void, *mut c_void, u32, u32)>, SiftError> {
    if n.is_null() || node_tag(n)? != TAG_SCALAR_ARRAY_OP {
        return Ok(None);
    }
    let s0 = pg_op(27, ptr_u64(n), 0, 0)?;
    let args = u64_ptr::<c_void>(pg_op(27, ptr_u64(n), 0, 1)?);
    if (s0 >> 32) == 0 || list_len(args)? != 2 {
        return Ok(None);
    }
    let coll = pg_op(27, ptr_u64(n), 0, 2)? as u32;
    Ok(Some((
        list_nth(args, 0)?,
        list_nth(args, 1)?,
        s0 as u32,
        coll,
    )))
}

/// Sets `target` cost/width and creates a `RTE_SUBQUERY` dimension `RelOptInfo`.
pub fn make_subquery_dim_rel(
    root: *mut sift_abi::HostPlannerInfo,
    template: *const c_void,
    relid: u32,
    target: *mut c_void,
    sub: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    ile_op(227, &[5, 3, ptr_u64(root), ptr_u64(target)])?;
    ile_op_ptr(
        45,
        &[
            8,
            6,
            ptr_u64(template),
            u64::from(relid),
            1,
            ptr_u64(target),
            ptr_u64(sub),
            0,
            0,
        ],
    )
}

/// Reads an `IndexOptInfo.indexkeys` slice (`int *`, 4 bytes per element).
///
/// # Safety
/// `ptr` must point to at least `len` `c_int` entries (or be null when `len == 0`).
#[inline]
pub unsafe fn index_opt_keys<'a>(ptr: u64, len: usize) -> &'a [i32] {
    // SAFETY: caller guarantees `ptr` holds `len` `int` entries from `IndexOptInfo.indexkeys`.
    unsafe { crate::guard::opt_slice(u64_ptr::<i32>(ptr), len) }
}

pub const TAG_VAR: i32 = sift_pg_base::abi::consts::TAG_VAR_WORD as i32;
pub const TAG_CONST: i32 = sift_pg_base::abi::consts::TAG_CONST_WORD as i32;
pub const TAG_PARAM: i32 = sift_pg_base::abi::consts::TAG_PARAM_WORD as i32;
pub const TAG_OPEXPR: i32 = sift_pg_base::abi::consts::TAG_OPEXPR_WORD as i32;
pub const TAG_FUNCEXPR: i32 = sift_pg_base::abi::consts::TAG_FUNCEXPR_WORD as i32;
pub const TAG_BOOLEXPR: i32 = sift_pg_base::abi::consts::TAG_BOOLEXPR_WORD as i32;
pub const TAG_NULLTEST: i32 = sift_pg_base::abi::consts::TAG_NULLTEST_WORD as i32;
pub const TAG_SCALAR_ARRAY_OP: i32 = 9;
pub const TAG_RESTRICTINFO: i32 = 20;
pub const TAG_PLACEHOLDER_VAR: i32 = 24;
pub const TAG_COERCE_VIA_IO: i32 = 30;
pub const TAG_NEXT_VALUE_EXPR: i32 = 34;
pub const TAG_INTLIST: i32 = 35;
pub const TAG_OIDLIST: i32 = 36;
pub const TAG_XIDLIST: i32 = 37;
pub use crate::plan::consts::TAG_LIST_INT as TAG_LIST;
pub const TAG_SQL_VALUE_FUNC: i32 = 39;
pub const TAG_STRING: i32 = 40;
pub const TAG_PART_PRUNE_INFO: i32 = 43;
pub const TAG_PART_REL_PRUNE_INFO: i32 = 44;
pub const TAG_PART_PRUNE_STEP_OP: i32 = 45;
pub const TAG_PART_PRUNE_STEP_COMBINE: i32 = 46;
pub const TAG_BITMAPSET: i32 = 47;
pub const TAG_INTEGER: i32 = 48;
pub const TAG_FLOAT: i32 = 49;
pub const TAG_BOOLEAN: i32 = 50;
pub const TAG_BITSTRING: i32 = 51;
pub const TAG_AGGREF: i32 = sift_pg_base::abi::consts::TAG_AGGREF_WORD as i32;
pub const TAG_ALT_SUBPLAN: i32 = 22;
pub const TAG_BITMAP_HEAP_PATH: i32 = 62;
pub const TAG_BOOL_TEST: i32 = 8;
pub const TAG_CASE_EXPR: i32 = 10;
pub const TAG_COALESCE: i32 = sift_pg_base::abi::consts::TAG_COALESCE_WORD as i32;
pub const TAG_CUSTOM_PATH: i32 = 76;
pub const TAG_INDEX_ONLY_SCAN: i32 = 79;
pub const TAG_INDEX_PATH: i32 = 61;
pub const TAG_INDEX_SCAN: i32 = 78;
pub const TAG_JSON_EXPR: i32 = 31;
pub const TAG_NEST_PATH: i32 = 73;
pub const TAG_PROJECTION_PATH: i32 = 64;
pub const TAG_QUERY: i32 = 17;
pub const TAG_RANGETBLREF: i32 = 15;
pub const TAG_SEQ_SCAN: i32 = 77;
pub use crate::plan::consts::TAG_SUBLINK_INT as TAG_SUBLINK;
pub const TAG_SUBPLAN: i32 = 21;
pub const TAG_WINFUNC: i32 = 13;

use crate::plan::host::client::{fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;

pub(super) fn remap_var(
    var: *mut c_void,
    relation: Option<u64>,
    attribute: Option<u64>,
    level: Option<u64>,
) {
    if let Some(id) = relation {
        fd_set_batch(var, [(FD_VAR_VARNO, id), (FD_VAR_VARNOSYN, id)]);
    }
    if let Some(id) = attribute {
        fd_set_batch(var, [(FD_VAR_VARATTNO, id), (FD_VAR_VARATTNOSYN, id)]);
    }
    if let Some(level) = level {
        fd_set(var, FD_VAR_VARLEVELSUP, level);
    }
    fd_set(var, FD_VAR_VARNULLINGRELS, 0);
}

pub(super) fn reset_subquery(rte: *mut c_void) {
    fd_set_batch(
        rte,
        [
            (
                FD_RANGETBLENTRY_RTEKIND,
                crate::plan::consts::RTE_SUBQUERY_WORD,
            ),
            (FD_RANGETBLENTRY_RELID, 0),
            (FD_RANGETBLENTRY_PERMINFOINDEX, 0),
            (FD_RANGETBLENTRY_SUBQUERY, 0),
            (FD_RANGETBLENTRY_LATERAL, 0),
        ],
    );
}

pub(super) fn raise_cte_level(rte: *mut c_void, by: u64) {
    fd_set(
        rte,
        FD_RANGETBLENTRY_CTELEVELSUP,
        fd_get(rte, FD_RANGETBLENTRY_CTELEVELSUP) + by,
    );
}

pub(super) fn set_join_quals(query: *mut c_void, quals: u64) {
    fd_set(
        u64_ptr(fd_get(query, FD_QUERY_JOINTREE)),
        FD_FROMEXPR_QUALS,
        quals,
    );
}
