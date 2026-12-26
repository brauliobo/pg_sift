#![forbid(unsafe_code)]

//! Pure-Rust scope declaration parser, leg canonicalizer, instruction-fit cost
//! model, structural matcher, summary cube compiler, and top-level scope plan
//! selector (`sift-scope-plan`).
//!
//! Mirrors `src/col/scope/{parse,legs,keys,memo}.*` and `src/agg/scope/*`.

pub mod agg2_keys;
pub mod cube_match;
pub mod decl;
pub mod dim_core;
pub mod join_graph;
pub mod legs;
pub mod lookup_core;
pub mod map_each_core;
pub mod match_core;
pub mod matcher;
pub mod memo_selection;
pub mod plan;
pub mod plan_core;
pub mod route_plan;
pub mod scan_core;
pub mod scan_routing;
pub mod scope_drivers;
pub mod spec;
pub mod union_probe_core;
pub mod window_core;

pub use cube_match::*;
pub use decl::*;
pub use legs::*;
pub use matcher::*;
pub use memo_selection::*;
pub use plan::*;
pub use spec::*;

pub use scan_routing as r3_runtime;
