#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

//! Shared-memory concurrency primitives with compile-time lock ordering.
//!
//! Encapsulates all `unsafe` shared-memory, `LWLock`, seqlock, and DSA pointer
//! abstractions behind safe, lifetime-checked Rust APIs so higher crates
//! (`sift-quarantine`, `sift-maint`) remain `#![forbid(unsafe_code)]`.

pub mod budget;
pub mod combiner;
pub mod dhash;
pub mod dsmreg;
pub mod epoch;
pub mod host;
pub mod lease;
pub mod lock;
pub mod manifest;
pub mod morsel;
pub mod morsel_test_ops;
pub mod retired;
pub mod ring_test_ops;
pub mod tid_lease;
pub mod vis;

pub use budget::{
    ADMIT_SOFT_PCT, AdmitState, ExitHookRegistry, MemAdmission, SHM_BEFORE_EXIT_CBS_MAX,
    SHM_DSA_EXIT_CBS_MAX,
};
pub use combiner::{
    COMB_BATCH_MAX, COMB_HOT_EPOCHS, COMB_HOT_STREAK, COMB_MAX_RETRIES, COMB_MAX_SLOTS, COMB_NONE,
    COMB_POOL_SLOTS, COMB_SHARDS, CombBatch, CombHeader, CombOps, CombOutcome, CombPool, CombQueue,
    CombState, WaitListCombiner,
};
pub use dhash::{DHASH_INIT_BUCKETS, DHASH_MAX_BUCKETS, DHASH_SHARDS, DHashPin, ShmDHash};
pub use epoch::{STRUCT_READERS, StructEpochGuard, StructEpochStats, StructEpochTable};
pub use host::{DsaHandle, LwMode, RawLwLock, ShmHost, StdShmHost};
pub use lease::{
    LEASE_CLAIM_SHARDS, LEASE_GEN_CHUNK, LEASE_PAGES, LEASE_PROBES, LEASE_SCALE_CAP, LEASE_SLOTS,
    LEASE_VBLOCK_CHUNK, LeaseClaimShard, LeaseClaimShardGuard, LeaseKind, LeaseSlot,
    MetaLeaseTable, lease_slot_count,
};
pub use lock::{
    LEVEL_CLAIM_SHARD, LEVEL_DHASH_SHARD, LEVEL_LEASE_SLOT, LEVEL_MAINT_SCHED, LEVEL_NONE,
    LEVEL_QUAR_SHM, LEVEL_RETIRED, LEVEL_UNLEASED, LockToken, SIFT_DSM_CODE_ID_BYTES, Seqlock,
    ShmLock, ShmReadGuard, ShmRegion, ShmRegionError, ShmWriteGuard,
};
pub use manifest::{IndexMetaSnapshot, ManifestBus};
pub use morsel::{
    AtomicBound, MORSEL_LANES, MORSEL_MAX, Morsel, MorselLane, MorselLanePlan, MorselQueue,
    morsel_run,
};
pub use retired::{RETIRED_PER_SHARD, RETIRED_PROBES, RETIRED_SHARDS, RETIRED_SLOTS, RetiredPools};
pub use tid_lease::{
    SIFT_SHM_TID_LEASES, SIFT_TID_DYN_CHUNK_SLOTS, SIFT_TID_DYN_MAX_CHUNKS, SIFT_TID_PER_SHARD,
    SIFT_TID_SHARDS, SIFT_UNLEASED_CAP, TidLeaseHandle, TidLeaseTable,
};

/// Block number within a PostgreSQL relation file.
pub type BlockNumber = u32;

/// PostgreSQL object identifier.
pub type Oid = u32;

/// Relation file locator `(spc, db, rel_number)` matching PG `RelFileLocator`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RelFileLocator {
    pub spc_oid: Oid,
    pub db_oid: Oid,
    pub rel_number: u32,
}

impl RelFileLocator {
    #[inline]
    pub const fn new(spc_oid: Oid, db_oid: Oid, rel_number: u32) -> Self {
        Self {
            spc_oid,
            db_oid,
            rel_number,
        }
    }

    #[inline]
    pub const fn hash32(self) -> u32 {
        let x = ((self.spc_oid as u64) << 32) ^ (self.db_oid as u64);
        let y = fold64(x, self.rel_number as u64);
        let h = fmix64(y);
        (h ^ (h >> 32)) as u32
    }

    #[inline]
    pub const fn hash64(self) -> u64 {
        let x = ((self.spc_oid as u64) << 32) | (self.db_oid as u64);
        fmix64(fold64(x, self.rel_number as u64))
    }
}

/// Murmur3 32-bit and 64-bit finalizers matching `sift_fmix32` / `sift_fmix64`.
pub use sift_abi::hash::{fmix32, fmix64};

/// Mix two 64-bit words matching `sift_fold64`.
#[inline]
pub const fn fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ b.wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
}

/// Saturating atomic subtraction on `AtomicU32` (MSRV-safe across Rust 1.90..1.97+).
#[inline]
pub fn atomic_sub_sat_u32(v: &core::sync::atomic::AtomicU32, sub: u32) {
    let mut cur = v.load(core::sync::atomic::Ordering::Acquire);
    while let Err(actual) = v.compare_exchange_weak(
        cur,
        cur.saturating_sub(sub),
        core::sync::atomic::Ordering::AcqRel,
        core::sync::atomic::Ordering::Acquire,
    ) {
        cur = actual;
    }
}
