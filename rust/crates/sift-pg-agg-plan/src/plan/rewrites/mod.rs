#[cfg(feature = "host-pg")]
pub mod flat;
#[cfg(feature = "host-pg")]
pub mod offset_sums;
#[cfg(feature = "host-pg")]
pub mod partition;
#[cfg(feature = "host-pg")]
pub mod partition_sig;
#[cfg(feature = "host-pg")]
pub mod path_build;
#[cfg(feature = "host-pg")]
pub mod pk_strip;
#[cfg(feature = "host-pg")]
pub mod plan;
#[cfg(feature = "host-pg")]
pub mod plan_compile;
#[cfg(feature = "host-pg")]
pub mod plan_paths;
#[cfg(feature = "host-pg")]
pub mod planner;
#[cfg(feature = "host-pg")]
pub mod union_collapse;
#[cfg(feature = "host-pg")]
pub mod union_emit;

#[cfg(feature = "host-pg")]
fn node_ptr<T>(v: Option<sift_pg_base::pg::borrow::PgRef<'_, T>>) -> *mut sift_abi::PgNode {
    v.map_or(core::ptr::null_mut(), |v| v.as_ptr().cast())
}

#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
#[cfg(feature = "host-pg")]
use sift_pg_sys::pg::Node;

#[cfg(feature = "host-pg")]
fn children(
    node: PgRef<'_, Node>,
    mutate: bool,
    query_flags: Option<i32>,
) -> Result<impl ExactSizeIterator<Item = Option<PgRef<'_, Node>>>, sift_host::SiftError> {
    use crate::plan::bridge::pg::{expr_kids, query_kids, tag_of};
    let p = node.as_ptr().cast();
    let items = if let Some(flags) = query_flags
        && tag_of(p) == crate::plan::abi::rewrite::REWRITE_TAG_QUERY
    {
        query_kids(p, mutate, flags)?
    } else {
        expr_kids(p, mutate)?
    };
    // SAFETY: these children belong to the borrowed tree and share its planner context.
    Ok(items.map(|p| unsafe { PgRef::from_raw(p.cast()) }))
}
