//! Pollable `SiftAggEngine` (`src/agg/exec.c`, `src/agg/exec/scan.c`).
//!
//! Strictly control-flow-inverted state machine implementing [`PollEngine`]:
//! - Loads optional star-join dimensions via `NeedChildBatch` (with `UnkeyedDimCache` support)
//! - Streams fact partitions via `NeedChildBatch` with dynamic partition pruning & `rescan()`
//! - Applies optional heap visibility vetting (`VetState`), runtime `SipFilter` pruning,
//!   base `WHERE` `FilterClause`, star-join `AggPipe` + lazy `raise_jexpr` 3VL gate
//! - Folds into either a single [`AggGroup`] or fused multi-arm cohort [`AggGroup`]s
//! - Emits finalized groups in chunks via `StepAction::EmitRows(EmitBatch)` + `EXPLAIN`.

use sift_agg_group::{AggGroup, GroupRow, GroupSpec};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{ColVec, FilterClause, VEC_LEN, VecTag};

use crate::dim_cache::UnkeyedDimCache;
use crate::explain::ExplainReport;
use crate::pipe::AggPipe;
use crate::pipe::gate::BatchRaiseMasks;
use crate::sip::SipFilter;
use crate::source::{CohortArmSpec, PartitionPruneRange, PartitionSpec, RescanState};
use crate::stats::{ScanStats, VetWhy};
use crate::step::{ChildId, ExprId, PgExprResult, PollEngine, StepAction, TupleBatch};
use crate::vet::{HeapVisibility, VetState};

/// Specification for constructing a [`SiftAggEngine`].
#[derive(Clone, Debug)]
pub struct SiftAggEngineSpec {
    pub partitions: Vec<PartitionSpec>,
    pub prune_range: Option<PartitionPruneRange>,
    /// Primary group spec (used when `cohort_arms` is empty).
    pub group_spec: GroupSpec,
    /// Optional fused cohort arms folded in a single pass over the same fact batches.
    pub cohort_arms: Vec<CohortArmSpec>,
    /// Optional base `WHERE` clause applied before star-join / grouping.
    pub base_where: Option<FilterClause>,
    /// Optional star-join pipeline.
    pub pipe: Option<AggPipe>,
    /// Output emit chunk size (default `VEC_LEN`).
    pub emit_chunk_rows: usize,
    /// Optional fallback child index if execution must delegate to PG.
    pub fallback_idx: Option<u16>,
    /// Whether this scan requires heap visibility vetting on non-all-visible TIDs.
    pub has_heap: bool,
    pub vet_why: VetWhy,
}

