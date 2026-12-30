//! Pure-Rust C-ABI value structs for Format 2 scope cube I/O streams (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftScopeSpan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeSpanC {
    pub all: bool,
    pub hi_open: bool,
    pub lo: i64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftScopeTopKBlock`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKBlockC {
    pub raw_off: u32,
    pub stored_off: u32,
}

/// C-ABI mirror of `SiftScopeTopKBlock64`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKBlock64C {
    pub raw_off: u64,
    pub stored_off: u64,
}

/// C-ABI mirror of `SiftScopeCubeHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeCubeHeaderC {
    pub flags: u16,
    pub nleaf_aggs: u16,
    pub ndims: u16,
    pub nrollups: u16,
    pub raw_len: u32,
    pub comp_len: u32,
    pub row_count: u64,
}

/// C-ABI mirror of `SiftScopeDayBlockEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDayBlockEntryC {
    pub key_ord: u32,
    pub month_id: i32,
    pub day_mask: u32,
    pub len: u32,
    pub off: u64,
    pub raw_len: u32,
    pub flags: u8,
    pub pad: [u8; 3],
}

/// C-ABI mirror of `EmKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct EmKeyC {
    pub entity_id: i64,
    pub part_id: u64,
    pub month_id: i32,
    pub is_excl: u8,
    pub pad: [u8; 3],
}

/// C-ABI mirror of `SiftEmDayMaskHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEmDayMaskHdrC {
    pub day_mask: u32,
    pub full_meas_mask: u32,
    pub part_meas_mask: u32,
    pub skip_mask: u32,
}

/// C-ABI mirror of `SiftScopeEntityMonthHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeEntityMonthHeaderC {
    pub magic: u32,
    pub nentries: u32,
    pub nfences: u32,
    pub npart_ids: u32,
    pub fences_off: u64,
    pub entries_off: u64,
    pub cubes_off: u64,
}

/// C-ABI mirror of `SiftScopeEntityMonthEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeEntityMonthEntryC {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub pad: [u8; 2],
    pub part_slot: u32,
}

/// C-ABI mirror of `SiftPairBlockV2`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPairBlockV2C {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftParShardFooter` (296 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftParShardFooterC {
    pub magic: u32,
    pub flags: u32,
    pub nkeys: u32,
    pub nnodes: u32,
    pub nyears: u32,
    pub ndays: u32,
    pub nexcl_keys: u32,
    pub nexcl_years: u32,
    pub nexcl_months: u32,
    pub nexcl_dbs: u32,
    pub l1_off: u64,
    pub l1_len: u64,
    pub l1_desc_off: u64,
    pub l1_desc_len: u64,
    pub l1_hi_off: u64,
    pub l1_hi_len: u64,
    pub topk_off: u64,
    pub topk_len: u64,
    pub mm_off: u64,
    pub mm_len: u64,
    pub l2_off: u64,
    pub l2_len: u64,
    pub root_off: u64,
    pub root_len: u64,
    pub year_off: u64,
    pub year_len: u64,
    pub year_desc_off: u64,
    pub year_desc_len: u64,
    pub day_off: u64,
    pub day_len: u64,
    pub day_desc_off: u64,
    pub day_desc_len: u64,
    pub excl_off: u64,
    pub excl_len: u64,
    pub excl_key_off: u64,
    pub excl_key_len: u64,
    pub excl_year_off: u64,
    pub excl_year_len: u64,
    pub excl_month_off: u64,
    pub excl_month_len: u64,
    pub excl_db_off: u64,
    pub excl_db_len: u64,
}
