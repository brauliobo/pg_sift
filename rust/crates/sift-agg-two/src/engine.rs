//! Control-flow-inverted `TwoLevelEngine` (`Sift Two-Level Aggregate`).
//!
//! Mirrors `src/agg/two/{exec.c,exec_cohort.c,exec_join.c}` without ANY reentrant
//! PostgreSQL `ExecProcNode` callbacks:
//! 1. Pulls every dimension/spine child via `StepAction::NeedChildBatch` into [`TwoHash`].
//! 2. Verifies spine key uniqueness (`SpineUniquenessVerifier`) when required.
//! 3. Partitions arms into cohorts (`partition_cohorts`), supporting paired-arm rollups
//!    and proven-disjoint isolated arm folding (`DisjointArmProof`).
//! 4. Pulls each arm's cell batches via `StepAction::NeedChildBatch`, joins through
//!    [`TwoJoinLoop`] (including 16-partition spill replay when any `TwoHash` spilled),
//!    and folds into [`TwoFold`].
//! 5. Emits unmatched `SpineLeft` rows, finalizes outer groups, and yields chunks via
//!    `StepAction::EmitRows(EmitBatch)` until `StepAction::Done`.

use sift_agg_exec::{ChildId, ExplainReport, PollEngine, StepAction, TupleBatch};
use sift_agg_group::{GroupRow, GroupSpec, sort_group_rows};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{VEC_LEN, VecTag};

use crate::cohort::{ArmExecMode, CohortArmMeta, CohortGroup, partition_cohorts};
use crate::explain::{TwoExplainStats, build_two_explain};
use crate::fold::{TwoFold, TwoFoldSpec};
use crate::hash::{TwoDimSpec, TwoHash};
use crate::join::{PostJoinFilter, TwoJoinLoop};
use crate::spine::{DisjointArmProof, SpineUniqueness};

/// Plan specification for [`TwoLevelEngine`].
#[derive(Clone, Debug)]
pub struct TwoLevelSpec {
    pub arms: Vec<CohortArmMeta>,
    pub dims: Vec<TwoDimSpec>,
    pub cell_tags: Vec<VecTag>,
    pub fold_spec: TwoFoldSpec,
    pub post_filter: Option<PostJoinFilter>,
    pub disjoint_proof: DisjointArmProof,
    pub enable_paired_rollup: bool,
    /// When `true`, verifies that dim 0 (the spine) has strictly unique join keys and
    /// fails with `SiftError::Invariant` if duplicate spine keys exist.
    pub require_unique_spine: bool,
    pub emit_chunk_rows: usize,
}

