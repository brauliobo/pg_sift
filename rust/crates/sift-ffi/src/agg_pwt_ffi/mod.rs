//! Parallel, Window, and Top-N execution & planner orchestration (`agg_pwt_ffi`).
//!
//! Replaces all 13 `src/host_pg/agg_exec_{par,win,topn}_*.c` files (`10,969` C LOC),
//! backed only by thin `SIFT_HOST_TRY` PG C-API leaf primitives in
//! `src/host_pg/agg_exec_pg_pwt.c`.

#![allow(missing_debug_implementations)]

pub mod abi;
pub mod abi_par;
pub mod abi_wt;
pub mod inline_helpers;
pub mod par_dist;
pub mod par_exec;
pub mod par_exec_strat;
pub mod par_fold;
pub mod par_fold_merge;
pub mod par_node;
pub mod par_node_exec;
pub mod par_path;
pub mod par_path_add;
pub mod par_pin;
pub mod par_pin_run;
pub mod par_radix;
pub mod par_radix_io;
pub mod par_scope;
pub mod par_threads_run;
pub mod par_units;
pub mod par_win_run;
pub mod pg_leaves;
pub mod pg_sys;
pub mod r3_direct;
pub mod sift_externs;
pub mod topn_batch;
pub mod topn_node;
pub mod topn_node_exec;
pub mod topn_plan;
pub mod topn_plan_cost;
pub mod topn_row_batch;
pub mod two_cost;
pub mod two_labels;
pub mod win_func;
pub mod win_node;
pub mod win_plan;
pub mod win_plan_node;
pub mod win_regroup_run;
pub mod win_spill_run;
pub mod winx_glue;
