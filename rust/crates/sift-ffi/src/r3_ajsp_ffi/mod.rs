//! Live C-ABI cutover modules (`r3_ajsp_ffi`) backed by `sift-planner`,
//! `sift-scope-plan`, `sift-maint`, and `sift-quarantine`.
//!
//! All fallible PostgreSQL calls remain control-flow-inverted on the C host side so
//! zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod col_am_orch;
pub mod col_scope_guard;
pub mod join_batch_pipe;
pub mod join_hash_exec;
pub mod join_lookup_found;
#[cfg(feature = "host-pg")]
pub mod join_pg_ap;
pub mod join_pg_leaf;
pub mod maint_inspect;
pub mod maint_orch;
pub mod maint_orch_ext;
pub mod maint_quar_entry_ffi;
pub mod maint_step;
pub mod quar_orch;
pub mod quar_pg_entry;
pub mod quar_pg_ops;
pub mod quar_sql;
pub mod s1_star_host;
pub mod scope_route;
pub mod star_lazy_probe;
pub mod star_run_par;
pub mod unnest_pairs;
