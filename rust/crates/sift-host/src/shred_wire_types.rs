//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-core` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftLikeVerdict` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftLikeVerdict {
    No = 0,
    Yes = 1,
    Maybe = 2,
}

/// C-ABI mirror of `SiftLikeShape` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftLikeShape {
    Other = 0,
    Contains = 1,
    Prefix = 2,
    Suffix = 3,
    Equal = 4,
}
