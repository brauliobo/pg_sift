//! Consolidated analytical planner C-ABI modules (`agg_core::plan`).

pub mod common;
pub mod consts;
pub use common::*;
#[cfg(feature = "host-pg")]
pub mod pg_common;
#[cfg(feature = "host-pg")]
pub use pg_common::*;

#[cfg(feature = "host-pg")]
pub mod bsort;
#[cfg(feature = "host-pg")]
pub mod bsort_cursor;
#[cfg(feature = "host-pg")]
pub mod bsort_merge;
#[cfg(feature = "host-pg")]
pub mod bsort_sort;
#[cfg(feature = "host-pg")]
pub mod col_scope_keys;
pub mod cost;
pub mod cte_scope;
#[cfg(feature = "host-pg")]
pub mod fuse_api;
#[cfg(feature = "host-pg")]
pub mod fuse_safety;
#[cfg(feature = "host-pg")]
pub mod host_spill;
#[cfg(feature = "host-pg")]
pub mod hybrid_agg;
#[cfg(feature = "host-pg")]
pub mod hybrid_core;
#[cfg(feature = "host-pg")]
pub mod hybrid_exec;
#[cfg(feature = "host-pg")]
pub mod hybrid_exec_rt;
#[cfg(feature = "host-pg")]
pub mod hybrid_plan;
#[cfg(feature = "host-pg")]
pub mod hybrid_quals;
pub mod hybrid_sel;
#[cfg(feature = "host-pg")]
pub mod hybrid_semi;
#[cfg(feature = "host-pg")]
pub mod hybrid_state;
#[cfg(feature = "host-pg")]
pub mod hybrid_store;
#[cfg(feature = "host-pg")]
pub mod join_abi;
#[cfg(feature = "host-pg")]
pub mod join_asof;
#[cfg(feature = "host-pg")]
pub mod join_asof_exec;
#[cfg(feature = "host-pg")]
pub mod join_batch_agg;
#[cfg(feature = "host-pg")]
pub mod join_grace;
#[cfg(feature = "host-pg")]
pub mod join_grace_spill;
#[cfg(feature = "host-pg")]
pub mod join_par;
pub mod join_plan;
pub mod join_push;
#[cfg(feature = "host-pg")]
pub mod join_series;
#[cfg(feature = "host-pg")]
pub mod join_shape;
#[cfg(feature = "host-pg")]
pub mod join_shared_dim;
#[cfg(feature = "host-pg")]
pub mod jsonb_qual;
#[cfg(feature = "host-pg")]
pub mod order_host;
#[cfg(feature = "host-pg")]
pub(crate) mod pb;
#[cfg(feature = "host-pg")]
pub mod pg_qual;
#[cfg(feature = "host-pg")]
pub mod pg_qual_bounds;
#[cfg(feature = "host-pg")]
pub mod pg_scope;
#[cfg(feature = "host-pg")]
pub mod pg_scope_keymap;
#[cfg(feature = "host-pg")]
pub mod pg_shells;
#[cfg(feature = "host-pg")]
pub mod pg_shells_spill;
#[cfg(feature = "host-pg")]
pub mod plan_core;
#[cfg(feature = "host-pg")]
pub mod plan_emit;
#[cfg(feature = "host-pg")]
pub mod plan_emit_cost;
#[cfg(feature = "host-pg")]
pub mod plan_extract;
#[cfg(feature = "host-pg")]
pub mod plan_extract_grain;
#[cfg(feature = "host-pg")]
pub mod plan_fuse_scope;
#[cfg(feature = "host-pg")]
pub mod plan_fuse_show;
#[cfg(feature = "host-pg")]
pub mod plan_rewrites;
pub mod plan_tail;
#[cfg(feature = "host-pg")]
pub mod plan_tail_ops;
#[cfg(feature = "host-pg")]
pub mod qual;
#[cfg(feature = "host-pg")]
pub mod qual_bq;
#[cfg(feature = "host-pg")]
pub mod qual_contains;
#[cfg(feature = "host-pg")]
pub mod qual_core;
#[cfg(feature = "host-pg")]
pub mod qual_exports;
#[cfg(feature = "host-pg")]
pub mod qual_jsonb;
#[cfg(feature = "host-pg")]
pub mod rank;
#[cfg(feature = "host-pg")]
pub mod rank_ops;
#[cfg(feature = "host-pg")]
pub mod rank_tail;
pub mod rules;
#[cfg(feature = "host-pg")]
pub mod star_abi;
#[cfg(feature = "host-pg")]
pub mod star_dense;
#[cfg(feature = "host-pg")]
pub mod star_exec;
#[cfg(feature = "host-pg")]
pub mod star_intersect;
pub mod star_lazy;
pub mod star_leaves;
pub mod star_plan;
pub mod star_plan_core;
#[cfg(feature = "host-pg")]
pub mod star_probe;
#[cfg(feature = "host-pg")]
pub mod star_probe_batch;
#[cfg(feature = "host-pg")]
pub mod star_push;
#[cfg(feature = "host-pg")]
pub mod star_radix;
#[cfg(feature = "host-pg")]
pub mod star_row;
#[cfg(feature = "host-pg")]
pub mod star_run;
#[cfg(feature = "host-pg")]
pub mod star_run_exports;
#[cfg(feature = "host-pg")]
pub mod time_bounds;
#[cfg(feature = "host-pg")]
pub mod unnest_core;
#[cfg(feature = "host-pg")]
pub mod unnest_rules;

// Transitional submodule aliases for untouched callers
pub use cost as cost_ffi;
pub use cte_scope as cte_scope_ffi;
#[cfg(feature = "host-pg")]
pub use hybrid_exec_rt as s1_hybrid_exec;
#[cfg(feature = "host-pg")]
pub use hybrid_plan as s1_hybrid_plan;
pub use hybrid_sel as hybrid_sel_ffi;
#[cfg(feature = "host-pg")]
pub use hybrid_store as s1_hybrid_store;
#[cfg(feature = "host-pg")]
pub use join_asof_exec as join_asof_exec_ffi;
#[cfg(feature = "host-pg")]
pub use join_batch_agg as join_batch_agg_ffi;
pub use join_plan as join_plan_ffi;
pub use join_push as join_push_ffi;
#[cfg(feature = "host-pg")]
pub use join_shared_dim as join_shared_dim_ffi;
#[cfg(feature = "host-pg")]
pub use pg_qual as agg2_qual;
#[cfg(feature = "host-pg")]
pub use pg_scope as agg2_scope;
#[cfg(feature = "host-pg")]
pub use pg_scope_keymap as agg2_scope_keymap;
#[cfg(feature = "host-pg")]
pub use pg_shells as agg2_shells;
#[cfg(feature = "host-pg")]
pub use plan_rewrites as plan_rewrites_ffi;
#[cfg(feature = "host-pg")]
pub use plan_tail_ops as plan_tail_ops_ffi;
#[cfg(feature = "host-pg")]
pub use qual as s1_qual;
#[cfg(feature = "host-pg")]
pub use qual_jsonb as s1_qual_jsonb;
pub use rules as rules_ffi;
pub use star_lazy as star_lazy_ffi;
pub use star_leaves as star_leaves_ffi;
pub use star_plan_core as s1_star_plan;
#[cfg(feature = "host-pg")]
pub use star_run as s1_star_run;
#[cfg(feature = "host-pg")]
pub use time_bounds as time_bounds_ffi;
