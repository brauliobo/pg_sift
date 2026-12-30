//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftF2Codecs` in `src/core/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Codecs {
    pub constant: u64,
    pub delta: u64,
    pub packed: u64,
    pub inlined: u64,
    pub coded: u64,
}

/// C-ABI mirror of `SiftF2Census` in `src/core/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Census {
    pub parts: u64,
    pub granules: u64,
    pub codecs: SiftF2Codecs,
}

/// C-ABI mirror of `SiftF2Choices` in `src/core/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2Choices {
    pub key_order: bool,
    pub paths: bool,
    pub scope: bool,
}
