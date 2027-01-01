//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Default, Debug)]
#[repr(C)]
pub struct CScopeStampImage {
    pub raw: [u8; 24],
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeLeafShape {
    pub nrows: u64,
    pub nnull: u64,
    pub nzones: u64,
    pub nrise: u64,
}

/// C ABI mirror of `SiftF2ScopeRefreshes` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeRefreshes {
    pub full: i32,
    pub parts: i32,
    pub dirty: i32,
    pub combined: i32,
    pub prebuilt_flipped: i32,
    pub prebuilt_patched: i32,
    pub prebuilt_rebuilt: i32,
    pub par_built: i32,
    pub par_workers: i32,
    pub fused: i32,
    pub fused_declined: i32,
    pub fused_sources: i32,
    pub reread_granules: i64,
    pub merge_peak_bytes: i64,
}

/// C ABI mirror of `SiftDerivedLinkEntry` (32 bytes).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct SiftDerivedLinkEntry {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub link_flags: u32,
}

/// C ABI mirror of `SiftF2ScopeRun` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CF2ScopeRun {
    pub workers: i32,
    pub concurrent: bool,
    pub sort_resident: bool,
    pub maintenance: bool,
    pub _pad: u8,
}

/// C ABI mirror of `SiftScopeLeafStats` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeLeafStats {
    pub shape: CScopeLeafShape,
    pub prev: i64,
    pub min: i64,
    pub max: i64,
    pub dimension: bool,
    pub shape_needed: bool,
    pub range: bool,
    pub started: bool,
    pub inexact: bool,
    pub present: bool,
    pub absent: bool,
    pub _pad: u8,
}

/// C ABI mirror of `SiftHandoffLen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CHandoffLen {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}
