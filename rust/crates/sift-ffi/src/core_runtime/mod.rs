//! Wave 5B-2 live C-ABI runtime modules:
//! - `sift-shm`: portable parallel primitives (`shm_par`, `shm_morsel`) and cluster memory admission (`shm_budget`).
//! - `sift-quarantine`: quarantine registry/FSM (`quarantine`) and Format-2 `QuarSet` (`qset`).
//! - `sift-maint`: OLTP pacer (`pacer`), horizon/WAL/standby/vacuum/crash policy (`maint_policy`),
//!   4-heap scheduler index & tail/clean stores (`maint_sched`), 4-tier picker (`maint_pick`),
//!   and worker/dead-PID reaper (`maint_reap`).
//! - Portable core runtime FFI (`arena_ffi`, `spool_ffi`, `stream_ffi`, `codec_bridge_ffi`).

pub mod arena_ffi;
pub mod codec_bridge_ffi;
pub mod codec_bridge_worker_ffi;
pub mod cpu_api;
pub mod maint_pick;
pub mod maint_pick_aux;
pub mod maint_policy;
pub mod maint_reap;
pub mod maint_sched;
pub mod pacer;
pub mod qset;
pub mod quarantine;
pub mod shm_budget;
pub mod shm_morsel;
pub mod shm_par;
pub mod spool_ffi;
pub mod stream_ffi;
