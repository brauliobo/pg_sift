//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope` (`#![forbid(unsafe_code)]`).

pub const SCOPE_FCLAUSE_DIST_DIM: i32 = 1024;

pub const SCOPE_FCLAUSE_DIM_TAG_MASK: i32 = 0xE000;

pub const SDFLT_IN_SET: u8 = 7;

pub const SCOPE_COL_HEAP: i32 = -4;

pub const SIFT_SCOPE_DIM_JOIN_MAX_KEYS: usize = 4096;

pub const SIFT_SCOPE_KEY_REL_MAX_KEYS: usize = 65536;

pub const SIFT_SCOPE_DIM_EXT_MAX_KEYS: usize = 4096;

/// C-ABI mirror of `SiftScopeListCubeHdr` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScopeListCubeHdr {
    pub magic: u32,
    pub version: u16,
    pub ngroups: u16,
    pub nkeys: u32,
    pub nstrings: u32,
    pub flags: u32,
    pub pad: u32,
    pub groups_off: u64,
    pub dict_off: u64,
    pub dict_bytes: u64,
    pub key_dir_off: u64,
    pub payload_off: u64,
}

/// C-ABI mirror of `SiftScopeListCubeKeyEntry` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScopeListCubeKeyEntry {
    pub scope_key: i64,
    pub off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub ncells: u32,
    pub flags: u32,
}
