#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client as ap_host;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
pub fn set_distinct_tag(p: *mut PgNode) {
    let t = sift_pg_sys::pg_layout().t_distinctexpr as u32;
    unsafe { ptr::write_unaligned(p.cast::<u32>(), t) };
}
#[inline]
pub(crate) fn is_const_list(n: *mut PgNode) -> bool {
    let layout = sift_pg_sys::pg_layout();
    if ap_host::read::node_tag(n) as i32 != layout.t_arrayexpr
        || ap_host::read::array_multidims(crate::pg::planner_node(&n)) != 0
    {
        return false;
    }
    let elements = ap_host::read::array_elements(crate::pg::planner_node(&n));
    ap_host::ptr_list_ptrs(elements).iter().all(|&elem| ap_host::read::node_tag(elem) as i32 == layout.t_const)
}
pub(crate) use pg::{
    assign_group_ref, ast_and_qual as and_qual, ast_ands_explicit as ands_explicit, ast_ands_implicit as ands_implicit,
    ast_copy as copy, ast_equal as equal, ast_has_vars as has_vars, ast_make_and as make_and, ast_make_or as make_or,
    ast_mutable as mutable, ast_returns_set as returns_set, ast_sublink as sublink, ast_subplans as subplans,
    ast_volatile as volatile, ast_window as window, group_clause, sort_expressions, walk_expr_children,
};
pub fn not_argument(value0: *mut PgNode) -> Result<[u64; 4], SiftError> {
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
pub fn nonnullable(value0: u64) -> Result<*mut PgNode, SiftError> {
    let p0 = u2p(value0);

    pg::ast_nonnullable(unsafe { PgRef::from_raw(p0) })
}
pub fn varnos(value0: *mut PgNode, value1: *mut PgNode, value2: u64) -> Result<*mut PgNode, SiftError> {
    let p0 = value0;
    let p1 = value1;

    Ok(if value2 == u64::MAX { pg::ast_varnos(p1, p0)? } else { pg::ast_varnos_at_level(p1, p0, value2 as i64)? })
}
pub(crate) use pg::bool_const;
pub fn coerce(value0: u64, value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok((pg::ast_coerce(unsafe { PgRef::from_raw(u2p(value0)) }, value1, value2, value3 as i64, value4)?) as usize
        as u64)
}
pub fn make_string(value0: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_string(value0, 0)?) as usize as u64)
}
pub fn make_alias(value0: *mut PgNode, value1: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_alias(value0, 0, value1)?) as usize as u64)
}
pub(crate) use pg::from_expr;
pub fn make_func(value0: u64, value1: u64, value2: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_func(value0, value1, value2, 0, 0, 0)?) as usize as u64)
}
pub fn var_from_entry(value0: u64, value1: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::var_from_entry(value0, value1)?) as usize as u64)
}
