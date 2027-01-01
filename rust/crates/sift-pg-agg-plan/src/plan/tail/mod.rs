#[cfg(feature = "host-pg")]
use crate::{
    pg::{NodeOpt, borrow_node},
    plan::bridge::pg_ast::NodePtr,
};
#[cfg(feature = "host-pg")]
pub mod key_push;
#[cfg(feature = "host-pg")]
pub mod key_push_filter;
#[cfg(feature = "host-pg")]
pub mod lateral_arms;
#[cfg(feature = "host-pg")]
pub mod lateral_union;
#[cfg(feature = "host-pg")]
pub mod order_paths;
#[cfg(feature = "host-pg")]
pub mod order_push;
#[cfg(feature = "host-pg")]
pub mod placeholder;
#[cfg(feature = "host-pg")]
pub mod plan;
#[cfg(feature = "host-pg")]
pub mod rows_out;
#[cfg(feature = "host-pg")]
pub mod topk_hooks;
#[cfg(feature = "host-pg")]
pub mod topn_cost;
#[cfg(feature = "host-pg")]
pub mod topn_rows;

#[cfg(feature = "host-pg")]
pub(crate) fn replace_expr_kids(
    n: NodeOpt<'_>,
    f: &mut impl FnMut(NodeOpt<'_>) -> Result<u64, sift_host::SiftError>,
) -> Result<u64, sift_host::SiftError> {
    let kids = crate::plan::bridge::pg::expr_kids(n.cast(), true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(f(unsafe { borrow_node(k) })?);
    }
    crate::plan::bridge::pg::expr_replace_kids(n.cast(), &nkids)
}

#[cfg(feature = "host-pg")]
pub(crate) fn any_expr_kid<'pg>(
    n: NodeOpt<'pg>,
    f: &mut impl FnMut(NodeOpt<'pg>) -> Result<bool, sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    for k in crate::plan::bridge::pg::expr_kids(n.cast(), false)? {
        if f(unsafe { borrow_node(k) })? {
            return Ok(true);
        }
    }
    Ok(false)
}
