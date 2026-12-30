//! Pure-Rust C-ABI value structs for Format 2 scope cube wire structures (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `ScopeRootV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeRootV3C {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub owner_gen: u64,
    pub epoch: u64,
    pub live_granules: u64,
    pub directory_off: u64,
    pub npartitions: u64,
    pub nstreams: u64,
    pub crc32c: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftScopeL1Node` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL1NodeC {
    pub node_id: u32,
    pub key_ordinal: u32,
    pub nrefs: u16,
    pub nmonths: u16,
    pub flags: u32,
    pub member_lo: i64,
    pub member_hi: i64,
    pub time_min: i64,
    pub time_max: i64,
    pub row_count: u64,
    pub ref_off: u32,
    pub ref_len: u32,
    pub bloom_off: u32,
    pub bloom_len: u32,
    pub all_cube_off: u32,
    pub all_cube_len: u32,
    pub month_dir_off: u32,
    pub member_count: u32,
    pub day_off: u32,
    pub day_len: u32,
    pub excl_off: u32,
    pub excl_len: u32,
}

/// C-ABI mirror of `SiftScopeDimDesc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDimDescC {
    pub leaf: i16,
    pub kind: u8,
    pub nflag_codes: u8,
    pub wide_dict: u32,
    pub flag_codes: [u32; 3],
    pub pad2: u32,
}

/// C-ABI mirror of `SiftScopeL0SliceEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL0SliceEntryC {
    pub global_granule_idx: u32,
    pub row_count: u32,
    pub cube_off: u32,
    pub cube_len: u32,
    pub time_min: i64,
    pub time_max: i64,
}

/// C-ABI mirror of `SiftScopeMetaHeader` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMetaHeaderC {
    pub magic: u32,
    pub version: u16,
    pub scope_ord: u8,
    pub njournals: u8,
    pub flags: u32,
    pub member_leaf: i16,
    pub time_leaf: i16,
    pub nkeys: u32,
    pub nl1_nodes: u32,
    pub nl0_slices: u32,
    pub nparts: u32,
    pub total_granules: u64,
    pub max_part_gen: u64,
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub stamps: [[u8; 24]; 3],
    pub reserved: [u64; 2],
    pub dset_filter_meas_p1: u16,
    pub topk: u16,
    pub reserved_tail: u32,
}

/// C-ABI mirror of `SiftScopeOptStreamFooter`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeOptStreamFooterC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nframes: u32,
    pub nrestarts: u32,
    pub restarts_off: u64,
    pub lengths_off: u64,
}
