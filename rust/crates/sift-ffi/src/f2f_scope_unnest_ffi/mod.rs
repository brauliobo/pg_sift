//! Live C-ABI FFI cutover for `src/col/f2/agg/{scope,two_scope,unnest}/*`.
//!
//! All algorithmic execution runs in safe Rust (`sift-f2-agg` + `sift-f2-cube`), with thin
//! PostgreSQL host bridges in `src/col/f2/agg/{scope,two_scope,unnest}/pg_bridge.c` so zero
//! PostgreSQL `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod cte_left_ffi;
pub mod scope_core;
pub mod scope_ext;
pub mod scope_plan_ffi;
pub mod scope_spec_pack_ffi;
pub mod two_scope;
pub mod unnest_core;
pub mod unnest_two_stream;
