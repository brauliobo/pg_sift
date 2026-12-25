//! Dirty-Plan Incremental Refresh, Resume Watermark, and Budget-Bounded Steps
//! (`src/col/f2/derived/{dirty_plan*,build_budget,refresh}.*`).

pub mod schedule;

pub use schedule::{
    BuildSpan, DerivedCoverage, DerivedLeafInput, DirtyRangeWork, EvalPredicate, InspectReport,
    ParallelWorkerEnv, PreReclaimState, RefreshSchedulePolicy, SIFT_BASE_COMPRESSED,
    SIFT_BASE_L0_PUBLISHED, SIFT_BASE_L0_ROWS, SIFT_BASE_REBUILT, SIFT_DERIVED_PRE_BLOAT_PCT,
    SIFT_REFRESH_BUILDING_FAST, SIFT_REFRESH_BUILDING_SCOPE, TriBool, build_span, build_span_level,
    classify_leaf, compute_tail_cut, derived_building_flag, derived_refresh_max_workers,
    effective_parallel_workers, eval_derived_predicate, eval_pre_reclaim, inspect_ledger,
    is_derived_building, parallel_build_admit_count, parallel_refresh_min_parts,
    plan_idle_tail_relocation, scope_should_apply_step_cap, scope_should_incremental_refresh,
    split_and_bisect_dirty_plan,
};

use std::collections::HashMap;

use sift_f2_wire::caps::{SIFT_DERIVED_UNSETTLED_DV, SiftDerivedState};
use sift_f2_wire::epoch_wire::{EpochKey, SiftDerivedEpoch, SiftDerivedResumeCursor, SortedEpochs};
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};
use sift_host::SiftError;

use crate::ledger::DerivedLedger;
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER, PartDesc, part_repack_payloads};

// ---------------------------------------------------------------------------
// Rebuild & Defer Reason Bitmasks (`src/core/progress.h`)
// ---------------------------------------------------------------------------

pub const SIFT_DREBUILD_NEW_PART: u16 = 1u16 << 0;
pub const SIFT_DREBUILD_DV: u16 = 1u16 << 1;
pub const SIFT_DREBUILD_UNSETTLED_DV: u16 = 1u16 << 2;
pub const SIFT_DREBUILD_COL_DELTA: u16 = 1u16 << 3;
pub const SIFT_DREBUILD_LOOKUP: u16 = 1u16 << 4;
pub const SIFT_DREBUILD_LINEAGE: u16 = 1u16 << 5;
pub const SIFT_DREBUILD_DICT_OR_META: u16 = 1u16 << 6;
pub const SIFT_DREBUILD_FULL_PART: u16 = 1u16 << 7;

pub const SIFT_DDEFER_BUDGET: u16 = 1u16 << 0;
pub const SIFT_DDEFER_LOCK_WAITER: u16 = 1u16 << 1;
pub const SIFT_DDEFER_CURSOR: u16 = 1u16 << 2;
pub const SIFT_DDEFER_UNSETTLED_CARRY: u16 = 1u16 << 3;

/// Effective dirty-row count (`sift_derived_dirty_rows`).
#[inline]
pub const fn effective_dirty_rows(
    dead_rows: u64,
    affected_rows: u64,
    has_non_dead_dirty: bool,
) -> u64 {
    if has_non_dead_dirty {
        if dead_rows > affected_rows {
            dead_rows
        } else {
            affected_rows
        }
    } else {
        dead_rows
    }
}

/// Source part descriptor handed from the base relation manifest into dirty planning.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourcePart {
    pub part: PartDesc,
    pub part_id: u32,
    pub patched: bool,
    pub col_delta_bloom: u64,
    pub has_lineage: bool,
    pub lookup_dirty_granules: Vec<u32>,
    pub lookup_kinds: u32,
}

