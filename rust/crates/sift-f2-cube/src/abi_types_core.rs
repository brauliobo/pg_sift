//! Pure-Rust C-ABI value structs for Format 2 scope cube layout (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftScopeTail` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTailC {
    pub time: i64,
    pub row_ord: u32,
    pub pad0: u32,
}

/// C-ABI mirror of `ScopePartitionV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePartitionV3C {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

/// C-ABI mirror of `ScopeGenerationRunV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeGenerationRunV3C {
    pub local_base: u64,
    pub part_gen: u64,
    pub physical_first: u32,
    pub granule_count: u32,
}

/// C-ABI mirror of `ScopeStreamV3`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeStreamV3C {
    pub logical_off: u64,
    pub stored_off: u64,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub kind: u16,
    pub flags: u16,
}

/// C-ABI mirror of `ScopeKeyPartRouteHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeKeyPartRouteHdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub nkeys_routed: u32,
    pub entries_off: u64,
    pub payload_bytes: u64,
}

/// C-ABI mirror of `ScopeKeyPartEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeKeyPartEntryC {
    pub key_ord: u32,
    pub cube_len: u32,
    pub partition_id: u64,
    pub cube_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribHdrC {
    pub magic: u32,
    pub nentries: u32,
    pub dir_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribEntryC {
    pub key_ord: u32,
    pub cube_len: u32,
    pub part_id: u64,
    pub cube_off: u64,
}

/// C-ABI mirror of `SiftScopePartContribBlobHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribBlobHdrC {
    pub all_len: u32,
    pub nmonths: u32,
    pub months_len: u32,
    pub days_len: u32,
    pub excl_len: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftScopePartContribBounds`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopePartContribBoundsC {
    pub min_month: i32,
    pub max_month: i32,
    pub min_day: i32,
    pub max_day: i32,
    pub sub_blocks: u32,
    pub sub_span_bytes: u32,
}

/// C-ABI mirror of `SiftScopeZone`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeZoneC {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub has_min_max: bool,
    pub pad1: [u8; 3],
}

/// C-ABI mirror of `SiftEntHome`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftEntHomeC {
    pub entity_id: i64,
    pub home: i64,
}

/// C-ABI mirror of `SiftEntRoutePartRec`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftEntRoutePartRecC {
    pub entity_id: i64,
    pub home: i64,
    pub part_gen: u64,
}

/// C-ABI mirror of `SiftEntRouteHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntRouteHeaderC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentities: u32,
    pub noverflow: u32,
    pub nhome_keys: u32,
    pub nfences: u32,
    pub max_part_gen: u64,
}

/// C-ABI mirror of `SiftEntRoutePartsHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntRoutePartsHdrC {
    pub magic: u32,
    pub nparts: u32,
    pub nentries: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftEntRoutePartTriple`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct SiftEntRoutePartTripleC {
    pub entity_idx: u32,
    pub home_idx: u32,
    pub part_idx: u32,
}

/// C-ABI mirror of `SiftArrivalRange`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftArrivalRangeC {
    pub first: u32,
    pub final_ord: u32,
}

/// C-ABI mirror of `SiftScopeRingCand`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeRingCandC {
    pub leaf: i16,
    pub kind: u8,
    pub pad: [u8; 5],
    pub nrows: u64,
    pub nnull: u64,
}

/// C-ABI mirror of `SiftScopeMonthMapHeader`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthMapHeaderC {
    pub ngranules: u32,
    pub nmonths: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftScopeTopKDesc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKDescC {
    pub ntopk_rings: u8,
    pub nulls_last_mask: u8,
    pub extra_leaf: [i16; 3],
}

/// C-ABI mirror of `SiftScopeL2ExtraTopK`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeL2ExtraTopKC {
    pub extra_count: [u16; 3],
    pub extra_flags: u16,
}
