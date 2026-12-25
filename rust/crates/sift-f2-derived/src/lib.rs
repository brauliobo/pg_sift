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
pub mod orchestrate;
pub mod parallel;
pub mod proj;
pub mod rdep;
pub mod record;
pub mod refresh;
pub mod retention;
pub mod schedule_exec;
pub mod status;
pub mod v4_leaf;
pub(crate) mod wire_io;

pub use epoch_tree::{
    DerivedBlockAlloc, EpochTreeReadResult, EpochTreeWriteResult, FsmDerivedAlloc, PriorEpochTree,
    ShadowDerivedAlloc, epoch_chain_pages, epoch_tree_max_pages, epochs_unchanged,
    inline_epoch_bytes, lookup_epoch_tree, read_epoch_chain, read_epoch_tree,
    scan_epoch_tree_range, tree_shape_levels, write_epoch_chain, write_epoch_tree,
};
pub use ledger::{
    DerivedLedger, DerivedLedgerVersion, LedgerReadMode, LedgerWriteOptions, LedgerWriteResult,
    SIFT_DERIVED_DIAG_HAS_DIRTY, compute_retired_blocks, compute_retired_payloads, read_ledger,
    retain_superseded_records, validate_record, write_ledger,
};
pub use lookup::{
    DepsRefRec, GranuleDepsInput, LookupDepsHdr, LookupDepsPoolTrailer, LookupDepsReader,
    LookupDepsSlot, LookupDepsWriter, LookupDirtyView, LookupPartImpact, LookupProbeCache,
    LookupRawCube, LookupRawHdr, LookupRouteHdr, LookupRouteReader, SIFT_LDEP_CODEC_BLOOM_ONLY,
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF,
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS,
    SIFT_LDEP_HDR_REFS_POOLED, SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_CANDIDATE_ONLY,
    SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_HAS_REFS, SIFT_LDEP_SLOT_MAP_COMPLETE,
    SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2,
    SIFT_LOOKUP_IMPACT_ENTITY, SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_MAPPING,
    SIFT_LOOKUP_IMPACT_NONE, SIFT_LOOKUP_IMPACT_ROUTE_ONLY, SIFT_LOOKUP_IMPACT_UNUSED,
    SIFT_LOOKUP_RAW_MAGIC, SIFT_LOOKUP_RAW_VERSION, SIFT_LOOKUP_ROUTE_MAGIC,
    SIFT_LOOKUP_ROUTE_VERSION, compute_route_view_hash, decode_lookup_raw_cube, decode_packed_fk,
    decode_sorted_dict, encode_lookup_raw_cube, encode_lookup_route, encode_packed_fks,
    encode_sorted_dict, ldep_fk_bit_width, ldep_pack_bits, ldep_packed_bytes, ldep_unpack_bits,
    lookup_bloom_mask, lookup_spec_sig, lookup_spec_valid, make_lookup_spec, map_key_hash,
    plan_part_impact,
};
pub use proj::{
    ProjColumn, ProjHostVis, ProjKey, ProjLayoutCol, ProjLink, ProjOverlay, ProjPartServe,
    ProjRole, ProjScanBinding, ProjServe, ProjServeIn, ProjSpans, ProjSpec, ProjVisIn, ProjWhy,
    SIFT_PROJ_MAX_COLS, SIFT_PROJ_OVERLAY_DEAD_DENOM, SIFT_PROJ_PART_ID,
    SIFT_PROJ_SORT_DV_OVERLAY_MAX, SIFT_PROJLINK_HAS_WHERE_EXC, proj_layout, proj_link_of,
    proj_spec_uses, proj_vis_class,
};
pub use rdep::{
    RdepBuilder, RdepDirHdr, RdepEntry, RdepReader, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP, SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
    SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS, SIFT_RDEP_ENC_SINGLETON,
    SIFT_RDEP_MAGIC, SIFT_RDEP_VERSION, encode_composite, rdep_i64_key, svarint_get, svarint_put,
    varint_get, varint_put,
};
pub use record::{
    DerivedCubeBinding, DerivedListPart, DerivedPayloadRange, DerivedRecord, DerivedRepackSet,
    INVALID_BLOCK_NUMBER, INVALID_FULL_XID, PartDesc, SIFT_BOUND_BYTES,
    SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_MAX_PAYLOAD_LEVELS,
    SIFT_DERIVED_PART_ID, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN, SIFT_LOOKUP_ROUTE_MAX_LEAVES,
    SIFT_LOOKUP_ROUTE_SRC_GEN, SIFT_MANIFEST_TIME_COLS, SIFT_PART_DESC_DV_META,
    SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_EXACT_MASK, SIFT_PART_DESC_HAS_DELTA_TAIL,
    SIFT_PART_DESC_KNOWN_SECTIONS, SIFT_PART_DESC_MEMBER_BLOOM, SIFT_PART_DESC_VARIANT_EXC,
    SIFT_PREAGG_DEAD_PCT, SIFT_SCOPE_STAGING_SRC_GEN, apply_conn_stamp_cert, is_contrib_node,
    is_lookup_route_gen, is_synthetic_gen, part_repack_payloads,
};
pub use refresh::{
    BuildSpan, DerivedCoverage, DerivedLeafInput, DirtyPlan, DirtyPlanOptions, DirtyRangeWork,
    EvalPredicate, InspectReport, ParallelWorkerEnv, PartDisp, PartPlan, PreReclaimState,
    RefreshBudget, RefreshSchedulePolicy, RefreshStepOutcome, SIFT_BASE_COMPRESSED,
    SIFT_BASE_L0_PUBLISHED, SIFT_BASE_L0_ROWS, SIFT_BASE_REBUILT, SIFT_DDEFER_BUDGET,
    SIFT_DDEFER_CURSOR, SIFT_DDEFER_LOCK_WAITER, SIFT_DDEFER_UNSETTLED_CARRY,
    SIFT_DERIVED_PRE_BLOAT_PCT, SIFT_DREBUILD_COL_DELTA, SIFT_DREBUILD_DICT_OR_META,
    SIFT_DREBUILD_DV, SIFT_DREBUILD_FULL_PART, SIFT_DREBUILD_LINEAGE, SIFT_DREBUILD_LOOKUP,
    SIFT_DREBUILD_NEW_PART, SIFT_DREBUILD_UNSETTLED_DV, SIFT_REFRESH_BUILDING_FAST,
    SIFT_REFRESH_BUILDING_SCOPE, SourcePart, TriBool, build_dirty_plan, build_span,
    build_span_level, classify_leaf, compute_tail_cut, derived_building_flag,
    derived_refresh_max_workers, effective_dirty_rows, effective_parallel_workers,
    eval_derived_predicate, eval_pre_reclaim, execute_refresh_step, inspect_ledger,
    is_derived_building, parallel_build_admit_count, parallel_refresh_min_parts,
    plan_idle_tail_relocation, scope_should_apply_step_cap, scope_should_incremental_refresh,
    split_and_bisect_dirty_plan,
};
pub use v4_leaf::{
    Lz4Codec, V4_FULL_PARTS_CAP, V4_STAMPS_CAP, V4LeafDecodeResult, V4LeafPack, V4LeafReadMode,
    decode_v4_leaf, decode_v4_leaf_one,
};

pub use sift_f2_wire::epoch_wire::{EpochKey, SiftDerivedEpoch, SortedEpochs};
