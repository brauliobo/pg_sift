//! Sharded `TidLeaseTable` with dynamic overflow chunks (`src/core/shm/lease.c` & `tid_dyn.c`).
//!
//! Tracks the lowest virtual block (`lo`) each active backend may still insert into
//! so VACUUM can safely compute `tid_lease_floor` without blocking writers.
//! When a shard's 32 inline slots are full, lazily allocates up to `32 × 64 = 2048`
//! dynamic overflow slots per shard (`262,144` cluster-wide) eliminating the `floor = 0` stall.

pub(crate) const SIFT_SHM_TID_LEASES: usize = 4096;
pub(crate) const SIFT_TID_SHARDS: usize = 128;
pub(crate) const SIFT_TID_PER_SHARD: usize = SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS;

const _: () = assert!(SIFT_SHM_TID_LEASES == SIFT_TID_SHARDS * SIFT_TID_PER_SHARD);
