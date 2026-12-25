//! Decisions of a derived refresh: what a step carries, rebuilds, publishes and reclaims.

use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};

use crate::parallel::PartDisp;

pub const TRIG_NONE: u32 = 0;
pub const TRIG_BASE_DV: u32 = 1;
pub const TRIG_BASE_L0: u32 = 2;
pub const TRIG_LOOKUP_JOURNAL: u32 = 3;
pub const REBUILD_NEW_PART: u16 = 1 << 0;
pub const REBUILD_LOOKUP: u16 = 1 << 4;

/// What made a refresh rebuild, when nothing named it yet.
#[must_use]
pub const fn refresh_trigger(current: u32, rebuild_reasons: u16) -> u32 {
    if current != TRIG_NONE || rebuild_reasons == 0 {
        current
    } else if rebuild_reasons & REBUILD_NEW_PART != 0 {
        TRIG_BASE_L0
    } else if rebuild_reasons & REBUILD_LOOKUP != 0 {
        TRIG_LOOKUP_JOURNAL
    } else {
        TRIG_BASE_DV
    }
}

/// How many leading parts one parallel step takes: all of a full build, else up to the
/// byte cap but at least one per participant.
#[must_use]
pub fn parallel_admission(
    sizes: impl Iterator<Item = u64>,
    full: bool,
    cap: u64,
    workers: i32,
) -> i32 {
    let mut bytes = 0u64;
    let mut n = 0;
    for size in sizes {
        if !(full || bytes < cap || (workers > 0 && n <= workers)) {
            break;
        }
        bytes += size;
        n += 1;
    }
    n
}

/// Progress of the serial refresh loop over the planned parts.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedRun {
    pub more: bool,
    pub remaining_after: bool,
    pub did_work: bool,
}

impl SiftDerivedRun {
    /// Accounts a part that was carried instead of rebuilt.
    pub fn carried(&mut self, disp: u8, outside_window: bool) {
        if disp == PartDisp::UnsettledCarry as u8 {
            self.did_work = true;
        } else if disp == PartDisp::DeferredCarry as u8 || disp == PartDisp::DeferredPending as u8 {
            self.more = true;
            self.remaining_after |= !outside_window;
        }
    }
}

/// The ledger facts refresh decisions read.
#[derive(Copy, Clone, Debug, Default)]
pub struct LedgerFacts {
    pub v3: bool,
    pub state: u8,
    pub link_mode: u8,
    pub resume_gen: u64,
    pub synced_version: u64,
    pub validated_version: u64,
    pub validated_count: u32,
    pub records: i32,
    pub has_dv: bool,
    pub keyed: bool,
}

impl LedgerFacts {
    #[must_use]
    pub const fn ready(&self) -> bool {
        self.state == SiftDerivedState::Ready as u8
    }

    #[must_use]
    pub const fn building(&self) -> bool {
        self.state == SiftDerivedState::Building as u8
    }

    #[must_use]
    pub const fn granule_links(&self) -> bool {
        self.link_mode == SiftDerivedLinkMode::GranuleLinks as u8
    }

    const fn complete(&self) -> bool {
        self.v3 && self.resume_gen == 0 && self.synced_version != 0
    }

    /// Whether the validated epochs may stand for a walk of the base.
    #[must_use]
    pub const fn epochs_checkable(&self, links: u32) -> bool {
        self.complete() && self.validated_count <= links
    }

    /// Nothing was published since the validated version and no deletes are tracked.
    #[must_use]
    pub const fn epochs_at(&self, manifest_version: u64) -> bool {
        !self.has_dv && self.validated_version != 0 && self.validated_version == manifest_version
    }

    /// Whether unchanged sources can be told apart by their epochs.
    #[must_use]
    pub const fn can_skip_unchanged(&self) -> bool {
        self.complete()
            && self.ready()
            && self.validated_version != 0
            && self.validated_count as i64 <= self.records as i64
    }

    /// An incremental step on a complete index waits out the storage backlog.
    #[must_use]
    pub const fn defers_to_backpressure(&self) -> bool {
        self.ready() && self.records > 0 && self.resume_gen == 0 && self.synced_version != 0
    }

