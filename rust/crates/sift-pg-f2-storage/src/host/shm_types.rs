use super::*;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintClaim {
    pub slot: i32,
    pub generation: u32,
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: u32,
    pub part_id: u64,
    pub score: u32,
    pub failures: u32,
    pub enqueued_at: i64,
    pub prepared_xid: u32,
    pub _pad0: u32,
    pub cursor: CMaintCursor,
    pub part_key: CMaintPartKey8,
    pub prior_done: u64,
    pub prior_total: u64,
    pub prior_bytes_written: u64,
    pub quanta: u8,
    pub _pad1: [u8; 7],
    pub first_due: i64,
}
sift_pg_base::from_zeros!(CMaintClaim);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintCursor {
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub retry: u32,
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub _pad: u8,
    pub compact_part: u64,
}
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CMaintPartKey8 {
    pub raw: [u8; SIFT_BOUND_BYTES],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintReq {
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: i32,
    pub urgency: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub wake_backoff: bool,
    pub _pad1: [u8; 7],
    pub not_before: i64,
    pub prepared_xid: u32,
    pub _pad2: u32,
    pub horizon: u64,
    pub part_key: CMaintPartKey8,
}
sift_pg_base::from_zeros!(CMaintReq);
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
