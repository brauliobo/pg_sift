//! Dirty-plan splitting, parallel build spans, idle-tail relocation, refresh
//! scheduling, coverage classification, predicate eval, and ledger inspection
//! (`dirty_plan_split.c`, `span.h`, `idle_tail.c`, `schedule.c`, `coverage.h`,
//! `eval.c`, `check.c`, `inspect.c`).

use std::collections::HashSet;

use sift_f2_wire::caps::SiftDerivedState;
use sift_f2_wire::epoch_wire::SortedEpochs;

use crate::ledger::{DerivedLedger, validate_record};

use super::{PartPlan, SourcePart};

pub const SIFT_DERIVED_PRE_BLOAT_PCT: u64 = 25;

/// Base index change flags (`SiftBaseChange` in `src/core/derived.h`).
pub const SIFT_BASE_L0_ROWS: u32 = 1;
pub const SIFT_BASE_L0_PUBLISHED: u32 = 2;
pub const SIFT_BASE_COMPRESSED: u32 = 4;
pub const SIFT_BASE_REBUILT: u32 = 8;

/// Derived rebuild priority flags matching `SIFT_REFRESH_BUILDING_*` in `core/maint/refresh.h`.
pub const SIFT_REFRESH_BUILDING_FAST: u8 = 0x01;
pub const SIFT_REFRESH_BUILDING_SCOPE: u8 = 0x02;

/// Priority flag for a derived index in `state=building` (`derived_building_flag` in `am_base.c`).
#[inline]
pub const fn derived_building_flag(is_scope: bool) -> u8 {
    if is_scope {
        SIFT_REFRESH_BUILDING_SCOPE
    } else {
        SIFT_REFRESH_BUILDING_FAST
    }
}

/// Whether a derived refresh is in `state=building` (`!same || prev == Building`).
///
/// After `REINDEX INDEX CONCURRENTLY` on a base `sift_col` index (`same_base == false`),
/// the derived index must enter building mode immediately even if its old ledger state
/// was `Ready`.
#[inline]
pub const fn is_derived_building(same_base: bool, prev_state: SiftDerivedState) -> bool {
    !same_base || matches!(prev_state, SiftDerivedState::Building)
}

/// Runtime environment inputs for `sift_derived_refresh_max_workers` (`src/col/f2/derived/par.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ParallelWorkerEnv {
    pub is_autovacuum: bool,
    pub is_under_postmaster: bool,
    pub recovery_in_progress: bool,
    pub in_parallel_mode: bool,
    pub is_parallel_worker: bool,
    pub is_subtransaction: bool,
    pub heap_is_local: bool,
    pub index_is_local: bool,
    pub worker_paced: bool,
    pub maint_async_enabled: bool,
    pub max_parallel_workers: i32,
    pub max_parallel_maintenance_workers: i32,
    pub rel_parallel_workers: Option<u32>,
}

impl Default for ParallelWorkerEnv {
    fn default() -> Self {
        Self {
            is_autovacuum: false,
            is_under_postmaster: true,
            recovery_in_progress: false,
            in_parallel_mode: false,
            is_parallel_worker: false,
            is_subtransaction: false,
            heap_is_local: false,
            index_is_local: false,
            worker_paced: false,
            maint_async_enabled: true,
            max_parallel_workers: 6,
            max_parallel_maintenance_workers: 2,
            rel_parallel_workers: None,
        }
    }
}

/// Computes the maximum parallel `aux_workers` available for a derived refresh/rebuild
/// (`sift_derived_refresh_max_workers` in `src/col/f2/derived/par.c`).
pub const fn derived_refresh_max_workers(env: &ParallelWorkerEnv) -> u32 {
    if env.is_autovacuum
        || !env.is_under_postmaster
        || env.recovery_in_progress
        || env.in_parallel_mode
        || env.is_parallel_worker
        || env.is_subtransaction
        || env.heap_is_local
        || env.index_is_local
        || env.max_parallel_workers <= 0
        || env.max_parallel_maintenance_workers <= 0
        || (env.worker_paced && !env.maint_async_enabled)
    {
        return 0;
    }
    let cap = if env.max_parallel_maintenance_workers < env.max_parallel_workers {
        env.max_parallel_maintenance_workers as u32
    } else {
        env.max_parallel_workers as u32
    };
    match env.rel_parallel_workers {
        Some(rel_pw) if rel_pw < cap => rel_pw,
        _ => cap,
    }
}

