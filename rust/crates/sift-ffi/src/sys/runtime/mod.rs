//! Portable core runtime C-ABI modules (`sys::runtime`):
//! - `sift-shm`: parallel primitives (`shm_par`, `shm_morsel`) and cluster memory admission (`shm_budget`).
//! - `sift-quarantine`: quarantine registry/FSM (`quarantine`) and Format-2 `QuarSet` (`qset`).
//! - `sift-maint`: OLTP pacer (`pacer`), policy (`maint_policy`), 4-heap scheduler (`maint_sched`),
//!   4-tier picker (`maint_pick`, `maint_pick_aux`), and worker/dead-PID reaper (`maint_reap`).
//! - Portable core runtime FFI (`arena`, `spool`, `stream`, `codec_bridge`, `codec_bridge_worker`, `cpu_api`).

pub use sift_pg_core::sys::runtime::arena;
pub mod codec_bridge;
pub mod codec_bridge_worker;
pub use sift_pg_core::sys::runtime::cpu_api;
pub use sift_pg_core::sys::runtime::maint_pick;
pub use sift_pg_core::sys::runtime::maint_pick_aux;
pub use sift_pg_core::sys::runtime::maint_policy;
pub use sift_pg_core::sys::runtime::maint_reap;
pub use sift_pg_core::sys::runtime::maint_sched;
pub use sift_pg_core::sys::runtime::pacer;
pub use sift_pg_core::sys::runtime::qset;
pub use sift_pg_core::sys::runtime::quarantine;
pub use sift_pg_core::sys::runtime::shm_budget;
pub use sift_pg_core::sys::runtime::shm_morsel;
pub use sift_pg_core::sys::runtime::shm_par;
pub use sift_pg_core::sys::runtime::spool;
pub mod stream;
