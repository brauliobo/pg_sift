//! Sharded retired metadata page pools (`src/core/shm/lease_retired.c`).
//!
//! When a [`crate::MetaLeaseTable`] slot is evicted while still holding unused
//! metadata pages, those pages are published into [`RetiredPools`] under
//! `LEVEL_RETIRED` (strictly greater than `LEVEL_CLAIM_SHARD` and `LEVEL_LEASE_SLOT`).

pub(crate) const RETIRED_SLOTS: usize = 1024;
pub(crate) const RETIRED_SHARDS: usize = 16;
pub(crate) const RETIRED_PER_SHARD: usize = RETIRED_SLOTS / RETIRED_SHARDS;

const _: () = assert!(RETIRED_SLOTS == RETIRED_SHARDS * RETIRED_PER_SHARD);