/// Computes the actual parallel `aux_workers` count to launch for `nparts`
/// (`sift_derived_parallel_build` in `src/col/f2/derived/par.c`).
pub const fn effective_parallel_workers(
    env: &ParallelWorkerEnv,
    nparts: usize,
    single_part_granules: u32,
    can_split_single: bool,
) -> u32 {
    let max_w = derived_refresh_max_workers(env);
    if max_w == 0 || nparts == 0 {
        return 0;
    }
    let work_cap = if nparts == 1 {
        if can_split_single && single_part_granules >= 2 {
            single_part_granules / 2
        } else {
            return 0;
        }
    } else {
        (nparts - 1) as u32
    };
    if max_w < work_cap { max_w } else { work_cap }
}

/// Minimum dirty parts admitted per step in `sift_derived_parallel_refresh` (`par.c`):
/// when `building && max_workers > 0`, admit at least `max_workers + 1` parts so the
/// leader and all parallel `aux_workers` stay fed even under a tight byte cap.
#[inline]
pub const fn parallel_refresh_min_parts(building: bool, max_workers: u32) -> usize {
    if building && max_workers > 0 {
        max_workers as usize + 1
    } else {
        1
    }
}

/// Number of parts admitted into `sift_derived_parallel_build` (`build_parts` in `refresh.c`):
/// during async building (`!is_initial_build`) with `max_workers > 0`, admit at least
/// `max_workers + 1` parts even if `bytes >= cap`.
pub fn parallel_build_admit_count(
    parts: &[SourcePart],
    cap: u64,
    is_initial_build: bool,
    max_workers: u32,
) -> usize {
    let par_w = if is_initial_build {
        0
    } else {
        max_workers as usize
    };
    let mut parallel_n = 0usize;
    let mut bytes = 0u64;
    while parallel_n < parts.len()
        && (is_initial_build || bytes < cap || (par_w > 0 && parallel_n <= par_w))
    {
        bytes = bytes.saturating_add(parts[parallel_n].part.nbytes);
        parallel_n += 1;
    }
    parallel_n
}

/// Scope build dispatch predicate (`src/col/f2/scope/am.c`):
/// bypass serial incremental refresh when `building && aux_workers > 0` so parallel
/// `aux_workers` rebuild the scope summary directly.
#[inline]
pub const fn scope_should_incremental_refresh(
    has_old: bool,
    building: bool,
    aux_workers: u32,
) -> bool {
    has_old && !(building && aux_workers > 0)
}

/// Scope build step-cap predicate (`src/col/f2/scope/am.c`):
/// bypass the serial step-cap partition cut when parallel `aux_workers > 0` are active
/// unless `keep_ready` requires incremental publication.
#[inline]
pub const fn scope_should_apply_step_cap(
    step_cap: u64,
    has_old: bool,
    aux_workers: u32,
    keep_ready: bool,
) -> bool {
    step_cap > 0 && ((!has_old && aux_workers == 0) || keep_ready)
}

/// Contiguous granule range work item produced by splitting a dirty part.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DirtyRangeWork {
    pub part_idx: usize,
    pub src_gen: u64,
    pub start_granule: u32,
    pub end_granule: u32,
    pub est_bytes: u64,
}

