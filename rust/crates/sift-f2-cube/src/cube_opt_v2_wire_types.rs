//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// Exact 32-byte C-ABI mirror of `SiftScopeOptStreamFooter` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct COptStreamFooter {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nframes: u32,
    pub nrestarts: u32,
    pub restarts_off: u64,
    pub lengths_off: u64,
}

/// Exact 72-byte C-ABI mirror of `SiftScopeOptDirHdr` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct COptDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub dset: COptStreamFooter,
    pub group: COptStreamFooter,
}
