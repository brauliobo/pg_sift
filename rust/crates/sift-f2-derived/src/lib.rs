#![forbid(unsafe_code)]

//! Format 2.0–2.5 Derived Index AM Framework (`sift-f2-derived`):
//! - Derived Ledger (`DerivedRootV0..V4` `PGD1..PGD4`), 384 B `DerivedRecord` /
//!   48 B normalized V4 slices, scratch-safe LZ4 `V4LeafPack`, exhaustive
//!   `V4LeafReadMode`, and `ledger_retain` MVCC retention & FSM release
//! - CoW `EpochTree` (`PGE1..PGE3`) enforcing strongly-typed
//!   `EpochKey { part_id, src_gen }` ordering across multi-partition relations
//! - Dirty-Plan incremental refresh, resume watermark persistence, budget-bounded
//!   steps, idle-tail relocation, scheduling, coverage classification, predicate
//!   evaluation, and ledger inspection
//! - Lookup Dependency Engine (`LDEP` ver 1/2, `RDEP` adaptive reverse postings,
//!   `SEC_LOOKUP_ROUTE`, `SEC_LOOKUP_RAW_CUBE`, impact propagation & probe cache)
//! - `sift_proj` Projection Overlay, freshness rules, span range resolution, and
//!   `Arc`-backed scan binding (`DerivedCubeBinding`)

pub mod check;
pub mod demand;
pub mod dir_codec;
pub mod epoch_tree;
pub mod host_io;
pub mod ledger;
pub mod ledger_ops;
pub mod lookup;
pub mod lookup_deps_ops;
pub mod orchestrate;
pub mod parallel;
pub mod pdl_consts;
pub mod proj;
pub mod rdep;
pub mod record;
pub mod refresh;
pub mod retention;
pub mod schedule_exec;
pub mod status;
pub mod v4;

pub use ledger::SIFT_DERIVED_DIAG_HAS_DIRTY;
pub use lookup::{
    DepsRefRec, GranuleDepsInput, LookupDepsHdr, LookupDepsSlot, LookupDepsWriter, MergeSlotAction,
    SIFT_LDEP_CODEC_BLOOM_ONLY, SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE,
    SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP,
    SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_REFS_POOLED, SIFT_LDEP_SLOT_BYPASS,
    SIFT_LDEP_SLOT_CANDIDATE_ONLY, SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_HAS_REFS,
    SIFT_LDEP_SLOT_MAP_COMPLETE, SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION,
    SIFT_LOOKUP_DEPS_VERSION_V2, SIFT_LOOKUP_IMPACT_ENTITY, SIFT_LOOKUP_IMPACT_FULL,
    SIFT_LOOKUP_IMPACT_MAPPING, SIFT_LOOKUP_IMPACT_ROUTE_ONLY, SIFT_LOOKUP_IMPACT_UNUSED,
    decide_merge_slot_rdep, ldep_unpack_bits, lookup_route_rdep_budget, lookup_route_record_cap,
    make_lookup_spec,
};
pub use proj::{
    ProjColumn, ProjHostVis, ProjKey, ProjLink, ProjOverlay, ProjServe, ProjServeIn, ProjSpec,
    ProjVisIn, ProjWhy, SIFT_PROJ_MAX_COLS, SIFT_PROJ_OVERLAY_DEAD_DENOM,
    SIFT_PROJ_SORT_DV_OVERLAY_MAX, proj_link_of, proj_spec_uses, proj_vis_class,
};
pub use rdep::{
    SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
    svarint_get, varint_get, varint_put,
};
pub use record::{
    DerivedRecord, INVALID_BLOCK_NUMBER, PartDesc, SIFT_BOUND_BYTES, SIFT_DERIVED_CONTRIB_GEN_BASE,
    SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_PART_ID, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN,
    SIFT_LOOKUP_ROUTE_MAX_LEAVES, SIFT_LOOKUP_ROUTE_SRC_GEN, apply_conn_stamp_cert,
    is_lookup_route_gen, is_synthetic_gen,
};

pub use sift_f2_wire::epoch_wire::{EpochKey, SiftDerivedEpoch};
