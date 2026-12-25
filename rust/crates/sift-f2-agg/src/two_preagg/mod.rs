//! Two-Level Pre-Aggregate Execution Engine (`src/col/f2/agg/two_preagg*.c`).
//!
//! Combines:
//! - Typestate [`TwoPreaggBuilder`] -> [`TwoPreaggCtx`] with `Option<RangeDimState>`,
//!   `Option<&StarDim>`, and exhaustive `SpineKeyKind::from_oid` ([`ctx`])
//! - Multi-arm [`TwoSharedScan`] with `'static` `OwnedColVec` [`SharedDimCache`],
//!   non-aliasing [`SharedSelId`], `Arc<DerivedListPart>` MVCC validation, and
//!   parallel preagg worker merging ([`shared`]).

pub mod cohort;
pub mod comp_exec;
pub mod ctx;
pub mod derived_bind;
pub mod derived_keys;
pub mod fold_engine;
pub mod mvcc_slab;
pub mod par_reduce;
pub mod shared;
pub mod shared_coord;
pub mod worker_pool;

pub use ctx::{RangeDimState, SpineProbeCache, StarDim, TwoPreaggBuilder, TwoPreaggCtx};
pub use mvcc_slab::{
    FIRST_NORMAL_XID, InjKeyCell, InjKeySet, MvccEntryVerdict, SlabPullColKey,
    common_grouping_key_mask, eval_mvcc_cache_entry, find_slab_pull_col, find_slab_pull_mask,
    fmix64, mvcc_from_xid, xid_precedes,
};
pub use shared::{
    DerivedMvccVerdict, SharedDimCache, SharedDimKey, SharedSelId, SharedSelMask, SharedSelSpec,
    TwoSharedScan, merge_parallel_preagg_groups, validate_derived_mvcc,
};
