#![forbid(unsafe_code)]

//! Format 2.0–2.5 LSM Compaction Planner & Executor, Durable `TransformLog`
//! (`TRMR` / `TRME` v1..v2 / `TRMC` + bit-58 per-column lineage digests),
//! Vacuum / Seal / Visibility-Map Capture, Sparse Vacuum, and Retention
//! Partition Drop (`sift-f2-compact`).

pub mod alloc;
pub mod compact_exec;
pub mod dead;
pub mod dict;
pub mod digest;
pub mod drop;
pub mod epoch;
pub mod hybrid;
pub mod hybrid_codecs;
pub mod hybrid_emit_ops;
pub mod hybrid_ops;
pub mod hybrid_splice_ops;
pub mod join;
pub mod lineage_codec;
pub mod merge;
pub mod plan;
pub mod ranges;
pub mod resolved_chain;
pub mod root_cache;
pub mod sink;
pub mod skip_splice;
pub mod strays;
pub mod tiered;
pub mod transform_draft;
pub mod transform_log;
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

pub use alloc::{FsmPartAlloc, collect_parts_release_extents, part_owned_ranges};
pub use compact_exec::{
    AdoptDelRec, FilterRowOutcome, WriteOutputsPlan, bits_dead, classify_filter_row,
    collect_set_bit_rows, compute_final_flush_levels, compute_granule_ends, group_par_join_buckets,
    keep_meanwhile_entry, keep_unsettled_entry, plan_par_compaction, plan_write_outputs,
    run_adopt_deletes, sink_flush_due_should_flush,
};
pub use dead::{
    CompactAction, CompactDead, CompactDeletes, CompactFailReason, CompactResult, DeadBits,
    SIFT_COMPACT_ADOPT_MAX, SIFT_PAG_BUDGET_SLACK, WideRefReclaimer, adopt_deletes_to_outputs,
    classify_delvec, collect_meanwhile_deletes, collect_unsettled_dead, compact_wide_part,
    drop_dead_outputs, drop_row_wide_refs, load_compact_dead, output_row_cap, preagg_slack,
};
pub use dict::{
    CodeMap, CorrRowBuf, CorrRowHdr, CorrSnap, CorrVal, DecodedCorrRow, DictMerge, FinishedDictCol,
    SIFT_CORR_ROW_F_HAS_ELEMS, SIFT_CORR_VAL_CHILD, SIFT_CORR_VAL_GROUP, SIFT_CORR_VAL_NULL,
    TransformCorrSection, decode_corr_row, decode_trmc, encode_corr_row, encode_trmc,
    finish_dict_column, is_code_map_identity, plan_dict_merge,
};
pub use digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageHdr, CompactLineageSrc,
    CompactLineageView, SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED,
    SIFT_CLNG_DICT_UNMAPPED, SIFT_CLNG_DV_EXCISED, SIFT_CLNG_GRAN_COL_LINEAGE,
    SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRAN_FOLDED,
    SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_SRC_DICT_IDENTITY,
    SIFT_CLNG_SRC_FOLDED, SIFT_CLNG_WHOLE_PARTS, SIFT_COMPACT_LINEAGE_DICT_CAP,
    SIFT_COMPACT_LINEAGE_MAGIC, SIFT_COMPACT_LINEAGE_VERSION, build_folded_granule_state,
    digest_one_col, digest_rowbuf_cols, event_gran_bloom, init_gran_blooms, match_col_lineage,
};
pub use drop::{
    DropResult, drop_cutoff_units, drop_partition, drop_partition_skippable, drop_time_dirty,
    execute_drop_parts_before, newest_dropped_xid, plan_drop,
};
pub use epoch::{
    CompactCut, EpochKind, EpochSink, EpochSinkSlot, HybEpochInfo, HybEpochs,
    SIFT_EPOCH_DAYS_1970_2000, SIFT_EPOCH_JOIN_MAX, SIFT_EPOCH_MAX_MULT, SIFT_EPOCH_NEG_INF,
    SIFT_EPOCH_NULL, SIFT_EPOCH_POS_INF, SIFT_EPOCH_USECS_PER_DAY, bounds_hold, cut_splits,
    epoch_is_cold, epoch_of, epoch_of_granule, epoch_of_part, epoch_of_row, parse_epoch_spec,
    part_aged, part_flag, split_rowbuf_by_epoch,
};
pub use hybrid::{
    HybClassItem, HybridDictPlan, HybridExecOutput, HybridOutGran, SIFT_KEY_BYTES_MAX,
    execute_hybrid_compaction, hyb_class_close,
};
pub use hybrid_codecs::{
    HybColStatsBuilder, HybEncTable, PassPartColStat, UnionDictOutcome, UnsortedInputDict,
    build_union_str_dict, hyb_codec_class, hyb_granule_codec_bad, prune_compact_out_idx,
    sort_hyb_class_order, splice_key_marks_bytes,
};
pub use hybrid_emit_ops::{
    EmitInPartMeta, EmitMetaAssembled, EmitOutGranMeta, ExcRaw, RangeZoneRaw, RowVerRaw,
    TStrideRaw, ZoneRaw, assemble_emit_granule_meta, point_leaf_has_exception,
};
pub use hybrid_ops::{
    EmitDirLayout, EmitGranSummary, GranuleXidSummary, HybFillChunk, HybLineageItem, RemapChunkRef,
    RemapLayoutOut, ZoneF8Out, ZoneIntOut, assemble_point_dir_wire, build_remap_granule_layout,
    choose_subrange_splits, classify_granule_xids, compute_emit_dir_layout, compute_time_strides,
    compute_zone_f8, compute_zone_int, cubes_read_str_codes, hybrid_granule_xid_passable,
    hybrid_parts_disjoint, hybrid_pass_should_freeze, lead_key_prefix_len,
    match_interleave_rew_lineage, merge_derived_dicts, pack_str_dict_flat, plan_hyb_fill_chunks,
    serialize_derived_dict,
};
pub use hybrid_splice_ops::{
    PreaggBudgetState, SpliceCellErr, SpliceCubeInfo, SpliceRemapCtx, assemble_derived_list_wire,
    splice_cells_in_place,
};
pub use join::{join_parts_zero_decode, parts_joinable};
pub use lineage_codec::{
    DictMapLookup, HybridRunGran, LineageBlobCheck, RemappedDist, SourceGenMatch,
    build_concat_runs, coalesce_granule_runs, lineage_dict_map_lookup, lineage_gmap_is_concat,
    match_lineage_source_gens, remap_distinct_bitmap, remap_distinct_u32_list,
    remap_skip_dict_bitset, validate_lineage_blob,
};
pub use merge::{
    CompactExecOpts, MergeSchedule, execute_compaction, key_order, kway_merge_rowbufs,
    read_part_filtered, write_rowbuf_as_part,
};
pub use plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates, part_follows,
    parts_overlap, plan_compact, plan_compact_all, plan_compact_all_with_hooks,
    plan_compact_chained, plan_compact_cut, plan_compact_rewrites, plan_compact_with_hooks,
};
pub use ranges::{
    CompactRanges, can_join_neighbours, first_mergeable_pair, merge_neighbours, neighbours_due,
    partition_idle,
};
pub use resolved_chain::{
    EventSlices, ResolvedChainState, event_gran_bloom_lookup, extract_event_fold_state,
    init_gran_blooms_slice, run_maps_granules,
};
pub use root_cache::{CacheExtent, PinnedRootRef, RelLocator, RootCache, RootPinId, ScopeRefKey};
pub use skip_splice::{
    GenericDraftOut, GenericDraftPartIn, LineageDictInput, LineageGranInput, LineageSrcInput,
    SkipInPart, SkipOutGran, SkipSpliceCorrupt, build_lineage_section_wire,
    capture_generic_draft_parts, splice_skip_index_section,
};
pub use strays::{NoopPlanHooks, PlanHooks, PlanPhase};
pub use tiered::{
    DEFAULT_DEAD_REWRITE_PCT, L0Pressure, SIFT_COMPACT_FANOUT, SIFT_COMPACT_L0_BYTES,
    SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX, SIFT_COMPACT_L0_SHARE, SIFT_COMPACT_L1_MAX,
    SIFT_COMPACT_L2_BG_SHARE, SIFT_COMPACT_L2_DEAD_BYTES, SIFT_COMPACT_L2_SHARE,
    SIFT_COMPACT_SMALL_MIN, SIFT_COMPACT_STRAY_BYTES, SIFT_HOT_WINDOW_DAYS,
    SIFT_HYBRID_PART_MAX_BYTES, SIFT_HYBRID_PART_TARGET_BYTES, SIFT_L0_TO_L1_DIRECT_ROWS,
    SIFT_L2_TARGET_PARTS, SIFT_MAX_PART_LEVEL, SIFT_TIERED_MAX_PARTS, SIFT_TIERED_MIN_PARTS,
    SIFT_TIERED_SIZE_RATIO, classify_part_tier, dead_due, dead_l0, due_score, group_drains_l0,
    group_is_l0, l0_crowded, l0_crowded_count, l0_due, l0_pressure, l1_due, l1_threshold,
    light_maybe, part_is_cold, part_plannable, pick_tiered, pressure_target,
};
pub use transform_draft::TransformDraft;
pub use transform_log::{
    DecodedTransformEvent, TransformRootData, append_transform_drafts,
    collect_transform_log_blocks, find_lineage_scope_ref, prune_transform_log,
    read_transform_event, read_transform_root, verify_transform_log,
};
pub use transform_resolve::{
    TransformRootCache, TransformRootCacheStats, resolve_preagg_lineage, to_scope_lineage_log,
};
pub use vac_maint_exec::{
    MaintStepCtx, MaintStepHost, MaintStepOut, run_compact_part_step, run_flush_slabs,
    run_maint_step, run_note_flushes, run_rescan_entries,
};
pub use vac_orch::{
    CleanStampCheck, CompactWalkCtx, CompactWalkHost, FlushNoteDecision, VacCompactPartCtx,
    VacCompactPartHost, VacGroupSummary, VacMaintCursor, VacPartInfo, clean_stamp_matches,
    eval_flush_note, maint_job_of, maint_later_of, resolve_compact_policy, run_compact_walk,
    run_vac_compact_partition, vac_tail_reloc_decision,
};
pub use vac_request::{
    AskedKey, MaintReqQueue, QueuedReq, SealPartSummary, VacSealHost, apply_settle_or_seal_parts,
    find_hopeless_light_groups, scan_unsealed_parts, select_settled_l0_indices,
};
pub use vac_run_exec::{
    VacRunMainHost, eval_lookup_compact_owed, merge_vac_run_step, run_fold_high_cd, run_hand_off,
    run_vacuum_step_body, scan_clean_maint_entries,
};
pub use vac_sweep::{SweepInputs, SweepOutcome, VacSweepHost, run_sweep};
pub use vac_tail::{
    RelocInputs, RelocOutcome, RunEnd, RunSoFar, VacTailHost, finish_run, run_post_compaction,
    run_tail_reloc,
};
pub use vacuum::{
    SIFT_COMPACT_FOLD_DELTA, SIFT_COMPACT_REWRITE_DEAD, SIFT_COMPACT_SETTLE_L0, VacCompactReqClass,
    VacuumMode, VacuumPlan, VacuumReport, plan_partition_vacuum, run_vacuum, seal_l0_to_l1,
    settle_or_seal_parts, vac_classify_compact_request, vac_defer_l2_tiered,
    vac_fsm_reusable_total, vac_index_fold_due, vac_mode_runs_group, vac_noted_sealable,
    vac_rewrite_output_budget, vac_select_settled_l0_mask,
};
pub use vm::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_SPARSE_DENSITY_WARMUP, SIFT_SPARSE_DIRTY_SHARE,
    SIFT_SPARSE_HASH_BATCH, SIFT_SPARSE_VACUUM_BLOCKS, SIFT_VM_ALL_VISIBLE_BITS,
    SIFT_VM_BLOCKS_PER_WORD, VmDirtySet, sparse_collect, sparse_granule_hits,
    sparse_probe_tid_hash, sparse_range, sparse_too_dense, sparse_vacuum_rewrite, vm_blk_bit,
};
pub use xform_draft_ops::{
    DraftBuildOut, DraftColLineageInput, DraftDictInput, DraftGranFoldInput, DraftSrcInput,
    FoldedRowInput, build_draft_core, build_fold_corrections, build_legacy_lineage_fallback,
    draft_from_legacy_slng, encode_corr_section_wire, should_skip_noop_drafts,
};
pub use xform_ops::{
    PreaggCorrsOut, PrunePlanOut, ResolveHost, ResolvedPreaggOut, RootDirData, ScopeEventMeta,
    ScopeLogBuildOut, XformEventData, build_scope_log_wire, check_has_folded_events,
    collect_preagg_corrs_bfs, collect_source_gens_bfs, compute_prune_plan,
    max_seq_at_manifest_version, resolve_preagg_chain,
};
pub use xform_wire::{
    CorrParseErr, EventParseErr, OutIdxEntry, ParShareSlice, ParsedCorrLayout, ParsedEventLayout,
    ParsedRootLayout, RootParseErr, XformEvCache, build_root_part_wire, compact_par_share_slices,
    compact_pick_dominant, compact_slice_rows, encode_event_wire_bytes, find_output_entry,
    merge_out_idx_entries, parse_corr_bytes_layout, parse_event_bytes_layout,
    parse_root_bytes_layout, sort_out_idx_entries,
};
