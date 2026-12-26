//! Scope unnest execution and parallel stream FFI (`f2::scope::unnest`).

pub mod arms;
pub mod core;
pub mod dict_map;
pub mod emit;
pub mod par;
pub mod par_gen;
pub mod run;
pub mod two_outer;
pub mod two_par;
pub mod two_par_fold;
pub mod two_par_stage;
pub mod two_plan;
pub mod two_stream;
pub mod two_stream_cb;
pub mod two_stream_core;
pub mod where_eval;
