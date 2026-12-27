#![no_std]

//! Pure-Rust SIMD kernel suite and runtime CPU feature dispatch for Sift.
//!
//! Under `-C target-cpu=x86-64` (x86_64) / `-C target-cpu=generic` (aarch64),
//! baseline functions emit zero POPCNT/BMI/AVX2/AVX-512 instructions and never
//! link libgcc's `__popcountdi2` or `__cpu_indicator_init`.
//!
//! All `#[target_feature]` vector kernels are non-generic `#[inline(never)]`
//! functions named `*_avx2`, `*_avx512`, or `*_neon`, and avoid FMA intrinsics
//! (`-ffp-contract=off` float determinism).

#[macro_use]
mod dispatch;
#[cfg(all(
    not(feature = "simd-none"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod blocks;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod vec_neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod vec_x86;
mod words;

pub mod agg;
pub mod bits;
pub mod bm25;
pub mod codec;
pub mod cpu;
pub mod hll;

pub use cpu::{CpuState, SimdMode, cpu_state, detect_cpu, init_auto, rebind, rebind_mode};

/// Baseline-safe 64-bit population count.
///
/// With `-C target-cpu=x86-64`, `u64::count_ones()` lowers to inline SWAR
/// instructions (zero `popcnt`, zero `__popcountdi2`).
#[inline]
pub const fn popcount_u64(x: u64) -> u32 {
    x.count_ones()
}

/// Sums set bits across a slice of 64-bit words using baseline SWAR popcount.
#[inline]
pub fn popcount_slice(words: &[u64]) -> u64 {
    let mut total = 0u64;
    for &w in words {
        total += popcount_u64(w) as u64;
    }
    total
}
