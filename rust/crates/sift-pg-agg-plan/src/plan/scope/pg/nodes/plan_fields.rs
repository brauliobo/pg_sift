use super::*;
use sift_abi::PgNode;
pub fn specialjoininfo_jointype_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::SpecialJoinInfo>(&n);
    let jt = node.map_or(0, |v| v.jointype().0 as u64);
    let mr = node.map_or(0, |v| u64_p(v.min_righthand().as_ptr()));
    let sr = node.map_or(0, |v| u64_p(v.syn_righthand().as_ptr()));
    Ok((
        match jt {
            0 => 0,
            4 => 4,
            1 => 1,
            _ => 99,
        },
        mr,
        sr,
    ))
}
pub fn grouppathextradata_havingqual(a: crate::plan::scope::pg_leaf::GroupExtra<'_>) -> Result<u64, SiftError> {
    Ok(a.map_or(0, |extra| unsafe { u64_p(sift_pg_sys::pg_group_extra_having(extra.as_ptr().cast())) }))
}
pub fn is_scope_path(path: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Path>) -> bool {
    path.node()
        .cast::<sift_pg_sys::pg::CustomPath>()
        .is_some_and(|custom| custom.methods() == (&raw const pg_leaf::sift_agg_scope_path_methods).cast())
}
use crate::pg::planner_node;

use sift_pg_sys::pg as pg_type;
