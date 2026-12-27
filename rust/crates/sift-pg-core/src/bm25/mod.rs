#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) mod avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) mod avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub(crate) mod neon;
pub(crate) mod scalar;
pub mod simd;
pub(crate) mod tails;
