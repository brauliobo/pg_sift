#![forbid(unsafe_code)]

//! Lock-minimal corruption containment and quarantine registry (`src/core/quarantine/`).
//!
//! Built entirely in safe Rust (`#![forbid(unsafe_code)]`) over `sift-shm`'s
//! compile-time lock-ordered [`sift_shm::ShmLock`] at `LEVEL_QUAR_SHM`.

pub mod fsm;
pub mod inspection;
pub mod orch;
pub mod registry;
pub mod shm_ops;
pub mod types;

pub use fsm::{QuarGuardDecision, QuarPersistAction, evaluate_guard, evaluate_persistence};
pub use registry::QuarRegistry;
pub use types::{
    QUAR_ASK_RETRY_US, QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_LOCAL, QUAR_SPILL, QuarEntry, QuarKey,
    QuarSkip,
};
