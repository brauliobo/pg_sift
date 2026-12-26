#![forbid(unsafe_code)]

//! Lock-minimal corruption containment and quarantine registry (`src/core/quarantine/`).
//!
//! Built entirely in safe Rust (`#![forbid(unsafe_code)]`) over `sift-shm`'s
//! compile-time lock-ordered [`sift_shm::ShmLock`] at `LEVEL_QUAR_SHM`.

pub mod fsm;
pub mod inspection;
pub mod local_cache;
pub mod orch;
pub mod registry;
pub mod shm_ops;
pub mod types;

pub use fsm::{
    DamageDisposition, QuarGuardDecision, QuarPersistAction, QuarPersistState, QuarSet,
    QuarSetBackendCache, disambiguate_damage, evaluate_guard, evaluate_persistence,
};
pub use local_cache::QuarBackendCache;
pub use registry::QuarRegistry;
pub use types::{
    OnCorruption, QUAR_ASK_RETRY_US, QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_LOCAL, QUAR_REASON_LEN,
    QUAR_SPILL, QuarDiagnosticRow, QuarEntry, QuarKey, QuarRegistryStats, QuarSkip, QuarSnapshot,
};

pub use inspection as r3_sql;
