#![forbid(unsafe_code)]

//! High-performance, memory-bounded hash tables, partitioned group spill, and exact/tiered
//! distinct engines for Sift aggregation (`sift-ht`).
//!
//! - [`salted`]: SwissTable-style 16-way salted hash table (`SaltedHt`) using `sift-simd`
//!   `ht_match16` & `ht_next_occupied`, power-of-2 growth with `work_mem` cap, and batch ops.
//! - [`twolevel`]: ClickHouse-style 256-bucket `TwoLevelHt` with automatic single-level ->
//!   256-bucket escalation, LRU coldest-bucket eviction, and zero-copy per-bucket parallel merge.
//! - [`spill`]: Memory-budgeted hash-partitioned `GroupSpill` over `H: Host` and `BufFile`s with
//!   multi-pass recursive re-partitioning and sorted-run skew fallback.
//! - [`distinct`]: Exact spillable `DistinctSet`, 4-tier `TieredSet`, 64-arm `FusedDistinct`,
//!   per-dictionary `DictSeen`, and `GenericInterner`.

pub mod distinct;
pub mod exists_driver;
pub mod exists_plan;
pub mod fuse_plan;
pub mod fuse_safety;
pub mod hash;
pub mod hybrid_driver;
pub mod hybrid_plan;
pub mod jsonb_qual;
pub mod jsonb_rules;
pub mod jsonb_vars;
pub mod lateral_driver;
pub mod lateral_plan;
pub mod rec;
pub mod salted;
pub mod sip;
pub mod slot;
pub mod spill;
pub mod spill_plan;
pub mod twolevel;

pub use distinct::{
    DICTSEEN_MAX_BYTES, DICTSEEN_MAX_CODES, DictSeen, DictSrc, DistinctKey, DistinctSet,
    DistinctU64, FusedDistinct,
};
pub use hash::{
    canon_f64_bits, du64_mix, du64_pair_hash, hash_bytes, hash_lenpfx, hash_radix, hash_salt, hash1,
};
pub use salted::{
    CTRL_EMPTY, HT_GROUP_WIDTH, HT_MAX_LOAD_DEN, HT_MAX_LOAD_NUM, HtConfig, InlineKey16, SaltedHt,
    UpsertOutcome,
};
pub use spill::{GroupSpill, MemSpillStore, RecShape, SpillFile, SpillStore};
pub use twolevel::{TWOLEVEL_THRESHOLD, TwoLevelHt, TwoLevelLoc, TwoLevelUpsert};
