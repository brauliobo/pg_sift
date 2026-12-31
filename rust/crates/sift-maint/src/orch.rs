//! Pure-Rust maintenance orchestration policies for F1/F2 promotion, merge, rewrite,
//! VACUUM merge budget loop, and launcher/worker scheduling (`src/core/maint/{maint,sched_pg,vacuum}.c`).

use crate::step_acct::SEG_WBUF_SEALED;
use crate::types::MaintMode;

pub(crate) const SELF_PROMOTE_SEALED: i32 = 4;
pub(crate) const SELF_PROMOTE_HARD_SEALED: i32 = 64;
pub const SELF_PROMOTE_BUDGET: i32 = 1;
pub(crate) const ROOM_SPARE: i32 = 16;
pub const SIFT_DIR_POLICY_MAX: i32 = 1024;
pub(crate) const SIFT_HORIZON_SAMPLE_SECS: i64 = 15;

/// Step result enum matching `SiftStepResult` in `core/maint/maint.h`.
pub const SIFT_STEP_IDLE: i32 = 0;
pub const SIFT_STEP_DONE: i32 = 1;
pub use sift_abi::engine::SIFT_STEP_FAILED;

/// Per-backend maintenance scheduler configuration state (`sched_pg.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MaintServerCfg {
    pub async_on: bool,
    pub max_workers: i32,
    pub naptime_ms: i32,
    pub launcher_registered: bool,
    pub worker_db: u32,
    pub session_launched: bool,
}

impl Default for MaintServerCfg {
    fn default() -> Self {
        Self::new()
    }
}

impl MaintServerCfg {
    pub const fn new() -> Self {
        Self {
            async_on: true,
            max_workers: 2,
            naptime_ms: 2000,
            launcher_registered: false,
            worker_db: 0,
            session_launched: false,
        }
    }

    #[inline]
    pub const fn workers_disabled(&self) -> bool {
        self.max_workers == 0
    }

    #[inline]
    pub const fn async_enabled(&self) -> bool {
        self.max_workers > 0 && (self.worker_db == 0 || self.session_launched || self.async_on)
    }

    /// Clamps `effective_max` cap by remaining non-legacy workers (`max(0, min(cap, configured - legacy))`).
    #[inline]
    pub const fn clamp_legacy_cap(cap: i32, configured: i32, legacy_workers: i32) -> i32 {
        let rem = configured - legacy_workers;
        let m = if cap < rem { cap } else { rem };
        if m > 0 { m } else { 0 }
    }

    /// Evaluates whether `host_should_yield` must force a yield before consulting the pacer.
    #[inline]
    pub const fn must_yield_before_pacer(
        &self,
        has_table: bool,
        active_workers: u32,
        table_max_workers: u32,
        worker_slot: u32,
        throttled: bool,
        has_earlier: bool,
    ) -> bool {
        !self.async_enabled()
            || (has_table && active_workers > table_max_workers)
            || (has_table && worker_slot > 0 && throttled && has_earlier)
    }

    /// Evaluates whether `sift_maint_enqueue_here` should call `sift_maint_dispatch`.
    #[inline]
    pub const fn should_dispatch_after_enqueue(mode: MaintMode, coalesced: bool, session_bumped: bool) -> bool {
        matches!(mode, MaintMode::Dynamic) || !coalesced || session_bumped
    }
}

/// Decision for one iteration of `sift_maint_sched_launcher_main`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LauncherAction {
    SleepUntilWoken,
    NapMs(i64),
    KickAndNapMs(i64),
}

#[derive(Debug)]
pub struct EvalLauncherRoundArgs {
    pub starts_blocked: bool,
    pub async_on: bool,
    pub sgen: u32,
    pub cleared_gen: u32,
    pub table_idle: bool,
    pub tail_deferred: bool,
    pub horizon_streaming: bool,
    pub horizon_watchable: bool,
    pub naptime_ms: i64,
}
/// Evaluates one round of the maintenance launcher loop.
pub const fn eval_launcher_round(
    EvalLauncherRoundArgs {
        starts_blocked,
        async_on,
        sgen,
        cleared_gen,
        table_idle,
        tail_deferred,
        horizon_streaming,
        horizon_watchable,
        naptime_ms,
    }: EvalLauncherRoundArgs,
) -> LauncherAction {
    if starts_blocked || (!async_on && sgen == cleared_gen) || table_idle {
        if tail_deferred {
            LauncherAction::NapMs(naptime_ms)
        } else if horizon_streaming || horizon_watchable {
            LauncherAction::NapMs(SIFT_HORIZON_SAMPLE_SECS * 1000)
        } else {
            LauncherAction::SleepUntilWoken
        }
    } else {
        LauncherAction::KickAndNapMs(naptime_ms)
    }
}