impl SourcePart {
    /// Computes the canonical `SiftDerivedEpoch` for this base source part
    /// (`sift_derived_epoch_of`).
    pub fn epoch(&self) -> SiftDerivedEpoch {
        let settled = u32::from(
            (u32::from(self.part.flags) & SIFT_PART_FLAG_ALL_VISIBLE) != 0
                && (self.part.dv_blk == INVALID_BLOCK_NUMBER
                    || (u32::from(self.part.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0),
        );
        SiftDerivedEpoch {
            src_gen: self.part.part_gen,
            dv_gen: if self.part.dv_blk == INVALID_BLOCK_NUMBER {
                0
            } else {
                self.part.dv_gen
            },
            ndead: self.part.ndead,
            part_id: self.part_id,
            settled,
        }
    }

    #[inline]
    pub const fn epoch_key(&self) -> EpochKey {
        EpochKey::new(self.part_id, self.part.part_gen)
    }
}

/// Disposition of a base part in a snapshot-bound dirty plan (`SiftDerivedPartDisp`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PartDisp {
    CleanCarry,
    UnsettledCarry,
    DeferredCarry,
    DeferredPending,
    Lineage,
    Rebuild,
}

/// Per-part entry in a [`DirtyPlan`] (`SiftDerivedPartPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartPlan {
    pub source: SourcePart,
    pub reuse: bool,
    pub unsettled_carry: bool,
    pub has_old: bool,
    pub covered: bool,
    pub has_lineage: bool,
    pub before_cursor: bool,
    pub after_target: bool,
    pub budget_deferred: bool,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub lookup_dirty_granules: u32,
    pub lookup_kinds: u32,
    pub dirty_bits: Vec<u64>,
    pub dirty_rows: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub est_rewrite_bytes: u64,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
}

impl PartPlan {
    #[inline]
    pub const fn admit_bytes(&self) -> u64 {
        self.candidate_bytes.saturating_add(self.est_rewrite_bytes)
    }

    /// Mirrors `sift_derived_part_disp()` in `dirty_plan.h`.
    pub fn disposition(&self, budget_defer: bool, defer_reasons: &mut u16) -> PartDisp {
        if self.reuse {
            return PartDisp::CleanCarry;
        }
        if self.unsettled_carry {
            *defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
            return PartDisp::UnsettledCarry;
        }
        if self.before_cursor || self.after_target {
            *defer_reasons |= SIFT_DDEFER_CURSOR;
            return if self.has_old && self.covered {
                PartDisp::DeferredCarry
            } else {
                PartDisp::DeferredPending
            };
        }
        if self.budget_deferred || budget_defer {
            *defer_reasons |= SIFT_DDEFER_BUDGET;
            return if self.has_old && self.covered {
                PartDisp::DeferredCarry
            } else {
                PartDisp::DeferredPending
            };
        }
        if self.has_lineage {
            PartDisp::Lineage
        } else {
            PartDisp::Rebuild
        }
    }

    pub fn is_granule_dirty(&self, g: u32) -> bool {
        let word = (g / 64) as usize;
        let bit = g % 64;
        self.dirty_bits
            .get(word)
            .is_some_and(|w| (*w & (1u64 << bit)) != 0)
    }

    pub fn mark_granule_dirty(&mut self, g: u32) {
        let word = (g / 64) as usize;
        if word >= self.dirty_bits.len() {
            self.dirty_bits.resize(word + 1, 0);
        }
        let bit = g % 64;
        if (self.dirty_bits[word] & (1u64 << bit)) == 0 {
            self.dirty_bits[word] |= 1u64 << bit;
            self.dirty_granules += 1;
        }
    }
}

/// Snapshot-bound dirty execution plan (`SiftDerivedDirtyPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtyPlan {
    pub parts: Vec<PartPlan>,
    pub total_rows: u64,
    pub dirty_parts: u64,
    pub dirty_rows: u64,
    pub candidate_granules: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub est_rewrite_bytes: u64,
    pub admit_bytes: u64,
    pub lookup_dirty_parts: u64,
    pub lookup_dirty_granules: u64,
    pub lookup_kinds: u32,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub has_work_after: bool,
    pub plan_budget_deferred: bool,
    pub last_planned_gen: u64,
    pub cursor: SiftDerivedResumeCursor,
    pub target_gen: u64,
    pub building: bool,
    pub aux_workers: u32,
}