    /// A complete ledger must rewrite its watermark when the validated epochs moved.
    #[must_use]
    pub fn watermark_stale(&self, fresh_count: u32, same_epochs: bool) -> bool {
        !self.complete() || self.validated_count != fresh_count || !same_epochs
    }
}

/// A populate of an empty granule-linked index is split into scheduled steps.
#[must_use]
pub const fn schedule_due(
    populate: bool,
    current: bool,
    creating: bool,
    granule_links: bool,
    previous: &LedgerFacts,
) -> bool {
    populate
        && !current
        && previous.records == 0
        && granule_links
        && (creating || previous.building())
}

/// Whether an index is owed a refresh before any look at its base; `None` when the base
/// decides.
#[must_use]
pub const fn needs_refresh_by_state(
    state: u8,
    async_build: bool,
    async_mode: bool,
    check_mode: bool,
) -> Option<bool> {
    if state == 0 || state == SiftDerivedState::Building as u8 {
        Some(async_build || async_mode)
    } else if check_mode && !async_mode {
        Some(false)
    } else if state != SiftDerivedState::Ready as u8 && !check_mode {
        Some(true)
    } else if state == SiftDerivedState::Detached as u8 {
        Some(false)
    } else {
        None
    }
}

/// What the built ledger changes against the published one.
#[derive(Copy, Clone, Debug, Default)]
pub struct PublishDiff {
    pub records_same: bool,
    pub cert_changed: bool,
    pub totals_changed: bool,
    pub synced_changed: bool,
    pub full_rebuild: bool,
}

#[must_use]
pub const fn publish_needed(d: PublishDiff, previous: &LedgerFacts) -> bool {
    !d.records_same
        || d.cert_changed
        || d.totals_changed
        || (d.synced_changed
            && (d.full_rebuild || !previous.ready() || previous.synced_version == 0))
}

/// What the index looked like before a maintenance refresh.
#[derive(Copy, Clone, Debug, Default)]
pub struct Reclaim {
    pub clean: bool,
    pub bloated: bool,
    pub quarantined_bloat: bool,
}

/// Whether the refresh already owes reclaim passes of its own.
#[must_use]
pub const fn reclaim_owed(pre: Reclaim, changed: bool, preagg: bool) -> bool {
    !changed || pre.bloated || pre.quarantined_bloat || !preagg
}

/// Generations at or above the returned floor are not moved by the first pass.
#[must_use]
pub const fn reclaim_floor(pre: Reclaim, changed: bool, pass_floor: u64) -> u64 {
    if changed && !pre.bloated {
        pass_floor
    } else {
        0
    }
}

pub const TRIG_MANUAL: u32 = 5;

/// Outcome of advancing a sorted ledger scan to `target_gen` (`source_record` in `refresh.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceRecordStep {
    pub next_pos: usize,
    pub matched: bool,
    pub new_last_gen: u64,
    pub saw_missing: bool,
}

/// Scans `src_gens[start_pos..]` for `target_gen`, flagging any skipped non-synthetic
/// generation distinct from `last_gen` (`source_record` in `src/col/f2/derived/refresh.c`).
pub fn find_source_record_step(
    src_gens: &[u64],
    start_pos: usize,
    target_gen: u64,
    last_gen: u64,
) -> SourceRecordStep {
    let mut pos = start_pos;
    let mut saw_missing = false;
    while pos < src_gens.len() {
        let g = src_gens[pos];
        if g >= target_gen {
            if g == target_gen {
                return SourceRecordStep {
                    next_pos: pos,
                    matched: true,
                    new_last_gen: target_gen,
                    saw_missing,
                };
            }
            return SourceRecordStep {
                next_pos: pos,
                matched: false,
                new_last_gen: last_gen,
                saw_missing,
            };
        }
        if !crate::record::is_synthetic_gen(g) && g != last_gen {
            saw_missing = true;
        }
        pos += 1;
    }
    SourceRecordStep {
        next_pos: pos,
        matched: false,
        new_last_gen: last_gen,
        saw_missing,
    }
}

/// Checks whether a derived refresh should invoke `ops->finish` (`build_parts` in `refresh.c`).
#[must_use]
pub const fn should_run_ops_finish(
    has_finish: bool,
    more: bool,
    building: bool,
    is_global_preagg: bool,
) -> bool {
    has_finish && (!more || !building || !is_global_preagg)
}

