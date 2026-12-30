//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
pub struct F2bScopeRefIdC {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bCfgColMetaC {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub has_path: bool,
    pub kept: bool,
    pub is_key_order: bool,
    pub pad: [u8; 2],
}
