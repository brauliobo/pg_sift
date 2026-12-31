#![forbid(unsafe_code)]

//! 4-tier adaptive maintenance scheduler, OLTP pacer, standby horizon ring,
//! step/crash/vacuum state machines, and diagnostic inspection (`src/core/maint/`).
//!
//! Built entirely in `#![forbid(unsafe_code)]` Rust over `sift-shm` and `sift-quarantine`.

pub mod cache_limit;
pub mod crash;
pub mod crash_fs;
pub mod crt_host_pg_syms_records;
pub mod crt_reads_records;
pub mod csys_sql_api_wire_types;
pub mod csys_sql_status_records;
pub mod explain;
pub mod format_ux;
pub mod horizon;
pub mod horizon_holds;
pub mod horizon_ring;
pub mod maint_core_abi_types;
pub mod maint_inspect_abi_types;
pub mod maint_shm_consts;
pub mod maint_shm_types;
pub mod orch;
pub mod pacer;
pub mod pacer_telemetry;
pub mod pick_alg;
pub mod pjdir;
pub mod progress_abi_types;
pub mod progress_consts;
pub mod progress_fmt;
pub mod progress_snapshot;
pub mod relocate;
pub mod sched;
pub mod sched_abi_types;
pub mod shm_defer;
pub mod sort_runs;
pub mod standby;
pub mod step_acct;
pub mod step_fsm;
pub mod step_policy;
pub mod tomb;
pub mod tomb_alg;
pub mod types;
pub mod vacuum_policy;
pub mod wal_budget;

pub use crash::CRASH_LIMIT;
pub use horizon::{HORIZON_RING_SLOTS, HORIZON_SAMPLE_SECS, STANDBY_SAFE_LAG_SECS, wraparound_urgent};
pub use pacer::{
    DEFER_CAP_US, FG_IDLE_US, FG_QUIET_US, LAT_FLOOR_US, PaceDecision, PaceLoad, PacerMode, decide, delay_ms,
    effective_cpu_slots,
};
pub use sched::HeapKind;
pub use standby::{ReplicationKind, STANDBY_SLOW_LAG, WalSenderSample, WalSenderState, blocks_tail, evaluate_senders};
pub use step_fsm::kind_backoff_us;
pub use types::{
    CleanStamp, MAINT_DEFER_STARVE_US, MAINT_SLOTS, MAX_WORKERS, MaintKind, MaintMode, MaintPhase, MaintPool,
    PacerTier, SkipReason, SlotState, StepOutcome, pool_of_tier,
};
pub use vacuum_policy::{VacuumPolicyAction, VacuumRewritePolicy, rewrite_budget, rewrite_cap};
pub use wal_budget::{WalRateBucket, f2_step_budget, pace_deadline_us, pace_units};
