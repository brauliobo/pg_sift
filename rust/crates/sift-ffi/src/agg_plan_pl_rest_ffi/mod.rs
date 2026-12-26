//! Wave-32 Slice 6: Rust planner orchestration, AST/query rewrites, path
//! building, and Top-N rows planning replacing the 15 `src/host_pg/agg_plan_pl_*.c`
//! files, backed by a single thin PG C-API leaf (`src/host_pg/agg_plan_pg_pl_rest.c`).

#![cfg(feature = "host-pg")]

pub mod abi;
pub mod ast_helpers;
pub mod flat_rewrite;
pub mod host;
pub mod host_ap;
pub mod ir_host;
pub mod part;
pub mod part_sig;
pub mod path_build;
pub mod pg_hooks_tail;
pub mod pg_ops;
pub mod pk_strip;
pub mod plan_compile;
pub mod plan_core;
pub mod plan_paths;
pub mod pt_bridge;
pub mod qual_ext;
pub mod qual_filter;
pub mod rewrite;
pub mod tail_a;
pub mod tail_a_kp;
pub mod tail_b_c;
pub mod tail_c;
pub mod tail_d;
pub mod tail_d_sr;
pub mod tail_e;
pub mod tail_e_lu;
pub mod topn_cost;
pub mod topn_rows;
pub mod union_collapse;
pub mod union_emit;
