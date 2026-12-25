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

pub mod codec_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) mod codec_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) mod codec_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub(crate) mod codec_kern_neon;

pub mod cfilt_kern;
pub mod col_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod col_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod col_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod col_kern_neon;
pub mod shred_kern;

pub mod agg_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx512;
mod agg_kern_scalar;