/// Splits dirty [`PartPlan`] entries into contiguous dirty granule runs, then
/// bisects the largest runs until at least `target_ranges` items exist.
pub fn split_and_bisect_dirty_plan(
    parts: &[PartPlan],
    target_ranges: usize,
) -> Vec<DirtyRangeWork> {
    let mut work: Vec<DirtyRangeWork> = Vec::new();
    for (part_idx, pp) in parts.iter().enumerate() {
        if pp.reuse
            || pp.unsettled_carry
            || pp.before_cursor
            || pp.after_target
            || pp.budget_deferred
        {
            continue;
        }
        let mut g = 0u32;
        while g < pp.ngranules {
            if !pp.is_granule_dirty(g) {
                g += 1;
                continue;
            }
            let start = g;
            while g < pp.ngranules && pp.is_granule_dirty(g) {
                g += 1;
            }
            let len = g - start;
            let est_bytes = (pp.source.part.nbytes.saturating_mul(u64::from(len)))
                / u64::from(pp.ngranules.max(1));
            work.push(DirtyRangeWork {
                part_idx,
                src_gen: pp.source.part.part_gen,
                start_granule: start,
                end_granule: g,
                est_bytes,
            });
        }
    }

    while work.len() < target_ranges {
        let Some((best_idx, best)) = work
            .iter()
            .enumerate()
            .filter(|(_, w)| w.end_granule - w.start_granule >= 2)
            .max_by_key(|(_, w)| (w.est_bytes, w.end_granule - w.start_granule))
            .map(|(i, w)| (i, *w))
        else {
            break;
        };
        let mid = best.start_granule + (best.end_granule - best.start_granule) / 2;
        let left_len = mid - best.start_granule;
        let total_len = best.end_granule - best.start_granule;
        let left_bytes =
            (best.est_bytes.saturating_mul(u64::from(left_len))) / u64::from(total_len);
        let right_bytes = best.est_bytes.saturating_sub(left_bytes);
        work[best_idx] = DirtyRangeWork {
            end_granule: mid,
            est_bytes: left_bytes,
            ..best
        };
        work.push(DirtyRangeWork {
            start_granule: mid,
            est_bytes: right_bytes,
            ..best
        });
    }
    work
}

/// Parallel worker granule span (`SiftBuildSpan` in `src/col/f2/derived/span.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BuildSpan {
    pub first: u64,
    pub end: u64,
}

pub const fn build_span(total: u64, participant: usize, participants: usize) -> BuildSpan {
    if participants == 0 {
        return BuildSpan { first: 0, end: 0 };
    }
    let p = participants as u64;
    let w = participant as u64;
    let size = total / p;
    let extra = total % p;
    let min_ex = if extra < w { extra } else { w };
    let first = size * w + min_ex;
    let add = if w < extra { 1 } else { 0 };
    BuildSpan {
        first,
        end: first + size + add,
    }
}

/// Water-filling load balancer matching `sift_build_span_level()`.
pub fn build_span_level(total: u64, loads: &[u64], who: usize) -> BuildSpan {
    if loads.is_empty() || who >= loads.len() {
        return BuildSpan { first: 0, end: 0 };
    }
    let fill = |level: u64| -> u64 { loads.iter().map(|&l| level.saturating_sub(l)).sum() };
    let mut lo = 0u64;
    let mut hi = loads[0].saturating_add(total);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if fill(mid) >= total {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let mut extra = if lo == 0 {
        0
    } else {
        total.saturating_sub(fill(lo - 1))
    };
    let mut span = BuildSpan { first: 0, end: 0 };
    for &load in loads.iter().take(who + 1) {
        let mut n = if lo > 0 && lo - 1 > load {
            (lo - 1) - load
        } else {
            0
        };
        if extra > 0 && load < lo {
            n += 1;
            extra -= 1;
        }
        span = BuildSpan {
            first: span.end,
            end: span.end + n,
        };
    }
    span
}

/// Pre-reclaim bloat classification (`SiftDerivedPreReclaim` in `idle_tail.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreReclaimState {
    pub clean: bool,
    pub bloated: bool,
    pub quarantined_bloat: bool,
}

pub fn eval_pre_reclaim(
    total_blocks: u32,
    live_blocks: u32,
    quarantined_blocks: u32,
) -> PreReclaimState {
    if total_blocks == 0 {
        return PreReclaimState {
            clean: true,
            bloated: false,
            quarantined_bloat: false,
        };
    }
    let free_or_dead = u64::from(total_blocks.saturating_sub(live_blocks));
    let bloated = free_or_dead.saturating_mul(100)
        >= u64::from(total_blocks).saturating_mul(SIFT_DERIVED_PRE_BLOAT_PCT);
    let quarantined_bloat = u64::from(quarantined_blocks).saturating_mul(100)
        >= u64::from(total_blocks).saturating_mul(SIFT_DERIVED_PRE_BLOAT_PCT);
    PreReclaimState {
        clean: !bloated && !quarantined_bloat,
        bloated,
        quarantined_bloat,
    }
}

