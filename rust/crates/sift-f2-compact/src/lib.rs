#![forbid(unsafe_code)]

//! Format 2.0–2.5 LSM Compaction Planner & Executor, Durable `TransformLog`
//! (`TRMR` / `TRME` v1..v2 / `TRMC` + bit-58 per-column lineage digests),
//! Vacuum / Seal / Visibility-Map Capture, Sparse Vacuum, and Retention
//! Partition Drop (`sift-f2-compact`).

pub mod compact_core_wire_types;
pub mod compact_corr_row_records;
pub mod compact_digest_wire_types;
pub mod compact_exec;
pub mod compact_hybrid_ops_wire_types;
pub mod compact_lineage_abi_types;
pub mod compact_xform_draft_abi_types;
pub mod compact_xform_ops_wire_types;
pub mod dict;
pub mod digest;
pub mod drop;
pub mod epoch;
pub mod hybrid;
pub mod hybrid_codecs;
pub mod hybrid_emit;
pub mod hybrid_ops;
pub mod hybrid_splice;
pub mod lineage_codec;
pub mod merge_order;
pub mod plan;
pub mod resolved_chain;
pub mod root_cache;
pub mod sink;
pub mod skip_splice;
pub mod strays;
pub mod tiered;
pub mod transform_resolve;
pub mod vac;
pub mod vacuum;
pub mod visit;
pub mod vm;
pub mod write_outputs;
pub mod xform;
pub mod xform_draft;
pub mod xform_wire;

