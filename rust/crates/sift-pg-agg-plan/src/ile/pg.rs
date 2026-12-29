use crate::guard::run_ffi;
use crate::hooks::pg_fields;
use crate::ile::{leaf, native};
use crate::plan::host::client;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::join::pg::u64_p;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub type IleMutCb = unsafe extern "C" fn(
    node: *mut sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
    res_out: *mut *mut sift_abi::PgNode,
    recurse_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
unsafe extern "C" {
    fn sift_ile_tree_mutate(
        node: *mut sift_abi::PgNode,
        is_query: bool,
        flags: c_int,
        cb: IleMutCb,
        ctx: *mut sift_abi::PgNode,
        out: *mut *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub use crate::pg::p2u as ptr_u64;
#[inline]
pub fn u64_ptr<T>(v: u64) -> *mut T {
    v as usize as *mut T
}
#[derive(Debug)]
pub enum MutAction {
    Replace(*mut sift_abi::PgNode),
    Recurse,
}
pub fn tree_mutate<F>(
    node: *mut sift_abi::PgNode,
    is_query: bool,
    flags: c_int,
    mut f: F,
) -> Result<*mut sift_abi::PgNode, SiftError>
where
    F: FnMut(*mut sift_abi::PgNode) -> Result<MutAction, SiftError>,
{
    unsafe extern "C" fn tramp<F>(
        node: *mut sift_abi::PgNode,
        ctx: *mut sift_abi::PgNode,
        res_out: *mut *mut sift_abi::PgNode,
        recurse_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus
    where
        F: FnMut(*mut sift_abi::PgNode) -> Result<MutAction, SiftError>,
    {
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
    let f_ptr = (&raw mut f).cast::<sift_abi::PgNode>();
    let out = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_ile_tree_mutate(node, is_query, flags, tramp::<F>, f_ptr, out, eb)
    })?;
    Ok(out)
}
/* ---- Shared AST / List / Catalog convenience wrappers ---- */
#[inline]
pub fn list_len(l: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    if l.is_null() {
        return Ok(0);
    }
    Ok(pg_fields::length(l.cast()) as i32)
}
#[inline]
pub fn list_nth(l: *const sift_abi::PgNode, idx: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(client::list_node(l.cast(), i64::from(idx)).cast())
}
#[inline]
pub fn list_nth_int(l: *const PgList, idx: i32) -> Result<i32, SiftError> {
    Ok(client::list_int(l, i64::from(idx)) as i32)
}
#[inline]
pub fn list_nth_oid(l: *const PgList, idx: i32) -> Result<u32, SiftError> {
    Ok(client::list_oid(l, i64::from(idx)) as u32)
}
#[inline]
pub fn list_append(l: *mut PgList, item: *mut sift_abi::PgNode) -> Result<*mut PgList, SiftError> {
    Ok(native::append_ptr(l as *mut _, item as *mut _)?.cast())
}
#[inline]
pub fn list_append_int(l: *mut PgList, v: i32) -> Result<*mut PgList, SiftError> {
    Ok(native::append_int_ptr(l as *mut _, v as i64 as u64)?.cast())
}
#[inline]
pub fn list_concat(a: *mut PgList, b: *const PgList) -> Result<*mut PgList, SiftError> {
    Ok(native::concat_ptr(a as *mut _, b as *mut _)?.cast())
}
#[inline]
pub fn list_copy(l: *const PgList) -> Result<*mut PgList, SiftError> {
    Ok(native::copy_list_ptr(l as *mut _)?.cast())
}
#[inline]
pub fn node_tag(n: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(pg_fields::tag(n.cast()) as i32)
}
#[inline]
pub fn copy_object(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(u64_ptr(native_ast::copy(n.cast())?))
}
#[inline]
pub fn nodes_equal(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(native_ast::equal(a.cast(), b.cast())? != 0)
}
#[inline]
pub fn expr_type(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    if !n.is_null() {
        // SAFETY: `n` is a live PostgreSQL `Node` whose first field is `NodeTag`.
        let ast = unsafe { sift_pg_sys::pg_ap_tags(sift_pg_sys::pg_node_tag(n.cast()))[0] };
        let fast = match ast {
            6 => Some(unsafe { sift_pg_sys::pg_var_type(n.cast()) }),
            7 => Some(unsafe { sift_pg_sys::pg_const_type(n.cast()) }),
            8 => Some(unsafe { sift_pg_sys::pg_param_type(n.cast()) }),
            9 => Some(unsafe { sift_pg_sys::pg_op_resulttype(n.cast()) }),
            10 => Some(unsafe { sift_pg_sys::pg_func_resulttype(n.cast()) }),
            17 => Some(unsafe { sift_pg_sys::pg_agg_type(n.cast()) }),
            11 | 12 | 13 | 14 => Some(sift_abi::pg::BOOLOID),
            _ => None,
        };
        if let Some(ty) = fast {
            return Ok(ty);
        }
    }
    Ok(native_ast::expr_type(n.cast())? as u32)
}
#[inline]
pub fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    Ok(native_ast::base_type(u32::from(oid))? as u32)
}
#[inline]
pub fn children_of(
    n: *const sift_abi::PgNode,
    kind: c_int,
    flags: c_int,
) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
    if n.is_null() {
        return Ok(sift_host::StackVec::new());
    }
    if kind == 0 {
        let mut out = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(n.cast_mut(), false, &mut out) {
            return Ok(out);
        }
    }
    sift_pg_core::sys::crt::host_cb::with_pg_children(
        u64_p(n.cast_mut()),
        kind,
        flags,
        false,
        |items| Ok(sift_host::StackVec::from_slice(items)),
    )
}
#[inline]
pub fn cstr_ref<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }
}
#[inline]
pub fn pg_alloc_in(
    cx: *mut HostMemCtx,
    sz: usize,
    zero: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::alloc_ptr(cx as *mut _, sz.max(1) as u64, zero)
}
#[inline]
pub fn pg_free(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if !p.is_null() {
        leaf::free(p)?;
    }
    Ok(())
}
#[inline]
pub fn mcxt_switch(cx: *mut HostMemCtx) -> Result<*mut HostMemCtx, SiftError> {
    Ok(native::switch_ptr(cx as *mut _)?.cast())
}
#[inline]
pub fn pg_globals() -> Result<PgGlobals, SiftError> {
    let w = native::cost_params_raw()?;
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
#[inline]
pub fn opexpr_binary(
    n: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, u32, u32)>, SiftError> {
    if n.is_null() || node_tag(n)? != TAG_OPEXPR {
        return Ok(None);
    }
    let args = pg_fields::op_args(n.cast()).cast::<sift_abi::PgNode>();
    if list_len(args)? != 2 {
        return Ok(None);
    }
    let opno = pg_fields::operator(n.cast()) as u32;
    let coll = pg_fields::op_collation(n.cast()) as u32;
    Ok(Some((list_nth(args, 0)?, list_nth(args, 1)?, opno, coll)))
}
#[inline]
pub unsafe fn write_opt_pair(val: Option<(i64, i64)>, lo_out: *mut i64, hi_out: *mut i64) -> bool {
    let Some((lo, hi)) = val else {
        return false;
    };
    unsafe {
        sift_pg_base::guard::write_opt(lo_out, lo);
        sift_pg_base::guard::write_opt(hi_out, hi);
    }
    true
}
#[inline]
pub fn saop_or_binary(
    n: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, u32, u32)>, SiftError> {
    if n.is_null() || node_tag(n)? != TAG_SCALAR_ARRAY_OP {
        return Ok(None);
    }
    let s0 = native_ast::scalar_op(n.cast());
    let args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(n.cast()));
    if (s0 >> 32) == 0 || list_len(args.cast_const().cast())? != 2 {
        return Ok(None);
    }
    let coll = native_ast::scalar_collation(n.cast()) as u32;
    Ok(Some((
        list_nth(args.cast_const().cast(), 0)?,
        list_nth(args.cast_const().cast(), 1)?,
        s0 as u32,
        coll,
    )))
}
pub fn make_subquery_dim_rel(
    root: *mut sift_abi::HostPlannerInfo,
    template: *const sift_abi::PgNode,
    relid: u32,
    target: *mut sift_abi::PgNode,
    sub: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    leaf::cost_target(root, target)?;
    native::make_ptr(
        8,
        6,
        template.cast_mut(),
        u64::from(relid),
        1,
        target,
        sub,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub unsafe fn index_opt_keys<'a>(ptr: u64, len: usize) -> &'a [i32] {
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
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::fields::*;
pub(super) fn remap_var(
    var: *mut sift_abi::PgNode,
    relation: Option<u64>,
    attribute: Option<u64>,
    level: Option<u64>,
) {
    if let Some(id) = relation {
        fd_set(var, FD_VAR_VARNO, id);
        fd_set(var, FD_VAR_VARNOSYN, id);
    }
    if let Some(id) = attribute {
        fd_set(var, FD_VAR_VARATTNO, id);
        fd_set(var, FD_VAR_VARATTNOSYN, id);
    }
    if let Some(level) = level {
        fd_set(var, FD_VAR_VARLEVELSUP, level);
    }
    fd_set_ptr(var, FD_VAR_VARNULLINGRELS, core::ptr::null_mut::<c_void>());
}
pub(super) fn reset_subquery(rte: *mut sift_abi::PgNode) {
    fd_set(
        rte,
        FD_RANGETBLENTRY_RTEKIND,
        crate::plan::consts::RTE_SUBQUERY_WORD,
    );
    fd_set(rte, FD_RANGETBLENTRY_RELID, 0);
    fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, 0);
    fd_set_ptr(
        rte,
        FD_RANGETBLENTRY_SUBQUERY,
        core::ptr::null_mut::<c_void>(),
    );
    fd_set(rte, FD_RANGETBLENTRY_LATERAL, 0);
}
pub(super) fn raise_cte_level(rte: *mut sift_abi::PgNode, by: u64) {
    fd_set(
        rte,
        FD_RANGETBLENTRY_CTELEVELSUP,
        fd_get(rte, FD_RANGETBLENTRY_CTELEVELSUP) + by,
    );
}
pub(super) fn set_join_quals(query: *mut sift_abi::PgNode, quals: *mut sift_abi::PgNode) {
    fd_set_ptr(fd_ptr(query, FD_QUERY_JOINTREE), FD_FROMEXPR_QUALS, quals);
}
