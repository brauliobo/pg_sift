//! Rust port of the 15 `agg_plan_unnest_*.c` planner and execution modules.
//!
//! All fallible PostgreSQL C-API calls go through `SIFT_HOST_TRY`-guarded leaf
//! primitives in `src/host_pg/agg_plan_pg_unnest.c`, returning `SiftStatus` ->
//! `Result<T, SiftError>`. Exported C entrypoints wrap their bodies in
//! `pg_call` / `pg_call_ret` (built on `pg_rs_call`) with zero live `Drop`
//! locals across any PG error rethrow.

pub mod abi;
pub mod cells;
pub mod cells_two;
pub mod cells_two_bind;
pub mod cells_two_dead;
pub mod cells_two_map;
pub mod cells_vqual;
pub mod exists;
pub mod exists_inits;
pub mod exists_lookup;
pub mod exists_plan;
pub mod host;
pub mod host_ap;
pub mod host_plan;
pub mod jsonb;
pub mod jsonb_seed;
pub mod late;
pub mod month_shift;
pub mod pairs;
pub mod pairs_emit;
pub mod path;
pub mod path_filter;
pub mod plan;
pub mod plan_cost;
pub mod recordset;
pub mod test_dim_exec;
pub mod test_dim_plan;
pub mod test_eval;
pub mod unnest_a;
pub mod unnest_a_quals;

use core::ptr;
use sift_host::SiftError;

use crate::ffi_guard;
use crate::r3_f2_pc_ffi::pg_rs_call;

/// Runs a fallible Rust body from an exported `extern "C"` entrypoint with
/// zero live `Drop` locals across any PG `ereport(ERROR)` rethrow.
#[inline]
pub(crate) fn pg_call<F>(f: F)
where
    F: FnOnce() -> Result<(), SiftError>,
{
    let body = |eb| ffi_guard!(eb, { f() });
    // SAFETY: `f` runs inside `ffi_guard!` and drops all Rust locals before
    // `pg_rs_call` invokes `sift_pg_raise_status` on any non-Ok status.
    unsafe {
        pg_rs_call(ptr::null_mut(), body);
    }
}

/// Runs a fallible Rust body returning a `Copy` (no-`Drop`) value from an
/// exported `extern "C"` entrypoint.
#[inline]
pub(crate) fn pg_call_ret<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    let mut out = default;
    let body = |eb| {
        ffi_guard!(eb, {
            out = f()?;
            Ok(())
        })
    };
    // SAFETY: `out` is `Copy` (no `Drop`); `f` drops all Rust locals before
    // `pg_rs_call` raises on any non-Ok status.
    unsafe {
        pg_rs_call(ptr::null_mut(), body);
    }
    out
}
