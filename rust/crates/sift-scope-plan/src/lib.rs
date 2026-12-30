#![forbid(unsafe_code)]

//! Pure-Rust scope declaration parser, leg canonicalizer, instruction-fit cost
//! model, structural matcher, summary cube compiler, and top-level scope plan
//! selector (`sift-scope-plan`).
//!
//! Mirrors `src/col/scope/{parse,legs,keys,memo}.*` and `src/agg/scope/*`.

pub mod abi_scope_abi_types;
pub mod agg2_keys;
pub mod cost_scope_abi_types;
pub mod cube_match;
pub mod decl;
pub mod dim;
pub mod join_graph;
pub mod legs;
pub mod lookup;
pub mod map_each;
pub mod match_core;
pub mod matcher;
pub mod memo_selection;
pub mod or_keys;
pub mod plan;
pub mod plan_core;
pub mod predicate_map;
pub mod route_plan;
pub mod scan;
pub mod scan_routing;
pub mod scope_drivers;
pub mod scope_scan_shell_wire_types;
pub mod spec;
pub mod union_probe;
pub mod window;

pub use decl::*;
pub use legs::*;
pub use memo_selection::*;
pub use plan::*;
pub use spec::*;
