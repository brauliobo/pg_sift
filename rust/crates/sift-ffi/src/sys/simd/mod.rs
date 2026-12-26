//! C-ABI FFI SIMD kernel tables backed by `sift-simd`, replacing all remaining
//! C SIMD files (`bm25/kernels`, `col/codec`, `col/shred`, `col/granule/cfilt`,
//! `col/f1/kern`, `agg/kern`).

pub mod bm25_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod bm25_kern_neon;

pub use sift_pg_core::sys::simd::codec_kern;

pub use sift_pg_core::sys::simd::cfilt_kern;
pub use sift_pg_core::sys::simd::col_kern;
pub use sift_pg_core::sys::simd::shred_kern;

pub use sift_pg_core::sys::simd::agg_kern;
