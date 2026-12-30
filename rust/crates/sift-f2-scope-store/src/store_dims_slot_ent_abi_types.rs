//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DimColMetaFfi {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub parent_kind: u8,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub is_present: bool,
    pub is_map_key: bool,
    pub has_path: bool,
    pub is_jkey: bool,
    pub is_key_order: bool,
    pub kept: bool,
    pub plain_leaf: bool,
    pub inexact: bool,
    pub present: bool,
    pub absent: bool,
    pub pad0: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bDecodeSelPlanC {
    pub project_need: u32,
    pub want_filter: bool,
    pub batch: bool,
    pub reuse: bool,
    pub member_first: bool,
    pub dset_p1: u8,
    pub pad: [u8; 3],
}