pub use crate::hybrid_emit::EmitInPartMeta;
pub use crate::hybrid_emit::EmitOutGranMeta;
pub use crate::hybrid_emit::ExcRaw;
pub use crate::hybrid_emit::RangeZoneRaw;
pub use crate::hybrid_emit::RowVerRaw;
pub use crate::hybrid_emit::TStrideRaw;
pub use crate::hybrid_emit::ZoneRaw;
pub use crate::hybrid_emit::assemble_emit_granule_meta;
pub use crate::hybrid_emit::point_leaf_has_exception;
pub use crate::hybrid_splice::PreaggBudgetState;
pub use crate::hybrid_splice::SpliceCellErr;
pub use crate::hybrid_splice::SpliceCubeInfo;
pub use crate::hybrid_splice::SpliceRemapCtx;
pub use crate::hybrid_splice::assemble_derived_list_wire;
pub use crate::hybrid_splice::splice_cells_in_place;
pub use crate::vac::maint_exec::MaintStepCtx;
pub use crate::vac::maint_exec::MaintStepHost;
pub use crate::vac::maint_exec::run_maint_step;
pub use crate::vac::maint_exec::run_note_flushes;
pub use crate::vac::orch::CleanStampCheck;
pub use crate::vac::orch::CompactWalkHost;
pub use crate::vac::orch::VacCompactPartCtx;
pub use crate::vac::orch::VacCompactPartHost;
pub use crate::vac::orch::VacGroupSummary;
pub use crate::vac::orch::VacMaintCursor;
pub use crate::vac::orch::VacPartInfo;
pub use crate::vac::orch::clean_stamp_matches;
pub use crate::vac::orch::maint_job_of;
pub use crate::vac::orch::resolve_compact_policy;
pub use crate::vac::orch::run_vac_compact_partition;
pub use crate::vac::request::AskedKey;
pub use crate::vac::request::MaintReqQueue;
pub use crate::vac::request::SealPartSummary;
pub use crate::vac::request::VacSealHost;
pub use crate::vac::request::apply_settle_or_seal_parts;
pub use crate::vac::request::find_hopeless_light_groups;
pub use crate::vac::request::scan_unsealed_parts;
pub use crate::vac::request::select_settled_l0_indices;
pub use crate::vac::run_exec::VacRunMainHost;
pub use crate::vac::run_exec::run_fold_high_cd;
pub use crate::vac::run_exec::run_hand_off;
pub use crate::vac::run_exec::run_vacuum_step_body;
pub use crate::vac::run_exec::scan_clean_maint_entries;
pub use crate::vac::sweep::SweepInputs;
pub use crate::vac::sweep::VacSweepHost;
pub use crate::vac::tail::RelocInputs;
pub use crate::vac::tail::VacTailHost;
pub use crate::xform::ResolveHost;
pub use crate::xform::RootDirData;
pub use crate::xform::XformEventData;
pub use crate::xform::build_scope_log_wire;
pub use crate::xform::check_has_folded_events;
pub use crate::xform::collect_preagg_corrs_bfs;
pub use crate::xform::collect_source_gens_bfs;
pub use crate::xform::compute_prune_plan;
pub use crate::xform::max_seq_at_manifest_version;
pub use crate::xform::resolve_preagg_chain;
pub use crate::xform_draft::DraftBuildOut;
pub use crate::xform_draft::DraftColLineageInput;
pub use crate::xform_draft::DraftDictInput;
pub use crate::xform_draft::DraftGranFoldInput;
pub use crate::xform_draft::DraftSrcInput;
pub use crate::xform_draft::FoldedRowInput;
pub use crate::xform_draft::build_draft_core;
pub use crate::xform_draft::build_fold_corrections;
pub use crate::xform_draft::build_legacy_lineage_fallback;
pub use crate::xform_draft::draft_from_legacy_slng;
pub use crate::xform_draft::encode_corr_section_wire;
pub use crate::xform_draft::should_skip_noop_drafts;
pub use compact_exec::{
    AdoptDelRec, FilterRowOutcome, classify_filter_row, collect_set_bit_rows, compute_granule_ends,
    group_par_join_buckets, keep_meanwhile_entry, keep_unsettled_entry, plan_par_compaction, plan_write_outputs,
    run_adopt_deletes,
};
pub use dict::{CodeMap, SourceCodeMaps, StringDict, merge_dicts};
pub use digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageHdr, CompactLineageSrc, SIFT_CLNG_GRANULE_CONCAT,
    SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_WHOLE_PARTS,
};
pub use drop::drop_cutoff_units;
pub use epoch::{
    CompactCut, EpochKind, SIFT_EPOCH_JOIN_MAX, SIFT_EPOCH_NULL, bounds_hold, epoch_of, epoch_of_part,
    parse_epoch_spec, part_flag,
};
pub use hybrid::{HybClassItem, SIFT_KEY_BYTES_MAX, hyb_class_close, sort_class_items};
pub use hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, UnionDictOutcome, build_union_str_dict, hyb_granule_codec_bad,
    splice_key_marks_bytes,
};
pub use hybrid_ops::{
    EmitGranSummary, RemapChunkRef, assemble_point_dir_wire, build_remap_granule_layout, choose_subrange_splits,
    classify_granule_xids, compute_emit_dir_layout, compute_time_strides, compute_zone_f8, compute_zone_int,
    cubes_read_str_codes, hybrid_granule_xid_passable, hybrid_parts_disjoint, hybrid_pass_should_freeze,
    match_interleave_rew_lineage, merge_derived_dicts, pack_str_dict_flat, plan_hyb_fill_chunks,
    serialize_derived_dict,
};
pub use lineage_codec::{
    DictMapLookup, HybridRunGran, LineageBlobCheck, SourceGenMatch, lineage_dict_map_lookup, lineage_gmap_is_concat,
    match_lineage_source_gens, validate_lineage_blob,
};
pub use plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates, plan_compact_all_with_hooks,
    plan_compact_with_hooks,
};
pub use root_cache::{CacheExtent, PinnedRootRef, RelLocator, RootCache, RootPinId, ScopeRefKey};
pub use skip_splice::{
    GenericDraftPartIn, LineageDictInput, LineageGranInput, LineageSrcInput, SkipInPart, SkipOutGran,
    build_lineage_section_wire, capture_generic_draft_parts, splice_skip_index_section,
};
pub use strays::{PlanHooks, PlanPhase};
pub use tiered::{
    SIFT_COMPACT_FANOUT, SIFT_COMPACT_L0_BYTES, SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX, SIFT_COMPACT_L0_SHARE,
    SIFT_COMPACT_L1_MAX, SIFT_COMPACT_SMALL_MIN, dead_due,
};
pub use vacuum::{
    VacCompactReqClass, vac_classify_compact_request, vac_defer_l2_tiered, vac_fsm_reusable_total, vac_index_fold_due,
    vac_rewrite_output_budget,
};
pub use vm::{SIFT_VM_ALL_VISIBLE_BITS, SIFT_VM_BLOCKS_PER_WORD, vm_blk_bit};
pub use xform_wire::{
    CorrParseErr, EventParseErr, OutIdxEntry, RootParseErr, XformEvCache, build_root_part_wire,
    compact_par_share_slices, encode_event_wire_bytes, find_output_entry, parse_corr_bytes_layout,
    parse_event_bytes_layout, parse_root_bytes_layout, sort_out_idx_entries,
};
