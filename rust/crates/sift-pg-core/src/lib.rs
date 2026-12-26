//! `sift-pg-core`: the server-side leaves shared by the access methods and the aggregate engine,
//! layered on [`sift_pg_base`]. Nothing here depends on a domain module.

pub use sift_pg_base::{abi, c_host, ffi_catch_or, ffi_guard, guard, pg, try_status};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod bm25_neon;
mod bm25_scalar;
pub mod bm25_simd;
mod bm25_tails;
pub mod codec;
pub mod codec_policy;
pub mod kll;
pub mod kll_wire;
pub mod shred;
pub mod shred_dec;
pub mod shred_simd;
pub mod sketches;
pub mod sys;

/// Returns a non-Ok `SiftStatus` from the enclosing function.
#[macro_export]
macro_rules! st_try {
    ($st:expr) => {{
        let st: ::sift_abi::SiftStatus = $st;
        if !st.is_ok() {
            return st;
        }
    }};
}
