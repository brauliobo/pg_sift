#![forbid(unsafe_code)]

//! Zero-PG-header analytical cost and cardinality engine (`sift-cost`).
//!
//! Mirrors `src/agg/cost/*`, `src/agg/star/cost.*`, `src/agg/hybrid/{hybrid,sel}.*`,
//! and `src/agg/plan/part_price.c`.

pub mod analytical_cost;
pub mod card_est;
pub mod card_est_test;
pub mod card_stats;
pub mod dim_guard;
pub mod granule_sel;
pub mod hybrid_cost;
pub mod join_plan;
pub mod join_push;
pub mod model;
pub mod plan_cost;
pub mod plan_tail;
pub mod price;
pub mod range_join;
pub mod skew;
pub mod star_cost;
pub mod star_dim_cost;
pub mod star_lazy;
pub mod star_leaves;
pub mod star_plan;
pub mod tdigest_codec;

pub use analytical_cost::*;
pub use card_est::*;
pub use card_stats::*;
pub use granule_sel::*;
pub use hybrid_cost::*;
pub use model::*;
pub use price::*;
pub use range_join::*;
pub use skew::*;
pub use star_cost::*;

pub use plan_cost as r3_plan_cost;