impl TwoLevelSpec {
    pub fn new(
        arms: Vec<CohortArmMeta>,
        dims: Vec<TwoDimSpec>,
        cell_tags: Vec<VecTag>,
        fold_spec: TwoFoldSpec,
    ) -> Self {
        let narms = arms.len();
        Self {
            arms,
            dims,
            cell_tags,
            fold_spec,
            post_filter: None,
            disjoint_proof: DisjointArmProof::new(narms),
            enable_paired_rollup: true,
            require_unique_spine: false,
            emit_chunk_rows: VEC_LEN,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TwoPhase {
    LoadDims {
        dim_idx: usize,
    },
    ScanArms {
        cohort_idx: usize,
        member_pos: usize,
    },
    Finalizing,
    Emitting {
        cursor: usize,
    },
    Done,
}

/// Pollable two-level aggregate state machine (`Sift Two-Level Aggregate`).
#[derive(Debug)]
pub struct TwoLevelEngine {
    spec: TwoLevelSpec,
    cohorts: Vec<CohortGroup>,
    phase: TwoPhase,
    join_loop: TwoJoinLoop,
    main_fold: TwoFold,
    /// Per-arm isolated `TwoFold`s used when an arm is proven disjoint and no spill occurred.
    disjoint_folds: Vec<(usize, TwoFold)>,
    /// Buffered parent-arm batches for `ArmExecMode::PairedRollup` so the child arm rolls up
    /// from the parent arm's cells in the same cohort without re-reading the base table.
    paired_parent_batches: Vec<TupleBatch>,
    pending_batch: Option<TupleBatch>,
    awaiting_child: Option<ChildId>,
    emitted_rows: Vec<GroupRow>,
    stats: TwoExplainStats,
}

impl TwoLevelEngine {
    pub fn new(spec: TwoLevelSpec) -> Result<Self, SiftError> {
        let cohorts = partition_cohorts(
            &spec.arms,
            &spec.fold_spec.group_spec,
            spec.enable_paired_rollup,
        );
        let dims: Vec<TwoHash> = spec.dims.iter().cloned().map(TwoHash::new).collect();
        let join_loop = TwoJoinLoop::new(dims, spec.cell_tags.clone(), spec.post_filter.clone());
        let main_fold = TwoFold::new(spec.fold_spec.clone())?;

        let stats = TwoExplainStats {
            arms_total: spec.arms.len(),
            dims_total: spec.dims.len(),
            cohorts_count: cohorts.len(),
            ..TwoExplainStats::default()
        };

        let phase = if !spec.dims.is_empty() {
            TwoPhase::LoadDims { dim_idx: 0 }
        } else if !cohorts.is_empty() {
            TwoPhase::ScanArms {
                cohort_idx: 0,
                member_pos: 0,
            }
        } else {
            TwoPhase::Finalizing
        };

        Ok(Self {
            spec,
            cohorts,
            phase,
            join_loop,
            main_fold,
            disjoint_folds: Vec::new(),
            paired_parent_batches: Vec::new(),
            pending_batch: None,
            awaiting_child: None,
            emitted_rows: Vec::new(),
            stats,
        })
    }

    #[inline]
    pub fn cohorts(&self) -> &[CohortGroup] {
        &self.cohorts
    }

    #[inline]
    pub const fn stats(&self) -> &TwoExplainStats {
        &self.stats
    }

    /// Checks whether the primary spine (dim 0) passed uniqueness verification.
    pub fn spine_uniqueness(&self) -> Option<SpineUniqueness> {
        let d0 = self.join_loop.dims.first()?;
        Some(d0.verify_unique_for_cols(&d0.spec.dim_key_cols, &d0.spec.null_safe))
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        build_two_explain(
            &self.stats,
            &self.cohorts,
            self.main_fold.group_stats(),
            analyze,
        )
    }

    fn verify_spine_after_load(&mut self) -> Result<(), SiftError> {
        if let Some(d0) = self.join_loop.dims.first() {
            let uniq = d0.unique_keys();
            self.stats.spine_unique = Some(uniq);
            if self.spec.require_unique_spine && !uniq {
                return Err(SiftError::Invariant {
                    msg: "TwoLevelEngine spine key uniqueness verification failed: duplicate spine key".to_owned(),
                });
            }
        }
        Ok(())
    }

    fn fold_for_arm_mut(&mut self, arm_idx: usize) -> Result<&mut TwoFold, SiftError> {
        let use_disjoint = self.spec.disjoint_proof.is_disjoint(arm_idx)
            && !self.join_loop.any_spilled()
            && self
                .join_loop
                .dims
                .first()
                .is_none_or(|d| !d.is_left_spine());
        if !use_disjoint {
            return Ok(&mut self.main_fold);
        }
        if let Some(pos) = self.disjoint_folds.iter().position(|(a, _)| *a == arm_idx) {
            return Ok(&mut self.disjoint_folds[pos].1);
        }
        let mut arm_fold_spec = self.spec.fold_spec.clone();
        arm_fold_spec.group_spec.order_by.clear();
        arm_fold_spec.group_spec.topk = None;
        let tf = TwoFold::new(arm_fold_spec)?;
        self.disjoint_folds.push((arm_idx, tf));
        self.stats.disjoint_folds += 1;
        let last = self.disjoint_folds.len() - 1;
        Ok(&mut self.disjoint_folds[last].1)
    }

    fn join_batch_for_arm<H: Host>(
        &mut self,
        host: &H,
        arm_idx: usize,
        batch: &TupleBatch,
    ) -> Result<(), SiftError> {
        let use_disjoint = self.spec.disjoint_proof.is_disjoint(arm_idx)
            && !self.join_loop.any_spilled()
            && self
                .join_loop
                .dims
                .first()
                .is_none_or(|d| !d.is_left_spine());

        if use_disjoint {
            // Ensure disjoint fold exists then borrow cleanly without overlapping `&mut self`.
            let _ = self.fold_for_arm_mut(arm_idx)?;
            let pos = self
                .disjoint_folds
                .iter()
                .position(|(a, _)| *a == arm_idx)
                .ok_or_else(|| SiftError::Invariant {
                    msg: "disjoint fold missing after init".to_owned(),
                })?;
            self.join_loop
                .join_cell_batch(host, batch, &mut self.disjoint_folds[pos].1)
        } else {
            self.join_loop
                .join_cell_batch(host, batch, &mut self.main_fold)
        }
    }

    fn finalize_all<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        // Replay any spilled dims + emit unmatched SpineLeft rows into main_fold.
        self.join_loop
            .finish_and_replay(host, &mut self.main_fold)?;

        self.stats.dim_spills = self
            .join_loop
            .dims
            .iter()
            .filter(|d| d.is_spilled())
            .count() as u32;
        self.stats.dim_spill_bytes = self.join_loop.dims.iter().map(|d| d.spill_bytes).sum();
        self.stats
            .unmatched_spine_emitted_update(self.join_loop.unmatched_spine_emitted);

        let mut total_cells = self.main_fold.cells_folded();
        let mut all_rows = if self.disjoint_folds.is_empty() {
            self.main_fold.finish(host)?
        } else {
            let mut per_arm_rows: Vec<Vec<GroupRow>> =
                Vec::with_capacity(self.disjoint_folds.len() + 1);
            let main_rows = self.main_fold.finish(host)?;
            if !main_rows.is_empty() {
                per_arm_rows.push(main_rows);
            }
            for (_, mut df) in self.disjoint_folds.drain(..) {
                total_cells = total_cells.saturating_add(df.cells_folded());
                per_arm_rows.push(df.finish(host)?);
            }
            // Verify disjoint-arm proof held at runtime; if keys overlapped, re-merge safely.
            let combined: Vec<GroupRow> = if DisjointArmProof::verify_disjoint_groups(&per_arm_rows)
            {
                per_arm_rows.into_iter().flatten().collect()
            } else {
                merge_overlapping_rows(per_arm_rows, &self.spec.fold_spec.group_spec)?
            };
            let mut out = combined;
            if !self.spec.fold_spec.group_spec.order_by.is_empty() {
                sort_group_rows(&mut out, &self.spec.fold_spec.group_spec.order_by);
            }
            if let Some(k) = self.spec.fold_spec.group_spec.topk {
                out.truncate(k);
            }
            out
        };

        self.stats.cells_folded = total_cells;
        self.stats.groups_emitted = all_rows.len() as u64;
        self.emitted_rows.clear();
        self.emitted_rows.append(&mut all_rows);
        Ok(())
    }
}

impl TwoExplainStats {
    fn unmatched_spine_emitted_update(&mut self, n: u64) {
        self.unmatched_spine_rows = n;
    }
}

impl PollEngine for TwoLevelEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            match self.phase {
                TwoPhase::LoadDims { dim_idx } => {
                    if dim_idx >= self.join_loop.dims.len() {
                        self.verify_spine_after_load()?;
                        self.phase = if self.cohorts.is_empty() {
                            TwoPhase::Finalizing
                        } else {
                            TwoPhase::ScanArms {
                                cohort_idx: 0,
                                member_pos: 0,
                            }
                        };
                        continue;
                    }
                    if let Some(batch) = self.pending_batch.take() {
                        if batch.eof {
                            self.phase = TwoPhase::LoadDims {
                                dim_idx: dim_idx + 1,
                            };
                            continue;
                        }
                        self.join_loop.dims[dim_idx].insert_batch(&batch)?;
                    }
                    let cid = self.join_loop.dims[dim_idx].spec.child_id;
                    self.awaiting_child = Some(cid);
                    return Ok(StepAction::NeedChildBatch {
                        child_id: cid,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                TwoPhase::ScanArms {
                    cohort_idx,
                    member_pos,
                } => {
                    if cohort_idx >= self.cohorts.len() {
                        self.phase = TwoPhase::Finalizing;
                        continue;
                    }
                    let cohort = self.cohorts[cohort_idx].clone();
                    if member_pos >= cohort.arm_indices.len() {
                        self.paired_parent_batches.clear();
                        self.phase = TwoPhase::ScanArms {
                            cohort_idx: cohort_idx + 1,
                            member_pos: 0,
                        };
                        continue;
                    }

                    let arm_idx = cohort.arm_indices[member_pos];
                    let is_paired_child = cohort.mode == ArmExecMode::PairedRollup
                        && member_pos == 1
                        && !self.paired_parent_batches.is_empty();

                    // Paired-arm rollup: roll up the second arm directly from the first arm's
                    // buffered cell batches without pulling child_id a second time!
                    if is_paired_child {
                        let batches = core::mem::take(&mut self.paired_parent_batches);
                        for b in &batches {
                            self.join_batch_for_arm(host, arm_idx, b)?;
                        }
                        self.stats.paired_rollups += 1;
                        self.phase = TwoPhase::ScanArms {
                            cohort_idx,
                            member_pos: member_pos + 1,
                        };
                        continue;
                    }

                    if let Some(batch) = self.pending_batch.take() {
                        if batch.eof {
                            self.phase = TwoPhase::ScanArms {
                                cohort_idx,
                                member_pos: member_pos + 1,
                            };
                            continue;
                        }
                        if cohort.mode == ArmExecMode::PairedRollup && member_pos == 0 {
                            self.paired_parent_batches.push(batch.clone());
                        }
                        self.join_batch_for_arm(host, arm_idx, &batch)?;
                    }

                    let cid = self.spec.arms[arm_idx].child_id;
                    self.awaiting_child = Some(cid);
                    return Ok(StepAction::NeedChildBatch {
                        child_id: cid,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                TwoPhase::Finalizing => {
                    self.finalize_all(host)?;
                    self.phase = TwoPhase::Emitting { cursor: 0 };
                }
                TwoPhase::Emitting { cursor } => {
                    let Some((batch, end)) = sift_agg_exec::next_emit_batch(
                        &self.emitted_rows,
                        cursor,
                        self.spec.emit_chunk_rows,
                    ) else {
                        self.phase = TwoPhase::Done;
                        return Ok(StepAction::Done);
                    };
                    self.phase = TwoPhase::Emitting { cursor: end };
                    return Ok(StepAction::EmitRows(batch));
                }
                TwoPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        sift_agg_exec::accept_awaited_batch(
            "TwoLevelEngine",
            &mut self.awaiting_child,
            &mut self.pending_batch,
            child_id,
            batch,
        )
    }
}

fn merge_overlapping_rows(
    arm_sets: Vec<Vec<GroupRow>>,
    spec: &GroupSpec,
) -> Result<Vec<GroupRow>, SiftError> {
    use sift_agg_group::{AggKind, GroupVal};
    use std::collections::HashMap;

    let mut map: HashMap<Vec<u8>, GroupRow> = HashMap::new();
    let mut kbuf = Vec::with_capacity(32);
    for rows in arm_sets {
        for r in rows {
            kbuf.clear();
            for k in &r.keys {
                sift_agg_exec::encode_single_val(k, &mut kbuf);
            }
            match map.get_mut(&kbuf) {
                None => {
                    map.insert(kbuf.clone(), r);
                }
                Some(dst) => {
                    for (i, a) in spec.aggs.iter().enumerate() {
                        if let (Some(dv), Some(sv)) = (dst.aggs.get_mut(i), r.aggs.get(i)) {
                            if sv.is_null() {
                                continue;
                            }
                            if dv.is_null() {
                                *dv = sv.clone();
                                continue;
                            }
                            match a.kind {
                                AggKind::CountStar
                                | AggKind::Count
                                | AggKind::CountRows
                                | AggKind::Sum => match (&*dv, sv) {
                                    (GroupVal::I64(x), GroupVal::I64(y)) => {
                                        *dv = GroupVal::I64(x.wrapping_add(*y));
                                    }
                                    (GroupVal::F64(x), GroupVal::F64(y)) => {
                                        *dv = GroupVal::F64(*x + *y);
                                    }
                                    _ => {}
                                },
                                AggKind::Min
                                    if sv.cmp_non_null(dv) == core::cmp::Ordering::Less =>
                                {
                                    *dv = sv.clone();
                                }
                                AggKind::Max
                                    if sv.cmp_non_null(dv) == core::cmp::Ordering::Greater =>
                                {
                                    *dv = sv.clone();
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(map.into_values().collect())
}
