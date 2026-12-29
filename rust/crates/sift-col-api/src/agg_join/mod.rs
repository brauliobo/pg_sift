//! Safe Rust planner & join-analysis engines for `src/agg/join/`.
//!
//! All modules here are `#![forbid(unsafe_code)]` and interact with PostgreSQL AST/Path
//! structures exclusively through the [`host::JoinHost`] callback trait.

pub mod common;
pub mod cut_param;
pub mod dim_guard;
pub mod dim_guard_tree;
pub mod empty_reads;
pub mod host;
pub mod host_ops;
pub mod join_path;
pub mod pairs;
pub mod period;
pub mod raise_order;
pub mod raise_order_cut;
mod rel_set;
pub mod rels;
pub mod seed;
pub mod td_order;
