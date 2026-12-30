//! Pure-Rust C-ABI value structs for cardinality estimation (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCardJoint`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub pad: u32,
    pub ndv_est: f64,
}

/// C-ABI mirror of `SiftCardMcv` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardMcv {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftCardPartition`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftCardScopeRoot`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardScopeRoot {
    pub key: i64,
    pub nrows: u64,
}

/// C-ABI mirror of `SiftCardZone` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftSampleGranule`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftSampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}
