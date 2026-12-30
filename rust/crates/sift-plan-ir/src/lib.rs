#![forbid(unsafe_code)]

//! PostgreSQL-version-independent analytical planner intermediate
//! representation (`sift-plan-ir`).
//!
//! All IDs are dense `u32` indices into contiguous arenas inside [`QueryIr`],
//! paired with opaque [`PgNodeId`] handles resolved by the thin C host emitter.

pub mod agg2_time_bounds;
pub mod cte;
pub mod decision;
pub mod expr;
pub mod field_descriptors;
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
pub mod refusal_tracker;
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
