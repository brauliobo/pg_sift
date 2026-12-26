#![forbid(unsafe_code)]

//! PostgreSQL-version-independent analytical planner intermediate
//! representation (`sift-plan-ir`).
//!
//! All IDs are dense `u32` indices into contiguous arenas inside [`QueryIr`],
//! paired with opaque [`PgNodeId`] handles resolved by the thin C host emitter.

pub mod agg2_time_bounds;
pub mod cte_barrier_driver;
pub mod cte_body_driver;
pub mod cte_body_helpers;
pub mod cte_fold_driver;
pub mod cte_hoist;
pub mod cte_hoist_driver;
pub mod cte_hoist_fences;
pub mod cte_join_order_driver;
pub mod cte_join_pin_driver;
pub mod cte_policy_driver;
pub mod cte_projection_driver;
pub mod cte_projection_prune;
pub mod cte_props_driver;
pub mod cte_props_series;
pub mod cte_read_eval;
pub mod cte_read_eval_driver;
pub mod cte_read_eval_quiet;
pub mod cte_scan_driver;
pub mod cte_scope_driver;
pub mod cte_window_driver;
pub mod decision;
pub mod expr;
pub mod flat_rewrite;
pub mod flat_rewrite_driver;
pub mod gsets_driver;
pub mod gsets_prune;
pub mod ir;
pub mod pg_ast;
pub mod plan_bounds;
pub mod qual;
pub mod rawkey;
pub mod refusal;
pub mod scan_quals;
pub mod shape;
pub mod store_caps;
pub mod types;
pub mod union_collapse;
pub mod union_collapse_driver;

pub use decision::*;
pub use expr::*;
pub use ir::*;
pub use plan_bounds::*;
pub use qual::*;
pub use refusal::*;
pub use shape::*;
pub use store_caps::*;
pub use types::*;

pub use scan_quals as r3_qual;
