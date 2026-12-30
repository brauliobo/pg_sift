//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;

pub const SEC_SCOPE_COW_CHUNK: u16 = 1046;

pub const SEC_SCOPE_COW_EM: u16 = 1047;

pub const SIFT_SCOPE_EXTENT_BIT: u64 = 1u64 << 63;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeEmSpan {
    pub raw_off: u64,
    pub blob_off: u64,
    pub cube_base: u64,
    pub raw_len: u32,
    pub blob_len: u32,
    pub encoded_len: u32,
    pub entries: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopeEntityMonthEntry {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub pad: u16,
    pub part_slot: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeDeltaJournalHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub base_part_gen: u64,
    pub base_header_blk: u32,
    pub base_nbytes: u32,
    pub nkeys: u32,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc32c: u32,
    pub total_delta_bytes: u64,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeNewPart {
    pub part_gen: u64,
    pub ngranules: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeMemberKey {
    pub member: i64,
    pub key: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}
