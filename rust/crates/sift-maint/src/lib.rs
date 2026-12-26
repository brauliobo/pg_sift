#![forbid(unsafe_code)]

//! 4-tier adaptive maintenance scheduler, OLTP pacer, standby horizon ring,
//! step/crash/vacuum state machines, and diagnostic inspection (`src/core/maint/`).
//!
//! Built entirely in `#![forbid(unsafe_code)]` Rust over `sift-shm` and `sift-quarantine`.

pub mod crash;
pub mod explain;
pub mod format_ux;
pub mod horizon;
pub mod inspect;
pub mod orch;
pub mod pacer;
pub mod sched;
pub mod standby;
pub mod step_acct;
pub mod step_fsm;
pub mod step_policy;
pub mod tomb_alg;
pub mod tomb_ops;
pub mod types;
pub mod vacuum_policy;
pub mod wal_budget;

pub use crash::{CRASH_LIMIT, CrashEvent, CrashMarker, CrashTracker};
pub use horizon::{
    HORIZON_RING_SLOTS, HORIZON_SAMPLE_SECS, HorizonSample, STANDBY_SAFE_LAG_SECS,
    StandbyHorizonRing, wraparound_urgent,
};
pub use inspect::{MaintDiag, MaintRow, MaintStatus, RelState, worker_blocker};
pub use pacer::{
    DEFER_CAP_US, FG_IDLE_US, FG_QUIET_US, LAT_FLOOR_US, LOCK_YIELD_US, PaceDecision, PaceLoad,
    PacerMode, PacerSnapshot, PacerState, decide, delay_ms, effective_cpu_slots,
};
pub use sched::{
    CleanStampStore, DeferDbs, HeapKind, MaintAdmission, MaintScheduler, PickMode, TailCursorStore,
};
pub use standby::{
    ReplicationKind, STANDBY_DEFER_LAG, STANDBY_SLOW_LAG, StandbyStatus, WalSenderSample,
    WalSenderState, blocks_tail, evaluate_senders,
};
pub use step_fsm::{
    CONNECT_BACKOFF_MAX_US, CONNECT_BACKOFF_US, StepBudget, StepErrorKind, classify_error,
    kind_backoff_us, next_connect_backoff_us,
};
pub use types::{
    COALESCE_OCCUPANCY, CleanStamp, DbState, EnqResult, FAIR_EVERY, MAINT_BUSY_US,
    MAINT_DEFER_STARVE_US, MAINT_DEFER_US, MAINT_L0_BACKOFF_MAX_MS, MAINT_L0_WATCHDOG_HITS,
    MAINT_LEASE_US, MAINT_SLOTS, MAX_WORKERS, MaintClaim, MaintCursor, MaintHost, MaintKind,
    MaintLive, MaintMode, MaintPhase, MaintPool, MaintReq, MaintStats, MaintTally, PacerTier,
    RefreshPolicy, RelHold, SIFT_REFRESH_BUILDING_FAST, SIFT_REFRESH_BUILDING_SCOPE, SkipReason,
    SlotState, StepOutcome, TailCursor, UnconnectedReason, WorkerSlot, WorkerTicket, aged_score,
    fast_reserve, kind_default_tier, pool_of_tier, score_for_tier,
};
pub use vacuum_policy::{
    VacuumPolicyAction, VacuumRewritePolicy, rewrite_budget, rewrite_cap, space_worth,
};
pub use wal_budget::{
    PACE_UNIT_PAGES, STEP_BUDGET_DEFAULT_BYTES, STEP_BUDGET_SYNC_STANDBY_BYTES, WalRateBucket,
    f2_step_budget, pace_deadline_us, pace_units,
};

pub use step_policy as r3_core;