/// Decision for `sift_mops_after_seal` / `maybe_self_promote`.
#[inline]
pub const fn self_promote_threshold(allow_self_promote: bool) -> i32 {
    if allow_self_promote { SELF_PROMOTE_SEALED } else { SELF_PROMOTE_HARD_SEALED }
}

#[inline]
pub const fn should_self_promote(nsealed: i32, threshold: i32, in_backoff: bool, bulk_load_pending: bool) -> bool {
    nsealed >= threshold && !in_backoff && !bulk_load_pending
}

/// Next action inside `vacuum_merge`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VacMergeAction {
    WaitClaim(u64),
    Continue,
    StopDone,
    StopDeferred(u64),
}

/// Evaluates one iteration of `vacuum_merge`.
pub const fn eval_vacuum_merge_step(
    step_res: i32,
    busy_gen: u64,
    vacuum_to_fixed_point: bool,
    vacuum_budget: bool,
    written_delta: u64,
    limit: u64,
) -> VacMergeAction {
    if step_res == SIFT_STEP_IDLE && busy_gen != 0 {
        return VacMergeAction::WaitClaim(busy_gen);
    }
    if step_res != SIFT_STEP_DONE || !vacuum_to_fixed_point {
        return VacMergeAction::StopDone;
    }
    if vacuum_budget && written_delta >= limit {
        return VacMergeAction::StopDeferred(written_delta);
    }
    VacMergeAction::Continue
}

/// Next action inside `make_room_locked`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MakeRoomAction {
    WaitClaim(u64),
    Continue,
    Stop,
}

/// Evaluates one iteration of `make_room_locked` after running `promote_next`/`merge_next`.
pub const fn eval_make_room_step(step_res: i32, busy_gen: u64) -> MakeRoomAction {
    if step_res == SIFT_STEP_IDLE && busy_gen != 0 {
        MakeRoomAction::WaitClaim(busy_gen)
    } else if step_res == SIFT_STEP_DONE {
        MakeRoomAction::Continue
    } else {
        MakeRoomAction::Stop
    }
}

/// Computes `room_segments` threshold for an F1 directory snapshot.
#[inline]
pub const fn room_segments_threshold(dir_cap: i32, test_room_segments: i32) -> i32 {
    if test_room_segments > 0 { test_room_segments } else { dir_cap - ROOM_SPARE }
}

/// Counts `SIFT_SEG_WBUF_SEALED` entries in a segment-kind iterator.
pub fn count_sealed_kinds(kinds: impl IntoIterator<Item = u8>) -> i32 {
    let mut n = 0i32;
    for k in kinds {
        if k == SEG_WBUF_SEALED {
            n += 1;
        }
    }
    n
}

/// Evaluates whether a `sift_mops_f1_step` should defer due to backoff.
#[inline]
pub const fn f1_step_should_defer(meta_flags: u32, in_kind_backoff: bool) -> bool {
    (meta_flags & 0xFF) > 0 && in_kind_backoff
}

/// The number of maintenance workers there is room for among the worker processes of the server.
pub fn worker_limit(configured: i32, worker_processes: i32, others: i32) -> i32 {
    let reserve = if worker_processes <= 3 { 1 } else { (worker_processes / 4).max(2) };
    let free = worker_processes - reserve - others;
    configured.min((worker_processes / 2).max(1)).min(crate::types::MAX_WORKERS as i32).min(free).max(0)
}

/// How maintenance runs with these settings.
pub fn mode(async_maintenance: bool, preloaded: bool, has_table: bool, worker_limit: i32) -> u32 {
    use crate::shm_defer::SIFT_MAINT_MODE_LOCAL;
    use sift_host::pg_consts::{SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_MODE_LAUNCHER, SIFT_MAINT_MODE_OFF};
    match (async_maintenance && worker_limit > 0, has_table, preloaded) {
        (false, ..) => SIFT_MAINT_MODE_OFF,
        (_, false, _) => SIFT_MAINT_MODE_LOCAL,
        (.., true) => SIFT_MAINT_MODE_LAUNCHER,
        (.., false) => SIFT_MAINT_MODE_DYNAMIC,
    }
}
