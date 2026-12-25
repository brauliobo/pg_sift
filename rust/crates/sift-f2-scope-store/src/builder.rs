//! Scope summary builder, incremental refresh policy engine, and parallel/fused
//! multi-worker summary merger matching
//! `src/col/f2/scope/{build.c,build_fused.c,build_par.c,refresh.c,refresh_policy.h}`.

use std::collections::BTreeMap;

use sift_f2_cube::assemble::{EmitScopeOptions, ScopeObject, emit_scope_object};
use sift_f2_cube::builder::BuiltKeySummary;
use sift_f2_cube::dayblock::SiftScopeDayTable;
use sift_f2_cube::native_v3::{
    DeltaJournalEmitOptions, DirtyKeyUpdate, V3ScopeInfo, compact_scope_with_overlay,
    try_emit_delta_journal_object,
};
use sift_f2_cube::shape::{SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape};
use sift_f2_wire::synopses::{SiftScopePlanSynopsis, SiftScopeStampImage};
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_tree::{ChunkTree, ChunkTreePackOptions};
use crate::chunk_wire::SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
use crate::delta_journal::{DeltaJournal, DeltaJournalPayload, ScopeAbsorbed};
use crate::lineage::{HandoffPlan, PartMapEntry, ScopeImpactPlan, ScopeLineage, ScopePartDiff};
use crate::plan_synopsis::{
    PlanSynopsisInput, PlanSynopsisKeyStats, PlanSynopsisLayout, build_plan_synopsis,
};
use crate::spill::HandoffChannel;

/// Refresh strategy chosen by [`ScopeRefreshPolicy`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BuildRefreshMode {
    /// Zero-decode compaction lineage handoff (part-map swap only).
    MetadataOnlyHandoff,
    /// Append/write a Format 2.5 persistent O(delta) journal (`SDJ1`).
    DeltaJournal,
    /// Incremental `SCT2` CoW chunk-tree rewrite reusing clean chunks & opt blocks.
    IncrementalChunkTree,
    /// Full fresh rebuild of all keys and chunks.
    FullRebuild,
}

/// Policy thresholds controlling incremental refresh vs delta journal vs full rebuild.
#[derive(Copy, Clone, Debug)]
pub struct ScopeRefreshPolicy {
    /// Maximum dirty-key ratio (0..=100) eligible for `SDJ1` delta journal.
    pub max_delta_key_pct: u64,
    /// Target `SCT2` version (`4`, `5`, or `6`).
    pub ctree_version: u16,
    /// Use Format 2.5 `OptStream` v2 (`SEC_SCOPE_OPT_DIR`).
    pub opt_stream_v2: bool,
    /// Target number of key-range chunks.
    pub target_chunks: u16,
    /// Enable CoW span directory metadata slot.
    pub enable_cow: bool,
}

impl Default for ScopeRefreshPolicy {
    fn default() -> Self {
        Self {
            max_delta_key_pct: 15,
            ctree_version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
            opt_stream_v2: true,
            target_chunks: 4,
            enable_cow: false,
        }
    }
}

/// Decision output from [`ScopeBuilder::plan_refresh`].
#[derive(Clone, Debug)]
pub struct RefreshDecision {
    pub mode: BuildRefreshMode,
    pub impact: ScopeImpactPlan,
    pub handoff: HandoffPlan,
}

/// Input to [`ScopeBuilder::build_fresh`] or [`ScopeBuilder::refresh`].
#[derive(Clone, Debug)]
pub struct ScopeBuildInput {
    pub shape: SiftScopeShape,
    pub keys: Vec<BuiltKeySummary>,
    pub parts: Vec<PartMapEntry>,
    pub absorbed: ScopeAbsorbed,
    pub list_cube: Option<Vec<u8>>,
    pub entity_month: Option<Vec<u8>>,
    pub meta_epoch: u64,
    pub stamps: [SiftScopeStampImage; 3],
    pub schema_hash: u64,
    pub summary_gen: u64,
    pub layout: PlanSynopsisLayout,
}

/// Complete build or refresh output: `SCT2` chunk tree, optional `SDJ1` delta
/// journal, updated lineage, and `SPSY` v1 planner synopsis.
#[derive(Clone, Debug)]
pub struct ScopeBuildOutput {
    pub mode: BuildRefreshMode,
    pub raw_object: Vec<u8>,
    pub chunk_tree: ChunkTree,
    pub delta_journal_bytes: Option<Vec<u8>>,
    pub synopsis: SiftScopePlanSynopsis,
}

/// Output of [`ScopeBuilder::refresh_v3_with_overlay`] for native v3 partition-local
/// delta-journal emission and overlay-aware compaction (`fcd204eec3`).
#[derive(Clone, Debug)]
pub struct ScopeV3RefreshOutput {
    pub mode: BuildRefreshMode,
    pub raw_object: Vec<u8>,
    pub chunk_tree: ChunkTree,
    pub delta_journal_bytes: Option<Vec<u8>>,
    pub v3_info: V3ScopeInfo,
}

