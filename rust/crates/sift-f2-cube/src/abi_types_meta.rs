//! Pure-Rust C-ABI value structs for Format 2 scope cube section metadata (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftScopeTrailer`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTrailerC {
    pub magic: u32,
    pub nsec: u32,
    pub dir_off: u64,
}

/// C-ABI mirror of `SiftScopeDimsMetaHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDimsMetaHdrC {
    pub ndims: u16,
    pub nrollups: u16,
    pub pad: u32,
}

/// C-ABI mirror of `SiftScopeGranRange`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGranRangeC {
    pub lo: u32,
    pub hi: u32,
}

/// C-ABI mirror of `SiftScopeRowHit`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeRowHitC {
    pub member: i64,
    pub granule: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMemberRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberRunC {
    pub start: u16,
    pub len: u16,
    pub excl: u16,
    pub uid: u16,
}

/// C-ABI mirror of `SiftMembership`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMembershipC {
    pub hi: u16,
    pub lo: u16,
    pub run: u16,
}

/// C-ABI mirror of `SiftMpostRec` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostRecC {
    pub part_id: u64,
    pub member: i64,
    pub gidx: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMpostCoarse` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostCoarseC {
    pub part_id: u64,
    pub member_lo: i64,
    pub member_hi: i64,
}

/// C-ABI mirror of `SiftMpostSpan` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMpostSpanC {
    pub global_base: u32,
    pub local_base: u32,
    pub ngranules: u32,
}

/// C-ABI mirror of `SiftMemberPostHdr` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostHdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nparts: u32,
    pub reserved: u32,
    pub parts_off: u64,
    pub blocks_off: u64,
    pub data_off: u64,
}

/// C-ABI mirror of `SiftMemberPostPart` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostPartC {
    pub part_id: u64,
    pub part_gen_hash: u64,
    pub member_lo: i64,
    pub member_hi: i64,
    pub base_granule: u32,
    pub ngranules: u32,
    pub block_first: u32,
    pub block_count: u32,
    pub nmembers: u32,
    pub flags: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftMemberPostBlock` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemberPostBlockC {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}
