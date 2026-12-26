//! Scope query execution, planning, and two-scope FFI (`f2::scope::exec`).

pub mod core;
pub mod cte_left;
pub mod dimension_filter;
pub mod dimensions;
pub mod lookup_dist;
pub mod lookup_exec;
pub mod lookup_prep;
pub mod map_dim;
pub mod map_each;
pub mod merge;
pub mod plan;
pub mod read;
pub mod run;
pub mod spec_pack;
pub mod two_scope;
