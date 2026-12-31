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