/// Options for constructing a snapshot-bound [`DirtyPlan`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtyPlanOptions {
    pub allow_reuse: bool,
    pub att_bloom: u64,
    pub cursor: SiftDerivedResumeCursor,
    pub scan_cap: u64,
    pub building: bool,
    pub aux_workers: u32,
}

/// Builds a snapshot-bound incremental [`DirtyPlan`] by diffing `sources` against
/// `previous` epochs (by strongly-typed `EpochKey`) and ledger records, enforcing
/// resume cursor boundaries and budget-bounded admission (`scan_cap`).
pub fn build_dirty_plan(
    previous: Option<&DerivedLedger>,
    sources: &[SourcePart],
    opts: DirtyPlanOptions,
) -> DirtyPlan {
    let mut plan = DirtyPlan {
        cursor: opts.cursor,
        target_gen: opts.cursor.target(),
        building: opts.building,
        aux_workers: opts.aux_workers,
        ..DirtyPlan::default()
    };

    let prev_epochs: HashMap<EpochKey, SiftDerivedEpoch> = previous
        .map(|l| l.epochs.iter().map(|e| (e.key(), *e)).collect())
        .unwrap_or_default();
    let prev_recs: HashMap<u64, &DerivedRecord> = previous
        .map(|l| {
            let mut m = HashMap::new();
            for r in &l.records {
                m.entry(r.link.src_gen).or_insert(r);
            }
            m
        })
        .unwrap_or_default();

    let mut admitted_bytes = 0u64;
    let mut admitted_dirty_parts = 0usize;
    let par_min = parallel_refresh_min_parts(opts.building, opts.aux_workers);

    for src in sources {
        let ep = src.epoch();
        let ngranules = src.part.ngranules.max(1);
        let nwords = (ngranules as usize).div_ceil(64);
        let mut pp = PartPlan {
            source: src.clone(),
            ngranules,
            dirty_bits: vec![0u64; nwords],
            ..PartPlan::default()
        };
        plan.total_rows = plan.total_rows.saturating_add(src.part.nrows);

        let old_rec = prev_recs.get(&src.part.part_gen).copied();
        let old_ep = prev_epochs.get(&ep.key()).copied();
        pp.has_old = old_rec.is_some();
        pp.covered = old_rec.is_some();

        let col_delta_hit = src.patched
            && (opts.att_bloom == 0
                || src.col_delta_bloom == 0
                || (src.col_delta_bloom & opts.att_bloom) != 0);
        let has_lookup_dirty = !src.lookup_dirty_granules.is_empty();

        let epoch_unchanged = old_ep.is_some_and(|oe| oe == ep && oe.settled != 0);
        let dv_changed = match old_rec {
            Some(r) => {
                r.link.src_dv_gen != ep.dv_gen
                    || u64::from(r.link.src_ndead) != ep.ndead
                    || ((r.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 && ep.settled != 0)
            }
            None => false,
        };
        let needs_repack =
            previous.is_some_and(|l| part_repack_payloads(&l.records, src.part.part_gen).0);

        if opts.allow_reuse
            && pp.has_old
            && !col_delta_hit
            && !has_lookup_dirty
            && !needs_repack
            && (epoch_unchanged || (!dv_changed && ep.settled != 0))
        {
            pp.reuse = true;
            plan.parts.push(pp);
            continue;
        }

        if opts.allow_reuse
            && pp.has_old
            && ep.settled == 0
            && !col_delta_hit
            && !has_lookup_dirty
            && old_rec.is_some_and(|r| (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0)
        {
            pp.unsettled_carry = true;
            pp.defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
            plan.defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
            plan.parts.push(pp);
            continue;
        }

        if !pp.has_old {
            pp.rebuild_reasons |= SIFT_DREBUILD_NEW_PART;
        }
        if dv_changed {
            pp.rebuild_reasons |= if ep.settled == 0 {
                SIFT_DREBUILD_UNSETTLED_DV
            } else {
                SIFT_DREBUILD_DV
            };
        }
        if col_delta_hit {
            pp.rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
        }
        if has_lookup_dirty {
            pp.rebuild_reasons |= SIFT_DREBUILD_LOOKUP;
            pp.lookup_kinds = src.lookup_kinds;
            for &g in &src.lookup_dirty_granules {
                if g < ngranules {
                    pp.mark_granule_dirty(g);
                }
            }
            pp.lookup_dirty_granules = pp.dirty_granules;
        }
        if src.has_lineage && !pp.has_old {
            pp.has_lineage = true;
            pp.rebuild_reasons |= SIFT_DREBUILD_LINEAGE;
        }
        if needs_repack {
            pp.rebuild_reasons |= SIFT_DREBUILD_FULL_PART;
        }

        if pp.dirty_granules == 0 || !pp.has_old || col_delta_hit || dv_changed || needs_repack {
            for g in 0..ngranules {
                pp.mark_granule_dirty(g);
            }
        }

        let dead_delta = match old_rec {
            Some(r) => ep.ndead.saturating_sub(u64::from(r.link.src_ndead)),
            None => src.part.nrows,
        };
        let frac_rows =
            (src.part.nrows.saturating_mul(u64::from(pp.dirty_granules))) / u64::from(ngranules);
        let frac_bytes =
            (src.part.nbytes.saturating_mul(u64::from(pp.dirty_granules))) / u64::from(ngranules);
        pp.candidate_rows = frac_rows.max(1.min(src.part.nrows));
        pp.candidate_bytes = frac_bytes.max(1.min(src.part.nbytes));
        pp.est_rewrite_bytes = pp.candidate_bytes / 4;
        pp.dirty_rows = effective_dirty_rows(
            dead_delta,
            pp.candidate_rows,
            !pp.has_old || col_delta_hit || has_lookup_dirty || needs_repack,
        );

        if opts.cursor.src_gen != 0 && src.part.part_gen < opts.cursor.src_gen {
            pp.before_cursor = true;
            pp.defer_reasons |= SIFT_DDEFER_CURSOR;
        }
        if plan.target_gen != 0 && src.part.part_gen > plan.target_gen {
            pp.after_target = true;
            pp.defer_reasons |= SIFT_DDEFER_CURSOR;
            plan.has_work_after = true;
        }

        let cost = pp.admit_bytes();
        if !pp.before_cursor
            && !pp.after_target
            && opts.scan_cap > 0
            && opts.scan_cap < u64::MAX
            && admitted_dirty_parts >= par_min
            && admitted_bytes.saturating_add(cost) > opts.scan_cap
        {
            pp.budget_deferred = true;
            pp.defer_reasons |= SIFT_DDEFER_BUDGET;
            plan.plan_budget_deferred = true;
            plan.has_work_after = true;
        } else if !pp.before_cursor && !pp.after_target {
            admitted_bytes = admitted_bytes.saturating_add(cost);
            admitted_dirty_parts += 1;
            plan.last_planned_gen = src.part.part_gen;
            plan.admit_bytes = admitted_bytes;
        }

        plan.dirty_parts += 1;
        plan.dirty_rows = plan.dirty_rows.saturating_add(pp.dirty_rows);
        plan.candidate_granules = plan
            .candidate_granules
            .saturating_add(u64::from(pp.dirty_granules));
        plan.candidate_rows = plan.candidate_rows.saturating_add(pp.candidate_rows);
        plan.candidate_bytes = plan.candidate_bytes.saturating_add(pp.candidate_bytes);
        plan.est_rewrite_bytes = plan.est_rewrite_bytes.saturating_add(pp.est_rewrite_bytes);
        if pp.lookup_dirty_granules > 0 {
            plan.lookup_dirty_parts += 1;
            plan.lookup_dirty_granules = plan
                .lookup_dirty_granules
                .saturating_add(u64::from(pp.lookup_dirty_granules));
            plan.lookup_kinds |= pp.lookup_kinds;
        }
        plan.rebuild_reasons |= pp.rebuild_reasons;
        plan.defer_reasons |= pp.defer_reasons;
        plan.parts.push(pp);
    }

    plan
}

/// Step budget tracker mirroring `sift_derived_step_cap` / `budget_hit` / `budget_yield`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RefreshBudget {
    pub scan_cap: u64,
    pub scanned_bytes: u64,
    pub step_budget: u64,
    pub step_spent: u64,
    pub no_yield: bool,
    pub yielded: bool,
    pub yield_granule: u32,
}

impl RefreshBudget {
    pub const fn compute_step_cap(
        budget: u64,
        vacuum_rewrite_cap: u64,
        building: bool,
        has_build: bool,
        budgeted: bool,
        step_budget: Option<(u64, u64)>,
    ) -> u64 {
        if !budgeted {
            return 0;
        }
        let mut cap = if building && !has_build {
            budget
        } else if vacuum_rewrite_cap < budget {
            vacuum_rewrite_cap
        } else {
            budget
        };
        if let Some((sb, spent)) = step_budget {
            let rem = if spent < sb { sb - spent } else { 1 };
            if rem < cap {
                cap = rem;
            }
        }
        cap
    }

    #[inline]
    pub const fn budget_hit(&self) -> bool {
        (self.scan_cap > 0 && self.scan_cap < u64::MAX && self.scanned_bytes >= self.scan_cap)
            || (self.step_budget > 0 && self.step_spent >= self.step_budget)
    }

    pub fn try_yield(&mut self, next_granule: u32) -> bool {
        if self.no_yield || !self.budget_hit() {
            return false;
        }
        self.yielded = true;
        self.yield_granule = next_granule;
        true
    }

    pub fn charge(&mut self, bytes: u64) {
        self.scanned_bytes = self.scanned_bytes.saturating_add(bytes);
        if self.step_budget > 0 {
            self.step_spent = self.step_spent.saturating_add(bytes);
        }
    }
}

/// Outcome of executing one budget-bounded incremental refresh step against a [`DirtyPlan`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshStepOutcome {
    pub next_ledger: DerivedLedger,
    pub next_cursor: SiftDerivedResumeCursor,
    pub more_work: bool,
    pub rebuilt_parts: usize,
    pub carried_parts: usize,
    pub deferred_parts: usize,
    pub defer_reasons: u16,
    pub scanned_bytes: u64,
    /// True when `more_work` remained while `building` — caller must call
    /// `MaintScheduler::note_derived_building` (`refresh.c`).
    pub needs_building_note: bool,
    /// Number of parallel `aux_workers` engaged for this step (`0` for serial).
    pub aux_workers: u32,
}

