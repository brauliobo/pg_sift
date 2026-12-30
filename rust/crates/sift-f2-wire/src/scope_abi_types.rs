//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeSpan {
    pub all: bool,
    pub hi_open: bool,
    pub pad: [u8; 6],
    pub lo: i64,
    pub hi: i64,
}

/// Exact C ABI mirror of `SiftPreaggDecl` (632 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CPreaggDecl {
    pub _pad0: [u8; 308],
    pub nbuckets: i32,
    pub bleaf: [i32; 16],
    pub bcut: [[f64; 2]; 16],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeRoutePart {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub phys_first: u32,
    pub ngranules: u32,
    pub wanted: bool,
    pub pad: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLayoutDim {
    pub col: i32,
    pub path: i32,
    pub kind: u8,
    pub nflags: u8,
    pub flags: [[u8; 64]; 3],
}

/// C ABI mirror of `FuseHdr` (104 bytes header before flexible `scope[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFuseHdr {
    pub nscopes: i32,
    pub nranges: i32,
    pub max_participants: i32,
    pub nparticipants: i32,
    pub mem_budget: u64,
    pub lens_off: usize,
    pub phase3: [u8; 56],
    pub phase3_ready: bool,
    pub _pad0: [u8; 3],
    pub merge_nparts: u32,
    pub merge_parts_dp: u64,
}