/// Per-worker partial summary emitted during parallel or fused scope builds.
#[derive(Clone, Debug)]
pub struct FusedWorkerOutput {
    pub worker_id: u32,
    pub keys: Vec<BuiltKeySummary>,
}

/// Orchestrates fresh builds, incremental refreshes (handoff / `SDJ1` / CoW
/// chunk tree), and parallel/fused multi-worker merges.
#[derive(Clone, Debug)]
pub struct ScopeBuilder {
    pub policy: ScopeRefreshPolicy,
}

impl ScopeBuilder {
    pub fn new(policy: ScopeRefreshPolicy) -> Self {
        Self { policy }
    }

    /// Decides the lowest-cost valid refresh mode for `diff` and `dirty_keys`.
    pub fn plan_refresh(
        &self,
        old_tree: Option<&ChunkTree>,
        lineage: &ScopeLineage,
        diff: &ScopePartDiff,
        absorbed: &ScopeAbsorbed,
        read_bloom: u64,
        dirty_keys: &[i64],
        total_keys: usize,
        changed_members: u32,
    ) -> RefreshDecision {
        let handoff = lineage.plan_handoff(diff, absorbed, read_bloom, true);
        let impact =
            ScopeImpactPlan::evaluate(old_tree, diff, &handoff, dirty_keys, changed_members);

        let mode = if impact.metadata_only_handoff {
            BuildRefreshMode::MetadataOnlyHandoff
        } else if old_tree.is_some()
            && !dirty_keys.is_empty()
            && total_keys > 0
            && (dirty_keys.len() as u64) * 100
                <= (total_keys as u64) * self.policy.max_delta_key_pct
        {
            BuildRefreshMode::DeltaJournal
        } else if old_tree.is_some() && !impact.chunk_dirty.is_empty() {
            BuildRefreshMode::IncrementalChunkTree
        } else {
            BuildRefreshMode::FullRebuild
        };

        RefreshDecision {
            mode,
            impact,
            handoff,
        }
    }