/// Computes the target block cut below which tail payloads should be relocated.
pub fn compute_tail_cut(high_water: u32, live_blocks: u32) -> Option<u32> {
    if high_water <= 2 || live_blocks >= high_water {
        return None;
    }
    let slack = high_water - live_blocks;
    if u64::from(slack).saturating_mul(100)
        < u64::from(high_water).saturating_mul(SIFT_DERIVED_PRE_BLOAT_PCT)
    {
        return None;
    }
    Some(live_blocks.max(2))
}

/// Identifies payload generations touching blocks at or above `cut`.
pub fn plan_idle_tail_relocation(ledger: &DerivedLedger, cut: u32, skip_gen_from: u64) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut gens = Vec::new();
    for r in &ledger.records {
        let dg = r.link.derived_gen;
        if dg == 0 || (skip_gen_from != 0 && dg >= skip_gen_from) {
            continue;
        }
        if r.part.header_blk >= cut && seen.insert(dg) {
            gens.push(dg);
        }
    }
    gens
}

/// Refresh scheduling policy (`SiftDerivedOptions` / `schedule.c`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RefreshSchedulePolicy {
    pub delay_ms: u32,
    pub threshold: u64,
    pub scale_factor: f64,
    pub async_enabled: bool,
}

impl Default for RefreshSchedulePolicy {
    fn default() -> Self {
        Self {
            delay_ms: 500,
            threshold: 1000,
            scale_factor: 0.05,
            async_enabled: true,
        }
    }
}

impl RefreshSchedulePolicy {
    pub fn effective_threshold(&self, live_rows: u64) -> u64 {
        let scaled = ((live_rows as f64) * self.scale_factor.max(0.0)) as u64;
        self.threshold.saturating_add(scaled)
    }

    pub fn needs_refresh(&self, live_rows: u64, dirty_rows: u64, has_resume: bool) -> bool {
        if has_resume {
            return true;
        }
        dirty_rows > 0 && dirty_rows >= self.effective_threshold(live_rows)
    }
}

/// Snapshot-bound coverage classification (`SiftDerivedCoverage` in `coverage.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DerivedCoverage {
    Direct,
    Correct,
    Refold,
    New,
    Excluded,
}

/// Inputs to [`classify_leaf`] (`SiftDerivedLeafInput` in `coverage.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedLeafInput {
    pub pruned: bool,
    pub has_derived: bool,
    pub live_enabled: bool,
    pub has_prior_cd: bool,
    pub cd_matches: bool,
    pub prior_cd_ready: bool,
    pub has_col_delta: bool,
    pub has_dv_delta: bool,
    pub baseline_valid: bool,
    pub has_rel_edit: bool,
    pub delta_bounded: bool,
}

/// Mirrors `sift_derived_classify_leaf()` in `src/col/f2/derived/coverage.h`.
pub const fn classify_leaf(input: &DerivedLeafInput) -> DerivedCoverage {
    if input.pruned {
        return DerivedCoverage::Excluded;
    }
    if !input.has_derived {
        return DerivedCoverage::New;
    }
    if !input.has_col_delta
        && !input.has_dv_delta
        && !input.has_rel_edit
        && (!input.has_prior_cd || input.cd_matches)
    {
        return DerivedCoverage::Direct;
    }
    if !input.live_enabled || !input.baseline_valid || !input.delta_bounded {
        return DerivedCoverage::Refold;
    }
    if input.has_prior_cd && (!input.cd_matches || input.has_dv_delta) && !input.prior_cd_ready {
        return DerivedCoverage::Refold;
    }
    DerivedCoverage::Correct
}

/// Pure three-valued predicate evaluator for derived partial-index quals (`eval.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalPredicate {
    EqI64 { col: usize, val: i64 },
    GtI64 { col: usize, val: i64 },
    LtI64 { col: usize, val: i64 },
    IsNotNull { col: usize },
    And(Vec<EvalPredicate>),
    Or(Vec<EvalPredicate>),
}

