//! C-ABI FFI SIMD kernel tables backed by `sift-simd`, replacing all remaining
//! C SIMD files (`bm25/kernels`, `col/codec`, `col/shred`, `col/granule/cfilt`,
//! `col/f1/kern`, `agg/kern`).

pub use sift_pg_core::sys::simd::codec_kern;

pub use sift_pg_core::sys::simd::cfilt_kern;
pub use sift_pg_core::sys::simd::col_kern;
pub use sift_pg_core::sys::simd::shred_kern;

pub use sift_pg_core::sys::simd::agg_kern;
