//! C-ABI SIMD kernel tables backed by `sift-simd`.

pub mod agg_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx512;
mod agg_kern_scalar;
pub mod cfilt_kern;
pub mod codec_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod codec_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod codec_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod codec_kern_neon;
pub mod col_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod col_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod col_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod col_kern_neon;
pub mod shred_kern;