    fn build_chunk_tree_output(
        &self,
        input: &ScopeBuildInput,
        mode: BuildRefreshMode,
        chunk_dirty: Option<Vec<bool>>,
        old_tree: Option<&ChunkTree>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<ScopeBuildOutput, SiftError> {
        let mut keys = input.keys.clone();
        keys.sort_by_key(|k| k.scope_key);

        let emit_opts = EmitScopeOptions {
            opt_stream_v2: self.policy.opt_stream_v2,
            use_opt_streams: input.shape.ndsets > 0
                || input.shape.ndims > 0
                || input.shape.nrollups > 0,
            topk_wide: false,
        };
        let raw_host = host.and_then(ScopeCodec::as_host);
        let raw_object = emit_scope_object(
            &keys,
            emit_opts,
            input.list_cube.as_deref(),
            input.entity_month.as_deref(),
            raw_host,
        )?;
        let key_ranges = build_chunk_key_ranges(&keys, self.policy.target_chunks);
        let pack_opts = ChunkTreePackOptions {
            version: self.policy.ctree_version,
            target_chunks: self.policy.target_chunks,
            chunk_dirty,
            prebuilt_hdr_pad: false,
            enable_cow: self.policy.enable_cow,
            key_ranges,
        };
        let chunk_tree = ChunkTree::pack(&raw_object, &pack_opts, old_tree, host)?;
        let synopsis = build_synopsis_from_keys(input, &keys);

        Ok(ScopeBuildOutput {
            mode,
            raw_object,
            chunk_tree,
            delta_journal_bytes: None,
            synopsis,
        })
    }

    /// Builds a fresh `SCT2` chunk tree + `SPSY` v1 synopsis from sorted `input.keys`.
    pub fn build_fresh(
        &self,
        input: &ScopeBuildInput,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<ScopeBuildOutput, SiftError> {
        self.build_chunk_tree_output(input, BuildRefreshMode::FullRebuild, None, None, host)
    }

    /// Incrementally refreshes an existing [`ChunkTree`] with `updated_keys`:
    /// - Emits a persistent `SDJ1` delta journal when within budget (`fits_delta_budget`),
    /// - Otherwise rewrites the `SCT2` chunk tree reusing clean chunks & opt-dir blocks.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_incremental(
        &self,
        old_tree: &ChunkTree,
        base_header_blk: u32,
        input: &ScopeBuildInput,
        updated_keys: &BTreeMap<i64, Option<SiftScopeCubeAcc>>,
        dirty_chunks: Option<Vec<bool>>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<ScopeBuildOutput, SiftError> {
        let total_granules: u64 = input.parts.iter().map(|p| u64::from(p.ngranules)).sum();
        let max_part_gen = input.parts.iter().map(|p| p.part_gen).max().unwrap_or(0);

        if !updated_keys.is_empty()
            && (updated_keys.len() as u64) * 100
                <= (input.keys.len().max(1) as u64) * self.policy.max_delta_key_pct
        {
            let dj_payload = DeltaJournalPayload {
                meta_epoch: input.meta_epoch,
                max_part_gen,
                total_granules,
                stamps: input.stamps,
                parts: input.parts.clone(),
                absorbed: input.absorbed.clone(),
                updated_keys: updated_keys.clone(),
            };
            if let Some((_hdr, dj_bytes)) = DeltaJournal::encode_section(
                old_tree.part_gen.max(1),
                base_header_blk,
                old_tree.packed.len() as u32,
                &dj_payload,
                true,
                host,
            )? {
                let synopsis = build_synopsis_from_keys(input, &input.keys);
                return Ok(ScopeBuildOutput {
                    mode: BuildRefreshMode::DeltaJournal,
                    raw_object: Vec::new(),
                    chunk_tree: old_tree.clone(),
                    delta_journal_bytes: Some(dj_bytes),
                    synopsis,
                });
            }
        }

        // Fall back to incremental SCT2 chunk-tree rewrite reusing clean chunks & opt blocks.
        self.build_chunk_tree_output(
            input,
            BuildRefreshMode::IncrementalChunkTree,
            dirty_chunks,
            Some(old_tree),
            host,
        )
    }

    /// Native v3 incremental refresh supporting `SEC_SCOPE_DELTA_JOURNAL` emission with
    /// `SEC_SCOPE_KEY_PART_ROUTE` + `SEC_SCOPE_PART_CUBES` and overlay-aware compaction
    /// (`sift_refresh_try_delta_journal` + `sift_refresh_run` in commit `fcd204eec3`).
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_v3_with_overlay(
        &self,
        old_tree: &ChunkTree,
        base_header_blk: u32,
        prior_dj_bytes: Option<&[u8]>,
        updates: &[DirtyKeyUpdate],
        shape: SiftScopeShape,
        dj_opts: DeltaJournalEmitOptions,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<ScopeV3RefreshOutput, SiftError> {
        let raw_host = host.and_then(ScopeCodec::as_host);
        let base_raw = old_tree.read_all(None, host)?;
        let base_obj = ScopeObject::open(base_raw, raw_host)?;
        let prior_overlay = match prior_dj_bytes {
            Some(bytes) => Some(DeltaJournal::open_v3_overlay(bytes, &base_obj, host)?.1),
            None => None,
        };

        let eff_dj_opts = DeltaJournalEmitOptions {
            max_key_pct: self.policy.max_delta_key_pct,
            ..dj_opts
        };
        if let Some(dj_obj_bytes) = try_emit_delta_journal_object(
            &base_obj,
            prior_overlay.as_ref(),
            updates,
            shape,
            eff_dj_opts,
            raw_host,
        )? {
            let dj_obj = ScopeObject::open(dj_obj_bytes.clone(), raw_host)?;
            let v3_info = dj_obj.v3_info();
            if let Some((_hdr, sdj_bytes)) = DeltaJournal::encode_v3_object_section(
                old_tree.part_gen.max(1),
                base_header_blk,
                old_tree.packed.len() as u32,
                dj_obj.nkeys as u32,
                dj_obj_bytes,
                true,
                host,
            )? {
                return Ok(ScopeV3RefreshOutput {
                    mode: BuildRefreshMode::DeltaJournal,
                    raw_object: Vec::new(),
                    chunk_tree: old_tree.clone(),
                    delta_journal_bytes: Some(sdj_bytes),
                    v3_info,
                });
            }
        }

        let emit_opts = EmitScopeOptions {
            opt_stream_v2: self.policy.opt_stream_v2,
            use_opt_streams: shape.ndsets > 0 || shape.ndims > 0 || shape.nrollups > 0,
            topk_wide: base_obj.topk_wide,
        };
        let compacted_raw = compact_scope_with_overlay(
            &base_obj,
            prior_overlay.as_ref(),
            updates,
            shape,
            emit_opts,
            raw_host,
        )?;
        let compacted_obj = ScopeObject::open(compacted_raw.clone(), raw_host)?;
        let v3_info = compacted_obj.v3_info();
        let pack_opts = ChunkTreePackOptions {
            version: self.policy.ctree_version,
            target_chunks: self.policy.target_chunks,
            chunk_dirty: None,
            prebuilt_hdr_pad: false,
            enable_cow: self.policy.enable_cow,
            key_ranges: Vec::new(),
        };
        let chunk_tree = ChunkTree::pack(&compacted_raw, &pack_opts, Some(old_tree), host)?;
        Ok(ScopeV3RefreshOutput {
            mode: BuildRefreshMode::IncrementalChunkTree,
            raw_object: compacted_raw,
            chunk_tree,
            delta_journal_bytes: None,
            v3_info,
        })
    }

    /// Merges partial key summaries produced by parallel or fused build workers
    /// (`build_fused.c` / `build_par.c`), optionally spilling intermediate worker
    /// streams through [`HandoffChannel`] (`SLZ4`).
    pub fn merge_worker_outputs(
        &self,
        shape: SiftScopeShape,
        workers: &[FusedWorkerOutput],
        handoff_shm_cap: usize,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Vec<BuiltKeySummary>, SiftError> {
        let mut channels = Vec::with_capacity(workers.len());
        let emit_opts = EmitScopeOptions {
            opt_stream_v2: false,
            use_opt_streams: false,
            topk_wide: false,
        };
        for w in workers {
            let mut ch = HandoffChannel::new(handoff_shm_cap, None);
            let mut sorted = w.keys.clone();
            sorted.sort_by_key(|k| k.scope_key);
            let raw_host = host.and_then(ScopeCodec::as_host);
            let raw = emit_scope_object(&sorted, emit_opts, None, None, raw_host)?;
            ch.write(&raw, host)?;
            ch.finish(host)?;
            channels.push(ch);
        }

        let mut merged: BTreeMap<i64, SiftScopeCubeAcc> = BTreeMap::new();
        let raw_host = host.and_then(ScopeCodec::as_host);
        for ch in &channels {
            let raw = ch.read_all(host)?;
            let obj = ScopeObject::open(raw, raw_host)?;
            for (idx, ke) in obj.key_dir.iter().enumerate() {
                let cube = obj.read_key_cube(idx, SiftScopeNeedMask::ALL, raw_host)?;
                match merged.get_mut(&ke.scope_key) {
                    Some(existing) => existing.merge_from(&cube)?,
                    None => {
                        let mut acc = SiftScopeCubeAcc::new(shape)?;
                        acc.merge_from(&cube)?;
                        merged.insert(ke.scope_key, acc);
                    }
                }
            }
        }

        Ok(merged
            .into_iter()
            .map(|(scope_key, all_cube)| BuiltKeySummary {
                scope_key,
                all_cube,
                months: BTreeMap::new(),
                days: SiftScopeDayTable::default(),
                l1_nodes: Vec::new(),
                topk_ring_bytes: Vec::new(),
                topk_count: 0,
                l2_from_l1: false,
            })
            .collect())
    }
}

fn build_chunk_key_ranges(keys: &[BuiltKeySummary], nchunks: u16) -> Vec<(i64, i64, u32, u32)> {
    let n = usize::from(nchunks.max(1));
    let mut ranges = Vec::with_capacity(n);
    if keys.is_empty() {
        return ranges;
    }
    let base = keys.len() / n;
    let rem = keys.len() % n;
    let mut start = 0usize;
    for i in 0..n {
        let count = base + usize::from(i < rem);
        if count > 0 {
            let lo = keys[start].scope_key;
            let hi = keys[start + count - 1].scope_key;
            ranges.push((lo, hi, start as u32, count as u32));
        } else {
            ranges.push((0, 0, start as u32, 0));
        }
        start += count;
    }
    ranges
}

fn build_synopsis_from_keys(
    input: &ScopeBuildInput,
    keys: &[BuiltKeySummary],
) -> SiftScopePlanSynopsis {
    let total_granules: u64 = input.parts.iter().map(|p| u64::from(p.ngranules)).sum();
    let covered_base_rows: u64 = keys.iter().map(|k| k.all_cube.row_count).sum();
    let key_stats: Vec<PlanSynopsisKeyStats> = keys
        .iter()
        .map(|k| PlanSynopsisKeyStats {
            scope_key: k.scope_key,
            row_count: k.all_cube.row_count,
            granule_count: k.l1_nodes.len() as u32,
            member_count: 1,
            has_time: k.all_cube.has_time,
            time_min: k.all_cube.time_min,
            time_max: k.all_cube.time_max,
        })
        .collect();

    let syn_in = PlanSynopsisInput {
        derived_link_gen: input.meta_epoch.max(1),
        derived_link_blk: 2,
        nderived_links: input.parts.len() as u32,
        link_hdr: sift_f2_wire::caps::SiftDerivedLinkHeader::default(),
        summary_gen: input.summary_gen,
        covered_base_rows,
        schema_hash: input.schema_hash,
        total_granules,
        njournals: 1,
        stamps: input.stamps,
        layout: input.layout.clone(),
        keys: key_stats,
    };
    build_plan_synopsis(&syn_in)
}
