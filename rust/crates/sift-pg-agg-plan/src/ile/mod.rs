//! Agg-Exec inline/lateral/exists (`inset`, `sip`, `lat`, `exists_plan`, `call_raises`,
//! `safety`, `jsonb`) Rust orchestration backed by thin `SIFT_HOST_TRY`-guarded
//! PostgreSQL leaf primitives in `src/host_pg/agg_exec_pg_host.c`.

pub mod bounds;
pub mod bounds_exists;
pub mod call_raises;
pub mod call_raises_ops;
pub mod common;
pub mod dim_keys;
pub mod exists_plan;
pub mod exists_rel;
pub mod exists_split;
pub mod host_spec;
pub mod inset_host;
pub mod jsonb;
pub mod jsonb_exact;
pub mod keys_src;
pub mod lat_keys;
pub mod lat_memo;
pub mod lat_plan;
pub mod lat_plan_host;
mod leaf;
mod native;
pub mod periodic_text;
pub mod pg_leaf;
pub mod root_pg_cb;
pub mod safety;
pub mod safety_host;
pub mod safety_pred;
pub mod sip;
pub mod sip_plan;
pub mod unique_key;
pub mod util;

/// Standard C-ABI entrypoint wrapper for `ile` symbols called directly from C.
///
/// Guarantees zero `Drop` locals live across `sift_pg_raise_status` and zero Rust
/// panics unwind across `extern "C"`.
#[macro_export]
macro_rules! ile_pg_entry {
    ($default:expr, $body:block) => {{
        let mut _ile_out = $default;
        let _ile_cb = |_ile_eb| {
            $crate::ffi_guard!(_ile_eb, {
                _ile_out = (|| -> ::core::result::Result<_, ::sift_host::SiftError> { $body })()?;
                Ok(())
            })
        };
        // SAFETY: `_ile_out` is `Copy` (no `Drop`); all Rust `Drop` locals live
        // inside `_ile_cb` and drop before `pg_rs_call` can diverge into PG.
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(::core::ptr::null_mut(), _ile_cb);
        }
        _ile_out
    }};
}
