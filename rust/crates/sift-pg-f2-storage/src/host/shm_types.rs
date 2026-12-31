use super::*;
pub use sift_maint::sched::request::{CMaintClaim, CMaintCursor, CMaintReq};
#[repr(C)]
#[derive(Debug)]
pub struct CCombPool {
    pub shard: [CCombShard; SIFT_COMB_SHARDS],
}
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CCombShard {
    pub free_mask: core::sync::atomic::AtomicU64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashPin {
    pub node_dp: u64,
    pub val: *mut c_void,
}
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::CDHashLocal;
