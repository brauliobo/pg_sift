#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{list_length, list_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
pub fn set_distinct_tag(p: *mut sift_abi::PgNode) {
    let t = sift_pg_sys::pg_layout().t_distinctexpr as u32;
    unsafe { *p.cast::<u32>() = t };
}
pub fn set_custom_path_init(
    p: *mut sift_abi::PgNode,
    methods: *mut sift_abi::PgNode,
    custom_paths: *mut sift_abi::PgNode,
) {
    let t = sift_pg_sys::pg_layout().t_customscan as u32;
    fd_set(p, FD_PATH_PATHTYPE, u64::from(t));
    fd_set_ptr(p, FD_CUSTOMPATH_METHODS, methods);
    fd_set_ptr(p, FD_CUSTOMPATH_CUSTOM_PATHS, custom_paths);
}
#[inline]
pub(crate) fn is_const_list(n: *mut sift_abi::PgNode) -> bool {
    let layout = sift_pg_sys::pg_layout();
    if ap_host::read::node_tag(n) as i32 != layout.t_arrayexpr
        || ap_host::read::array_multidims(n) != 0
    {
        return false;
    }
    let elements = ap_host::read::array_elements(n).cast::<c_void>();
    (0..list_length(elements.cast())).all(|i| {
        ap_host::read::node_tag(list_ptr(elements.cast(), i as i64)) as i32 == layout.t_const
    })
}
pub fn assign_group_ref(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let x = value0;
    let y = value1;
    Ok(pg::assign_group_ref(x, y)?)
}
pub fn increment_levels(value0: u64, value1: u64, value2: u64) -> Result<(), SiftError> {
    pg::ast_increment_levels(u2p(value0), value1 as i64, value2 as i64)?;
    Ok(())
}
pub fn copy(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_copy(p)?)
}
pub fn equal(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let p = value0;
    let q = value1;
    Ok(pg::ast_equal(p, q)?)
}
pub fn make_const(
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::make_const(
        value0,
        value1 as i64,
        value2,
        value3 as i64,
        value4,
        value5,
        value6,
    )?)
}
pub fn make_op(
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::make_op(
        value0, value1, 0, value2, value3, 0, value4, 0,
    )?)
}
pub fn target_entry(
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::target_entry(
        value0,
        value1 as i64,
        value2,
        0,
        value3 as i64,
    )?)
}
pub fn make_string(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_string(value0, 0)?) as usize as u64)
}
pub fn make_alias(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok((pg::make_alias(value0, 0, value1)?) as usize as u64)
}
pub fn from_expr(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::from_expr(value0, value1)?)
}
pub fn null_const(
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::null_const(value0, value1 as i64, value2)?)
}
pub fn bool_const(value0: u64, value1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bool_const(value0, value1)?)
}
pub fn ands_implicit(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_ands_implicit(p)?)
}
pub fn ands_explicit(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_ands_explicit(p)?)
}
pub fn and_qual(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;
    let q = value1;
    Ok(pg::ast_and_qual(p, q)?)
}
pub fn make_and(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_make_and(p)?)
}
pub fn make_or(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_make_or(p)?)
}
pub fn mutate_expr_buffer(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
) -> Result<u64, SiftError> {
    let n = value0;
    let buf = value1;
    let size = value2 as usize;

    Ok(pg::mutate_expr_buffer(n, buf, size, true)?)
}
pub fn mutate_query_buffer(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value4: u64,
) -> Result<u64, SiftError> {
    let n = value0;
    let buf = value1;
    let size = value2 as usize;

    Ok(pg::mutate_query_buffer(n, buf, size, true, value4 as i32)?)
}
pub fn bool_expr(
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bool_expr(value0.min(2) as i64, value1, -1)?)
}
pub fn coerce(
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<u64, SiftError> {
    Ok((pg::ast_coerce(u2p(value0), value1, value2, value3 as i64, value4)?) as usize as u64)
}
pub fn make_func(
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok((pg::make_func(value0, value1, value2, 0, 0, 0)?) as usize as u64)
}
pub fn aggs_at_level(value0: *mut sift_abi::PgNode, value2: u64) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_aggs_at_level(node, value2 as i64)?)
}
pub fn eval_const(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;
    let q = value1;
    Ok(pg::ast_eval_const(q, p)?)
}
pub fn fix_ops(value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let p = value0;

    pg::ast_fix_ops(p)?;
    Ok(())
}
pub fn sublink(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_sublink(node)?)
}
pub fn window(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_window(node)?)
}
pub fn not_argument(value0: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = value0;

    out[0] = {
        let yes = pg::ast_is_not(p);
        if yes != 0 {
            out[1] = (pg::ast_not_arg(p)) as usize as u64;
        }
        yes
    };
    Ok(out)
}
pub fn leaked_vars(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_leaked_vars(node)?)
}
pub fn subplans(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_subplans(node)?)
}
pub fn has_vars(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_has_vars(node)?)
}
pub fn nonnullable(value0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = u2p(value0);

    Ok(pg::ast_nonnullable(p0)?)
}
pub fn make_not(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_make_not(p)?)
}
pub fn varnos(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = value0;
    let p1 = value1;

    Ok(if value2 == u64::MAX {
        pg::ast_varnos(p1, p0)?
    } else {
        pg::ast_varnos_at_level(p1, p0, value2 as i64)?
    })
}
pub fn var_clause(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = value0;

    Ok(pg::ast_var_clause(p0, value1 as i64)?)
}
pub fn returns_set(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_returns_set(node)?)
}
pub fn sort_expression(
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = u2p(value0);
    let y = value1;
    Ok(pg::sort_expression(x, y)?)
}
pub fn tle_by_resno(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(value0, value1 as i64))
}
pub fn target_member(
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = u2p(value0);
    let y = value1;
    Ok(pg::target_member(x, y)?)
}
pub fn vars_at_level(value0: *mut sift_abi::PgNode, value2: u64) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_vars_at_level(node, value2 as i64)?)
}
pub fn volatile(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_volatile(node)?)
}
pub fn strip_relabel(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_strip_relabel(p))
}
pub fn negate(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = value0;

    Ok(pg::ast_negate(p)?)
}
pub fn walk_expr_children(
    value0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let n = value0;

    Ok(pg::walk_expr_children(n)?)
}
pub fn change_vars(value0: *mut sift_abi::PgNode, value1: u64) -> Result<(), SiftError> {
    pg::ast_change_vars(value0, value1, 1, 0)?;
    Ok(())
}
pub fn var_from_entry(value0: u64, value1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((pg::var_from_entry(value0, value1)?) as usize as u64)
}
pub fn nonjunk_count(value0: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let x = value0;

    out[0] = pg::nonjunk_count(x)?;
    Ok(out)
}
pub fn outer_varnos(value1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = ptr::null_mut();
    let p1 = value1;

    Ok(if 1 == u64::MAX {
        pg::ast_varnos(p1, p0)?
    } else {
        pg::ast_varnos_at_level(p1, p0, 1)?
    })
}
pub fn jointree_relids(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = value0;

    Ok(pg::ast_jointree_relids(p0, 0, 0)?)
}
pub fn group_clause(
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let y = value1;
    Ok(pg::group_clause(value0, y)?)
}
pub fn local_varnos(value1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = ptr::null_mut();
    let p1 = value1;

    Ok(if 0 == u64::MAX {
        pg::ast_varnos(p1, p0)?
    } else {
        pg::ast_varnos_at_level(p1, p0, 0)?
    })
}
pub fn mutable(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let node = value0;
    Ok(pg::ast_mutable(node)?)
}
pub fn permissions(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_permissions(value0, value1)?)
}
pub fn group_sets(
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = value0;

    Ok(pg::group_sets(x, value1, value2 as i64)?)
}
pub fn deparse(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = value0;

    Ok(pg::deparse(x, value1, 1, 0)?)
}
pub fn sort_expressions(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = value0;
    let y = value1;
    Ok(pg::sort_expressions(x, y)?)
}