/// Executes one incremental refresh step over `plan`, updating `next_ledger`
/// records & epochs, persisting `resume` watermark if work remains, or clearing
/// `resume` and advancing `validated` watermark upon completion.
pub fn execute_refresh_step<F>(
    previous: Option<&DerivedLedger>,
    template: &DerivedLedger,
    plan: &DirtyPlan,
    base_manifest_version: u64,
    budget: &mut RefreshBudget,
    mut rebuild_fn: F,
) -> Result<RefreshStepOutcome, SiftError>
where
    F: FnMut(&PartPlan, u32) -> Result<DerivedRecord, SiftError>,
{
    let mut next = template.clone();
    next.records.clear();
    next.epochs.clear();

    let prev_recs: HashMap<u64, Vec<DerivedRecord>> = previous
        .map(|l| {
            let mut m: HashMap<u64, Vec<DerivedRecord>> = HashMap::new();
            for r in &l.records {
                m.entry(r.link.src_gen).or_default().push(*r);
            }
            m
        })
        .unwrap_or_default();

    let mut defer_reasons = 0u16;
    let mut next_cursor = SiftDerivedResumeCursor::default();
    let mut more_work = false;
    let mut rebuilt_parts = 0usize;
    let mut carried_parts = 0usize;
    let mut deferred_parts = 0usize;
    let mut all_settled = true;

    let par_min = parallel_refresh_min_parts(plan.building, plan.aux_workers);
    for pp in &plan.parts {
        let budget_defer = rebuilt_parts >= par_min && budget.budget_hit();
        let disp = pp.disposition(budget_defer, &mut defer_reasons);
        match disp {
            PartDisp::CleanCarry | PartDisp::UnsettledCarry => {
                if let Some(old_list) = prev_recs.get(&pp.source.part.part_gen) {
                    next.records.extend_from_slice(old_list);
                }
                if disp == PartDisp::CleanCarry {
                    next.epochs.push(pp.source.epoch());
                } else {
                    all_settled = false;
                }
                carried_parts += 1;
            }
            PartDisp::DeferredCarry => {
                if let Some(old_list) = prev_recs.get(&pp.source.part.part_gen) {
                    next.records.extend_from_slice(old_list);
                }
                if next_cursor.src_gen == 0 && !pp.before_cursor {
                    next_cursor = SiftDerivedResumeCursor::with_target(
                        pp.source.part.part_gen,
                        0,
                        plan.target_gen,
                    );
                }
                more_work = true;
                all_settled = false;
                deferred_parts += 1;
            }
            PartDisp::DeferredPending => {
                if next_cursor.src_gen == 0 && !pp.before_cursor {
                    next_cursor = SiftDerivedResumeCursor::with_target(
                        pp.source.part.part_gen,
                        0,
                        plan.target_gen,
                    );
                }
                more_work = true;
                all_settled = false;
                deferred_parts += 1;
            }
            PartDisp::Lineage | PartDisp::Rebuild => {
                let start_g = if plan.cursor.src_gen == pp.source.part.part_gen {
                    plan.cursor.granule
                } else {
                    0
                };
                let rec = rebuild_fn(pp, start_g)?;
                budget.charge(pp.candidate_bytes);
                next.records.push(rec);
                next.epochs.push(pp.source.epoch());
                rebuilt_parts += 1;
            }
        }
    }

    let mode = next.link_mode()?;
    next.records.sort_by(|a, b| a.cmp_in_mode(b, mode));
    next.epochs.sort_unstable_by_key(SiftDerivedEpoch::key);
    next.epochs.dedup_by_key(|e| e.key());

    if more_work {
        next.resume = next_cursor;
        next.validated.version = 0;
        next.validated.count = next.epochs.len() as u32;
        if plan.building {
            next.header.synced_base_manifest_version = 0;
            next.header.derived_state = SiftDerivedState::Building as u8;
        }
    } else {
        next.resume = SiftDerivedResumeCursor::default();
        if all_settled {
            next.header.synced_base_manifest_version = base_manifest_version;
            next.validated.version = base_manifest_version;
            next.header.derived_state = SiftDerivedState::Ready as u8;
        }
        next.validated.count = next.epochs.len() as u32;
        if let Ok(se) = SortedEpochs::validate(&next.epochs) {
            next.epoch_digest = se.digest();
        }
    }
    next.header.total_linked_rows = next.records.iter().map(|r| r.part.nrows).sum();
    next.header.total_derived_bytes = next.records.iter().map(|r| r.part.nbytes).sum();

    let aux_workers = if rebuilt_parts > 1 {
        plan.aux_workers.min((rebuilt_parts - 1) as u32)
    } else {
        0
    };

    Ok(RefreshStepOutcome {
        next_ledger: next,
        next_cursor,
        more_work,
        rebuilt_parts,
        carried_parts,
        deferred_parts,
        defer_reasons,
        scanned_bytes: budget.scanned_bytes,
        needs_building_note: more_work && plan.building,
        aux_workers,
    })
}
