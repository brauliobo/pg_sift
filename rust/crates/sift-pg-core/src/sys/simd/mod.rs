pub mod agg_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod agg_kern_avx512;
mod agg_kern_scalar;
pub mod cfilt_kern;
