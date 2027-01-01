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
pub(crate) fn replace_expr_kids<'pg>(
    n: NodeOpt<'pg>,
    f: &mut impl FnMut(NodeOpt<'pg>) -> Result<NodeOpt<'pg>, sift_host::SiftError>,
) -> Result<NodeOpt<'pg>, sift_host::SiftError> {
    replace_kids(n, crate::plan::bridge::pg::expr_kids(n.cast(), true)?, f)
}

#[cfg(feature = "host-pg")]
fn replace_kids<'pg>(
    n: NodeOpt<'pg>,
    kids: crate::plan::cte::tree::TreeChildren,
    f: &mut impl FnMut(NodeOpt<'pg>) -> Result<NodeOpt<'pg>, sift_host::SiftError>,
) -> Result<NodeOpt<'pg>, sift_host::SiftError> {
    let mut buffer = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        let child = f(unsafe { borrow_node(k) })?;
        buffer.push(crate::plan::join::pg::u64_p(child.node()));
    }
    let result = crate::plan::bridge::pg::expr_replace_kids(n.node(), &mut buffer)?;
    Ok(unsafe { borrow_node(crate::pg::node_ptr(result)) })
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
