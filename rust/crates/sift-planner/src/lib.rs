#![forbid(unsafe_code)]

//! Pure decisions of the analytical planner, without PostgreSQL calls.

pub mod abi_ir;
pub mod agg2;
pub mod analytical_plan;
pub mod cte_grouping_sets;
pub mod distinct_du64g;
pub mod distinct_tiered;
pub mod distinct_u64;
pub mod exists_rel_plan;
pub mod fallible_sort;
pub mod fuse;
pub mod fusion_safety;
pub mod hybrid_scan;
pub mod join;
pub mod plan_rewrites;
pub mod plan_tail;
pub mod rewrite_rules;
pub mod runtime_layout;
pub mod sort_layout;
pub mod star_intersect;
pub mod star_run_plan;
pub mod tourn_sched;
pub mod unnest_exec;

pub use cte_grouping_sets::*;
pub use fuse::*;
pub use rewrite_rules::*;