impl SiftAggEngineSpec {
    pub fn single_child(child_id: ChildId, group_spec: GroupSpec) -> Self {
        Self {
            partitions: vec![PartitionSpec::new(child_id, "main", None)],
            prune_range: None,
            group_spec,
            cohort_arms: Vec::new(),
            base_where: None,
            pipe: None,
            emit_chunk_rows: VEC_LEN,
            fallback_idx: None,
            has_heap: false,
            vet_why: VetWhy::None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum AggPhase {
    LoadDims { dim_idx: usize },
    ScanFact,
    AwaitExpr { expr_id: ExprId },
    FoldPendingJoined,
    RaisePending,
    Finalizing,
    Emitting { cursor: usize },
    Fallback { idx: u16 },
    Done,
}

/// Control-flow-inverted vectorized aggregation engine (`Sift Aggregate`).
#[derive(Debug)]
pub struct SiftAggEngine {
    spec: SiftAggEngineSpec,
    phase: AggPhase,
    rescan: RescanState,
    group: AggGroup,
    arm_groups: Vec<AggGroup>,
    pipe: Option<AggPipe>,
    vet: VetState,
    sip: Option<SipFilter>,
    dim_cache: Option<UnkeyedDimCache>,
    dim_epoch: u64,
    pending_batch: Option<TupleBatch>,
    pending_raises: BatchRaiseMasks,
    pending_joined: Vec<TupleBatch>,
    pending_jexpr_batch: Option<usize>,
    pending_error: Option<crate::step::PgRaisedError>,
    emitted_rows: Vec<GroupRow>,
    stats: ScanStats,
    awaiting_child: Option<ChildId>,
}

impl SiftAggEngine {
    pub fn new(mut spec: SiftAggEngineSpec) -> Result<Self, SiftError> {
        let pipe = spec.pipe.take();
        let group = AggGroup::new(spec.group_spec.clone())?;
        let mut arm_groups = Vec::with_capacity(spec.cohort_arms.len());
        for arm in &spec.cohort_arms {
            arm_groups.push(AggGroup::new(arm.group_spec.clone())?);
        }

        let mut rescan = RescanState::default();
        rescan.prepare(&spec.partitions, spec.prune_range, false);
        let stats = ScanStats {
            partitions_pruned: rescan.pruned_count,
            ..ScanStats::default()
        };

        let phase = if let Some(fb) = spec.fallback_idx {
            AggPhase::Fallback { idx: fb }
        } else if pipe.as_ref().is_some_and(|p| !p.dim_specs.is_empty()) {
            AggPhase::LoadDims { dim_idx: 0 }
        } else {
            AggPhase::ScanFact
        };

        Ok(Self {
            vet: VetState::new(spec.has_heap),
            spec,
            phase,
            rescan,
            group,
            arm_groups,
            pipe,
            sip: None,
            dim_cache: None,
            dim_epoch: 0,
            pending_batch: None,
            pending_raises: BatchRaiseMasks::default(),
            pending_joined: Vec::new(),
            pending_jexpr_batch: None,
            pending_error: None,
            emitted_rows: Vec::new(),
            stats,
            awaiting_child: None,
        })
    }

    /// Attaches a runtime [`SipFilter`] for fact-batch Bloom/range pruning.
    pub fn set_sip_filter(&mut self, sip: SipFilter) {
        self.sip = Some(sip);
    }

    /// Attaches an [`UnkeyedDimCache`] and current journal epoch for star-join dimensions.
    pub fn set_dim_cache(&mut self, cache: UnkeyedDimCache, current_epoch: u64) {
        self.dim_cache = Some(cache);
        self.dim_epoch = current_epoch;
    }

    /// Attaches per-column raising masks for the next pushed fact batch (lazy 3VL gate).
    pub fn set_next_batch_raises(&mut self, raises: BatchRaiseMasks) {
        self.pending_raises = raises;
    }

    /// Vets a fact batch against `vis` before pushing it into the engine.
    pub fn vet_batch<V: HeapVisibility>(&mut self, vis: &V, batch: &mut TupleBatch) -> u16 {
        self.vet
            .vet_tuple_batch(vis, batch, self.spec.vet_why, &mut self.stats)
    }

    /// Resets the engine for a PostgreSQL `ExecReScan` with an optional updated prune range.
    pub fn rescan(&mut self, new_prune: Option<PartitionPruneRange>) -> Result<(), SiftError> {
        self.spec.prune_range = new_prune;
        self.rescan.prepare(&self.spec.partitions, new_prune, true);
        self.stats.rescan_count = self.stats.rescan_count.saturating_add(1);
        self.stats.partitions_pruned = self
            .stats
            .partitions_pruned
            .saturating_add(self.rescan.pruned_count);

        self.group = AggGroup::new(self.spec.group_spec.clone())?;
        self.arm_groups.clear();
        for arm in &self.spec.cohort_arms {
            self.arm_groups.push(AggGroup::new(arm.group_spec.clone())?);
        }
        if let Some(pipe) = &mut self.pipe {
            pipe.reset_matched();
        }
        self.vet.reset();
        self.pending_batch = None;
        self.pending_joined.clear();
        self.pending_jexpr_batch = None;
        self.emitted_rows.clear();
        self.awaiting_child = None;
        self.phase = AggPhase::ScanFact;
        Ok(())
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    #[inline]
    pub fn group_stats(&self) -> sift_agg_group::AggGroupStats {
        self.group.stats()
    }

    /// Builds a structured `EXPLAIN (ANALYZE)` report for this engine.
    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Aggregate");
        if !self.spec.cohort_arms.is_empty() {
            r.prop("Cohort Arms", self.spec.cohort_arms.len().to_string());
        }
        if let Some(pipe) = &self.pipe {
            r.prop("Star Join Dims", pipe.dim_specs.len().to_string());
        }
        r.add_group_stats(self.group.stats());
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    fn fold_batch<H: Host>(&mut self, host: &H, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        if self.spec.cohort_arms.is_empty() {
            return batch.with_scan_batch(|sb| self.group.update(host, sb, no_elided_loader));
        }

        for (arm_idx, arm) in self.spec.cohort_arms.iter().enumerate() {
            let mut filtered = batch.clone();
            if let Some(clause) = &arm.arm_filter {
                let mask = filtered.sel.mask;
                let kept_mask =
                    filtered.with_col_vecs(|cols| clause.eval(cols, filtered.n_raw(), Some(&mask)));
                crate::step::apply_sel_mask(&mut filtered.sel, kept_mask);
            }
            if filtered.is_empty() {
                continue;
            }
            filtered.with_scan_batch(|sb| {
                self.arm_groups[arm_idx].update(host, sb, no_elided_loader)
            })?;
        }
        Ok(())
    }

    fn apply_base_filters(&mut self, batch: &mut TupleBatch) {
        if let Some(sip) = &self.sip
            && !batch.is_empty()
            && !batch.cols.is_empty()
        {
            let mut mask = batch.sel.mask;
            let mut sip_st = crate::sip::SipStats::default();
            let kept = batch.with_col_vecs(|cols| sip.probe_vec(&cols[0], &mut mask, &mut sip_st));
            batch.sel.mask = mask;
            batch.sel.n_active = kept;
            batch.sel.all_active = kept == batch.n_raw();
            batch.sel.has_sel = false;
        }
        if let Some(clause) = &self.spec.base_where
            && !batch.is_empty()
        {
            let before = u64::from(batch.sel.n_active);
            let mask = batch.sel.mask;
            let kept_mask =
                batch.with_col_vecs(|cols| clause.eval(cols, batch.n_raw(), Some(&mask)));
            let kept = crate::step::apply_sel_mask(&mut batch.sel, kept_mask);
            self.stats.rows_filtered = self
                .stats
                .rows_filtered
                .saturating_add(before.saturating_sub(u64::from(kept)));
        }
    }

    fn finalize_all<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        if let Some(mut pipe) = self.pipe.take() {
            let unmatched = pipe.finish_unmatched()?;
            self.pipe = Some(pipe);
            for ub in &unmatched {
                self.fold_batch(host, ub)?;
            }
        }

        let mut rows = if self.spec.cohort_arms.is_empty() {
            self.group.finalize(host)?
        } else {
            let mut all = Vec::new();
            for (idx, ag) in self.arm_groups.iter_mut().enumerate() {
                let mut arm_rows = ag.finalize(host)?;
                for r in &mut arm_rows {
                    r.set_idx = usize::from(self.spec.cohort_arms[idx].arm_id);
                }
                all.extend(arm_rows);
            }
            all
        };

        self.stats.groups_emitted = rows.len() as u64;
        self.emitted_rows.clear();
        self.emitted_rows.append(&mut rows);
        Ok(())
    }
}

impl PollEngine for SiftAggEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            match self.phase {
                AggPhase::Fallback { idx } => {
                    self.phase = AggPhase::Done;
                    return Ok(StepAction::DelegateFallback { fallback_idx: idx });
                }
                AggPhase::LoadDims { dim_idx } => {
                    let Some(pipe) = &mut self.pipe else {
                        self.phase = AggPhase::ScanFact;
                        continue;
                    };
                    if dim_idx >= pipe.dim_specs.len() {
                        self.phase = AggPhase::ScanFact;
                        continue;
                    }
                    // Check UnkeyedDimCache before pulling child.
                    if let Some(cache) = &mut self.dim_cache
                        && let Some(id) = pipe.dim_specs[dim_idx].cache_identity.as_deref()
                        && let Some(cached) = cache.find(id, self.dim_epoch)
                    {
                        self.stats.dim_cache_hits += 1;
                        pipe.set_dim_table(dim_idx, (*cached).clone())?;
                        self.phase = AggPhase::LoadDims {
                            dim_idx: dim_idx + 1,
                        };
                        continue;
                    }
                    if let Some(batch) = self.pending_batch.take() {
                        if batch.eof {
                            if let Some(cache) = &mut self.dim_cache
                                && let Some(id) = pipe.dim_specs[dim_idx].cache_identity.as_deref()
                            {
                                self.stats.dim_cache_misses += 1;
                                cache.keep(
                                    id,
                                    self.dim_epoch,
                                    self.dim_epoch,
                                    pipe.dims[dim_idx].clone(),
                                );
                            }
                            self.phase = AggPhase::LoadDims {
                                dim_idx: dim_idx + 1,
                            };
                            continue;
                        }
                        pipe.push_dim_batch(dim_idx, &batch)?;
                    }
                    let cid = pipe.dim_specs[dim_idx].child_id;
                    self.awaiting_child = Some(cid);
                    return Ok(StepAction::NeedChildBatch {
                        child_id: cid,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                AggPhase::ScanFact => {
                    if let Some(mut batch) = self.pending_batch.take() {
                        if batch.eof {
                            self.rescan.advance_child(self.rescan.generation > 0);
                            continue;
                        }
                        self.stats.batches_in += 1;
                        self.stats.rows_scanned = self
                            .stats
                            .rows_scanned
                            .saturating_add(u64::from(batch.n_active()));
                        self.apply_base_filters(&mut batch);

                        if self.pipe.is_some() {
                            let raises = core::mem::take(&mut self.pending_raises);
                            let out = {
                                let Some(pipe) = self.pipe.as_mut() else {
                                    return Err(SiftError::Invariant {
                                        msg: "pipe disappeared during run_batch".to_owned(),
                                    });
                                };
                                pipe.run_batch(&batch, &raises)?
                            };
                            self.stats.dim_probes =
                                self.stats.dim_probes.saturating_add(out.probes);
                            if let Some(err) = out.raised {
                                self.phase = AggPhase::Done;
                                return Ok(StepAction::RaiseError(err));
                            }
                            if let Some((expr_id, active_mask, b_idx)) = out.need_jexpr {
                                self.pending_joined = out.batches;
                                self.pending_jexpr_batch = Some(b_idx);
                                self.phase = AggPhase::AwaitExpr { expr_id };
                                self.stats.expr_batches_eval += 1;
                                return Ok(StepAction::EvalPgExprBatch {
                                    expr_id,
                                    active_mask: Box::new(active_mask),
                                });
                            }
                            for jb in &out.batches {
                                self.fold_batch(host, jb)?;
                            }
                        } else {
                            self.fold_batch(host, &batch)?;
                        }
                    }

                    if let Some(cid) = self.rescan.current_child() {
                        let reset = self.rescan.take_reset_flag();
                        self.awaiting_child = Some(cid);
                        return Ok(StepAction::NeedChildBatch {
                            child_id: cid,
                            max_rows: VEC_LEN as u16,
                            reset_child: reset,
                        });
                    }
                    self.phase = AggPhase::Finalizing;
                }
                AggPhase::AwaitExpr { expr_id } => {
                    return Err(SiftError::Invariant {
                        msg: format!(
                            "SiftAggEngine::step called while awaiting EvalPgExprBatch result for expr_id={expr_id}"
                        ),
                    });
                }
                AggPhase::FoldPendingJoined => {
                    let batches = core::mem::take(&mut self.pending_joined);
                    for jb in &batches {
                        self.fold_batch(host, jb)?;
                    }
                    self.phase = AggPhase::ScanFact;
                }
                AggPhase::RaisePending => {
                    self.phase = AggPhase::Done;
                    if let Some(err) = self.pending_error.take() {
                        return Ok(StepAction::RaiseError(err));
                    }
                    return Ok(StepAction::Done);
                }
                AggPhase::Finalizing => {
                    self.finalize_all(host)?;
                    self.phase = AggPhase::Emitting { cursor: 0 };
                }
                AggPhase::Emitting { mut cursor } => {
                    if let Some(eb) = crate::step::take_emit_chunk(
                        &mut self.emitted_rows,
                        &mut cursor,
                        self.spec.emit_chunk_rows,
                        &mut self.stats.rows_emitted,
                    ) {
                        self.phase = if self.emitted_rows.is_empty() {
                            AggPhase::Done
                        } else {
                            AggPhase::Emitting { cursor }
                        };
                        return Ok(StepAction::EmitRows(eb));
                    }
                    self.phase = AggPhase::Done;
                    return Ok(StepAction::Done);
                }
                AggPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        crate::step::accept_awaited_batch(
            "SiftAggEngine",
            &mut self.awaiting_child,
            &mut self.pending_batch,
            child_id,
            batch,
        )
    }

    fn push_expr_result(&mut self, expr_id: ExprId, result: PgExprResult) -> Result<(), SiftError> {
        match self.phase {
            AggPhase::AwaitExpr { expr_id: expected } if expected == expr_id => {
                if let Some(err) = result.first_error {
                    self.pending_joined.clear();
                    self.pending_jexpr_batch = None;
                    self.pending_error = Some(err);
                    self.phase = AggPhase::RaisePending;
                    return Ok(());
                }
                if let (Some(col), Some(b_idx)) = (result.col, self.pending_jexpr_batch.take())
                    && let Some(jb) = self.pending_joined.get_mut(b_idx)
                {
                    jb.cols.push(col);
                }
                self.phase = AggPhase::FoldPendingJoined;
                Ok(())
            }
            _ => Err(SiftError::InvalidParam {
                msg: format!("unexpected EvalPgExprBatch result for expr_id={expr_id}"),
            }),
        }
    }
}

fn no_elided_loader<'a>(col_id: u16, tag: VecTag) -> Result<ColVec<'a>, SiftError> {
    Err(SiftError::Invariant {
        msg: format!("unexpected elided column {col_id} ({tag:?}) in TupleBatch"),
    })
}