/// Checks whether `build_parts` can certify lookup stamps on the built ledger.
#[must_use]
pub const fn should_certify_lookup(
    has_lookup_view: bool,
    more: bool,
    prev_certified: bool,
) -> bool {
    has_lookup_view && (!more || prev_certified)
}

/// Evaluates whether `sift_derived_refresh` needs to execute a refresh/publish step
/// (`sift_derived_refresh` in `refresh.c`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub const fn derived_needs_refresh_step(
    has_output: bool,
    scope_snapshot: bool,
    same_base: bool,
    same_mode: bool,
    has_plan: bool,
    has_ops_build: bool,
    state_changed: bool,
    synced_changed: bool,
    scope_delta_only: bool,
    ops_refresh_needed: bool,
) -> bool {
    has_output
        || scope_snapshot
        || !same_base
        || !same_mode
        || (has_plan && !has_ops_build)
        || state_changed
        || (synced_changed && (!has_plan || !scope_delta_only))
        || (has_plan && ops_refresh_needed)
}

/// Evaluates `last_refresh_payload_unchanged` after `sift_derived_refresh`.
#[must_use]
pub const fn eval_payload_unchanged(
    changed: bool,
    written_bytes: u64,
    rebuilt_batches: u64,
    prev_n: i32,
    next_n: i32,
    prev_bytes: u64,
    next_bytes: u64,
) -> bool {
    changed
        && written_bytes == 0
        && rebuilt_batches == 0
        && prev_n > 0
        && next_n == prev_n
        && next_bytes == prev_bytes
}

/// Resolves the trigger recorded in maintenance observability (`sift_derived_refresh`).
#[must_use]
pub const fn effective_refresh_trigger(step_active: bool, trigger: u32) -> u32 {
    if !step_active {
        TRIG_MANUAL
    } else if trigger != TRIG_NONE {
        trigger
    } else {
        TRIG_BASE_L0
    }
}

/// Post-refresh tail & reclaim decisions inside `derived_step` (`src/col/f2/derived/refresh.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StepPostRefresh {
    pub carry_tail: bool,
    pub check_fresh_tail: bool,
    pub pass_gen_floor_needed: bool,
}

/// Evaluates `carry_tail`, whether to probe `sift_derived_fresh_tail`, and whether
/// `pass_gen_floor` should be allocated (`derived_step` in `refresh.c`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub const fn eval_step_post_refresh(
    has_res: bool,
    is_preagg: bool,
    changed: bool,
    payload_unchanged: bool,
    step_done: bool,
    pre: Reclaim,
    blocks_not_grown: bool,
) -> StepPostRefresh {
    let pass_gen_floor_needed = has_res && (pre.quarantined_bloat || !is_preagg);
    let carry_tail = has_res
        && is_preagg
        && changed
        && payload_unchanged
        && step_done
        && pre.clean
        && !pre.bloated
        && !pre.quarantined_bloat
        && blocks_not_grown;
    let check_fresh_tail =
        !carry_tail && has_res && changed && step_done && pre.clean && !pre.bloated;
    StepPostRefresh {
        carry_tail,
        check_fresh_tail,
        pass_gen_floor_needed,
    }
}

/// Decides whether `derived_step` should retry tail reclaim with `skip = 0`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub const fn should_retry_reclaim_unfiltered(
    step_done: bool,
    skip: u64,
    quarantined_bloat: bool,
    step_spent: bool,
    blocks_after: u32,
    blocks_before: u32,
    reclaim_due: bool,
) -> bool {
    step_done
        && skip != 0
        && quarantined_bloat
        && !step_spent
        && blocks_after >= blocks_before
        && reclaim_due
}

/// Decides whether `derived_step` should call `sift_col_meta_note_ok`.
#[must_use]
pub const fn should_note_step_ok(
    changed: bool,
    step_busy: bool,
    step_deferred: bool,
    step_more: bool,
    spent: bool,
    failures_consec: u32,
) -> bool {
    changed || (!step_busy && !step_deferred && !(step_more && spent) && failures_consec > 0)
}
