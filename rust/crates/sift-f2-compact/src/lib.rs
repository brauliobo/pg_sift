#![forbid(unsafe_code)]

//! Format 2.0–2.5 LSM Compaction Planner & Executor, Durable `TransformLog`
//! (`TRMR` / `TRME` v1..v2 / `TRMC` + bit-58 per-column lineage digests),
//! Vacuum / Seal / Visibility-Map Capture, Sparse Vacuum, and Retention
//! Partition Drop (`sift-f2-compact`).

pub mod alloc;
pub mod compact_exec;
pub mod dict;
pub mod digest;
pub mod drop;
pub mod epoch;
pub mod hybrid;
pub mod hybrid_codecs;
pub mod hybrid_emit_ops;
pub mod hybrid_ops;
pub mod hybrid_splice_ops;
pub mod lineage_codec;
pub mod plan;
pub mod resolved_chain;
pub mod root_cache;
pub mod sink;
pub mod skip_splice;
pub mod strays;
pub mod tiered;
pub mod transform_resolve;
pub mod vac_maint_exec;
pub mod vac_orch;
pub mod vac_request;
pub mod vac_run_exec;
pub mod vac_sweep;
pub mod vac_tail;
pub mod vacuum;
pub mod visit;
pub mod vm;
pub mod write_outputs;
pub mod xform_draft_ops;
pub mod xform_ops;
pub mod xform_wire;

pub use compact_exec::{
    AdoptDelRec, FilterRowOutcome, classify_filter_row, collect_set_bit_rows, compute_granule_ends,
    group_par_join_buckets, keep_meanwhile_entry, keep_unsettled_entry, plan_par_compaction,
    plan_write_outputs, run_adopt_deletes,
};
pub use dict::is_code_map_identity;
pub use digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageHdr, CompactLineageSrc,
    SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_WHOLE_PARTS,
};
pub use drop::drop_cutoff_units;
pub use epoch::{
    CompactCut, EpochKind, SIFT_EPOCH_JOIN_MAX, SIFT_EPOCH_NULL, bounds_hold, epoch_of,
    parse_epoch_spec, part_flag,
};
pub use hybrid::{HybClassItem, SIFT_KEY_BYTES_MAX, hyb_class_close};
pub use hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, UnionDictOutcome, build_union_str_dict,
    hyb_granule_codec_bad, sort_hyb_class_order, splice_key_marks_bytes,
};
pub use hybrid_emit_ops::{
    EmitInPartMeta, EmitOutGranMeta, ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw,
    assemble_emit_granule_meta, point_leaf_has_exception,
};
pub use hybrid_ops::{
    EmitGranSummary, HybLineageItem, RemapChunkRef, assemble_point_dir_wire,
    build_remap_granule_layout, choose_subrange_splits, classify_granule_xids,
    compute_emit_dir_layout, compute_time_strides, compute_zone_f8, compute_zone_int,
    cubes_read_str_codes, hybrid_granule_xid_passable, hybrid_parts_disjoint,
    hybrid_pass_should_freeze, match_interleave_rew_lineage, merge_derived_dicts,
    pack_str_dict_flat, plan_hyb_fill_chunks, serialize_derived_dict,
};
pub use hybrid_splice_ops::{
    PreaggBudgetState, SpliceCellErr, SpliceCubeInfo, SpliceRemapCtx, assemble_derived_list_wire,
    splice_cells_in_place,
};
pub use lineage_codec::{
    DictMapLookup, HybridRunGran, LineageBlobCheck, SourceGenMatch, lineage_dict_map_lookup,
    lineage_gmap_is_concat, match_lineage_source_gens, validate_lineage_blob,
};
pub use plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates,
    plan_compact_all_with_hooks, plan_compact_with_hooks,
};
pub use root_cache::{CacheExtent, PinnedRootRef, RelLocator, RootCache, RootPinId, ScopeRefKey};
pub use skip_splice::{
    GenericDraftPartIn, LineageDictInput, LineageGranInput, LineageSrcInput, SkipInPart,
    SkipOutGran, build_lineage_section_wire, capture_generic_draft_parts,
    splice_skip_index_section,
};
pub use strays::{PlanHooks, PlanPhase};
pub use tiered::{
    SIFT_COMPACT_FANOUT, SIFT_COMPACT_L0_BYTES, SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX,
    SIFT_COMPACT_L0_SHARE, SIFT_COMPACT_L1_MAX, SIFT_COMPACT_SMALL_MIN, dead_due,
};
pub use vac_maint_exec::{MaintStepCtx, MaintStepHost, run_maint_step, run_note_flushes};
pub use vac_orch::{
    CleanStampCheck, CompactWalkHost, VacCompactPartCtx, VacCompactPartHost, VacGroupSummary,
    VacMaintCursor, VacPartInfo, clean_stamp_matches, maint_job_of, resolve_compact_policy,
    run_vac_compact_partition,
};
pub use vac_request::{
    AskedKey, MaintReqQueue, SealPartSummary, VacSealHost, apply_settle_or_seal_parts,
    find_hopeless_light_groups, scan_unsealed_parts, select_settled_l0_indices,
};
pub use vac_run_exec::{
    VacRunMainHost, run_fold_high_cd, run_hand_off, run_vacuum_step_body, scan_clean_maint_entries,
};
pub use vac_sweep::{SweepInputs, VacSweepHost};
pub use vac_tail::{RelocInputs, VacTailHost};
pub use vacuum::{
    VacCompactReqClass, vac_classify_compact_request, vac_defer_l2_tiered, vac_fsm_reusable_total,
    vac_index_fold_due, vac_rewrite_output_budget,
};
pub use vm::{SIFT_VM_ALL_VISIBLE_BITS, SIFT_VM_BLOCKS_PER_WORD, vm_blk_bit};
pub use xform_draft_ops::{
    DraftBuildOut, DraftColLineageInput, DraftDictInput, DraftGranFoldInput, DraftSrcInput,
    FoldedRowInput, build_draft_core, build_fold_corrections, build_legacy_lineage_fallback,
    draft_from_legacy_slng, encode_corr_section_wire, should_skip_noop_drafts,
};
pub use xform_ops::{
    ResolveHost, RootDirData, XformEventData, build_scope_log_wire, check_has_folded_events,
    collect_preagg_corrs_bfs, collect_source_gens_bfs, compute_prune_plan,
    max_seq_at_manifest_version, resolve_preagg_chain,
};
pub use xform_wire::{
    CorrParseErr, EventParseErr, OutIdxEntry, RootParseErr, XformEvCache, build_root_part_wire,
    compact_par_share_slices, encode_event_wire_bytes, find_output_entry, parse_corr_bytes_layout,
    parse_event_bytes_layout, parse_root_bytes_layout, sort_out_idx_entries,
};
