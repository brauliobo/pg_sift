//! Pure-Rust C-ABI value structs for Format 2 pre-aggregate host metadata (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreScopeDecl {
    pub _pad0: u64,
    pub member_leaf: i32,
    pub time_leaf: i32,
}

/// Inline mirror of `SiftDerivedPayloadRange`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedPayloadRange {
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
}

/// C-ABI mirror of `SiftConnStamp` in `src/col/api/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftDerivedLinkEntry` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedLinkEntry {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftDerivedLinkHeader` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedLinkHeader {
    pub base_relnumber: u32,
    pub base_spc_oid: u32,
    pub base_schema_hash: u32,
    pub spec_hash: u32,
    pub derived_state: u8,
    pub link_mode: u8,
    pub global_derived_bytes: [u8; 6],
    pub synced_base_manifest_version: u64,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
}

/// C-ABI mirror of `SiftDerivedResumeCursor` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedResumeCursor {
    pub src_gen: u64,
    pub granule: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftVmClearRange` in `src/table/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}

/// C-ABI mirror of `SiftDerivedEpoch` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedEpoch {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub ndead: u64,
    pub part_id: u32,
    pub settled: u32,
}

/// C-ABI mirror of `SiftDerivedWatermark` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedWatermark {
    pub part_gen: u64,
    pub head: u32,
    pub count: u32,
}

/// C-ABI mirror of `SiftDerivedGranDeps` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedGranDeps {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub n_fks: u32,
    pub n_maps: u32,
}

/// C-ABI mirror of `SiftDerivedListHdr` (168 bytes, 8-byte aligned).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub pad_mid: [u8; 116],
    pub lk_attr_attnum: i16,
    pub lk_key_attnum: [i16; 2],
    pub pad_tail: [u8; 38],
}

/// C-ABI mirror of `SiftDerivedListRefSpan` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedListRefSpan {
    pub off: u32,
    pub len: u32,
}

/// C-ABI mirror of `SiftLookupDepsHdr` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub directory_off: u32,
    pub spec: u64,
    pub data_bytes: u64,
}

/// C-ABI mirror of `SiftLookupDepsSlot` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
}

/// C-ABI mirror of `SiftPlanBudget` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlanBudget {
    pub cap: u64,
    pub spent: u64,
    pub exhausted: bool,
}

/// C-ABI mirror of `SiftPreaggSketchRef` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

/// C-ABI mirror of `SiftPreaggGranNulls` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggGranNulls {
    pub n: u16,
    pub pat: [u16; 3],
}

/// C-ABI mirror of `SiftPreaggSecHdr` in `src/col/f2/preagg/v2.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
}