/// Three-valued SQL predicate result (`True`, `False`, `Unknown` on NULL).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TriBool {
    True,
    False,
    Unknown,
}

fn eval_cmp(row: &[Option<i64>], col: usize, pred: impl FnOnce(i64) -> bool) -> TriBool {
    match row.get(col).copied().flatten() {
        Some(v) if pred(v) => TriBool::True,
        Some(_) => TriBool::False,
        None => TriBool::Unknown,
    }
}

fn eval_logical(
    terms: &[EvalPredicate],
    row: &[Option<i64>],
    short_circuit: TriBool,
    all_ok: TriBool,
) -> TriBool {
    let mut saw_unknown = false;
    for t in terms {
        let r = eval_derived_predicate(t, row);
        if r == short_circuit {
            return short_circuit;
        }
        if r == TriBool::Unknown {
            saw_unknown = true;
        }
    }
    if saw_unknown {
        TriBool::Unknown
    } else {
        all_ok
    }
}

pub fn eval_derived_predicate(pred: &EvalPredicate, row: &[Option<i64>]) -> TriBool {
    match pred {
        EvalPredicate::EqI64 { col, val } => eval_cmp(row, *col, |v| v == *val),
        EvalPredicate::GtI64 { col, val } => eval_cmp(row, *col, |v| v > *val),
        EvalPredicate::LtI64 { col, val } => eval_cmp(row, *col, |v| v < *val),
        EvalPredicate::IsNotNull { col } => {
            if row.get(*col).copied().flatten().is_some() {
                TriBool::True
            } else {
                TriBool::False
            }
        }
        EvalPredicate::And(terms) => eval_logical(terms, row, TriBool::False, TriBool::True),
        EvalPredicate::Or(terms) => eval_logical(terms, row, TriBool::True, TriBool::False),
    }
}

/// Diagnostic inspection summary of a derived ledger (`check.c` / `inspect.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InspectReport {
    pub record_count: usize,
    pub epoch_count: usize,
    pub distinct_payloads: usize,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
    pub dir_pages: usize,
    pub epoch_pages: usize,
    pub has_resume_cursor: bool,
    pub epoch_digest: u64,
    pub issues: Vec<String>,
}

/// Runs structural & consistency checks over an in-memory [`DerivedLedger`].
pub fn inspect_ledger(ledger: &DerivedLedger) -> InspectReport {
    let mut report = InspectReport {
        record_count: ledger.records.len(),
        epoch_count: ledger.epochs.len(),
        total_linked_rows: ledger.header.total_linked_rows,
        total_derived_bytes: ledger.header.total_derived_bytes,
        dir_pages: ledger.dir_blocks.len(),
        epoch_pages: ledger.epoch_blocks.len(),
        has_resume_cursor: ledger.resume.src_gen != 0,
        epoch_digest: ledger.epoch_digest,
        ..InspectReport::default()
    };
    let payloads: HashSet<u64> = ledger
        .records
        .iter()
        .map(|r| r.link.derived_gen)
        .filter(|&g| g != 0)
        .collect();
    report.distinct_payloads = payloads.len();

    if let Err(e) = SortedEpochs::validate(&ledger.epochs) {
        report.issues.push(format!("epoch ordering invalid: {e}"));
    } else if ledger.epoch_digest != 0
        && !ledger.epochs.is_empty()
        && let Ok(se) = SortedEpochs::validate(&ledger.epochs)
        && se.digest() != ledger.epoch_digest
    {
        report
            .issues
            .push("stored epoch_digest disagrees with epochs".to_owned());
    }
    if let Ok(mode) = ledger.link_mode() {
        for (i, r) in ledger.records.iter().enumerate() {
            let prev = if i > 0 {
                Some(&ledger.records[i - 1])
            } else {
                None
            };
            if let Err(e) = validate_record(mode, r, prev, false) {
                report.issues.push(format!("record[{i}]: {e}"));
                break;
            }
        }
    } else {
        report.issues.push("invalid link_mode in header".to_owned());
    }
    report
}
