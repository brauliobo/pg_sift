//! `#[repr(C)]` values passed across the C boundary. None has implicit padding.

use core::ffi::c_char;

macro_rules! no_padding {
    ($ty:ty, $size:literal: $($field:ty),+) => {
        const _: () = assert!(size_of::<$ty>() == $size && $size == 0 $(+ size_of::<$field>())+);
    };
    ($ty:ty, $size:literal, align $align:literal: $($field:ty),+) => {
        const _: () = assert!(
            size_of::<$ty>() == $size
                && align_of::<$ty>() == $align
                && $size == 0 $(+ size_of::<$field>())+
        );
    };
}

/// C-ABI mirror of PostgreSQL `RelFileLocator`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CRelFileLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}
no_padding!(CRelFileLocator, 12: u32, u32, u32);

/// C-ABI mirror of PostgreSQL `ItemPointerData`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CItemPointerData {
    pub bi_hi: u16,
    pub bi_lo: u16,
    pub ip_posid: u16,
}
no_padding!(CItemPointerData, 6: u16, u16, u16);

impl CItemPointerData {
    pub const INVALID: Self = Self::new(u32::MAX, 0);

    #[inline]
    pub const fn new(block: u32, offset: u16) -> Self {
        Self { bi_hi: (block >> 16) as u16, bi_lo: block as u16, ip_posid: offset }
    }

    #[inline]
    pub const fn block(self) -> u32 {
        ((self.bi_hi as u32) << 16) | self.bi_lo as u32
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.ip_posid != 0
    }

    /// Block and offset as the 48-bit address `block << 16 | offset`.
    #[inline]
    pub const fn to_u64(self) -> u64 {
        ((self.block() as u64) << 16) | self.ip_posid as u64
    }

    #[inline]
    pub const fn from_u64(tid: u64) -> Self {
        Self::new((tid >> 16) as u32, tid as u16)
    }
}

/// C-ABI mirror of `StringInfoData`; `pad` is the C struct's tail padding.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStringInfoData {
    pub data: *mut c_char,
    pub len: i32,
    pub maxlen: i32,
    pub cursor: i32,
    pub pad: u32,
}
no_padding!(CStringInfoData, 24: *mut c_char, i32, i32, i32, u32);

impl CStringInfoData {
    pub const EMPTY: Self = Self { data: core::ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
}

impl Default for CStringInfoData {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// C-ABI mirror of `SiftExtent` (`core/extent.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftExtent {
    pub start: u32,
    pub nblocks: u32,
}
no_padding!(CSiftExtent, 8: u32, u32);

/// C-ABI mirror of `SiftConnStamp` (`col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}
no_padding!(CSiftConnStamp, 16: u64, u32, u32);

/// C-ABI mirror of `SiftByteRange` (`col/f2/part/format.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}
no_padding!(CByteRange, 16: u64, u32, u32);

/// C-ABI mirror of `SiftSectionRef` (`core/f1/page.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftSectionRef {
    pub off: u64,
    pub len: u64,
}
no_padding!(CSiftSectionRef, 16: u64, u64);

/// C-ABI mirror of `SiftRowVer` (`col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftRowVer {
    pub xmin: u32,
    pub cmin: u32,
}
no_padding!(CSiftRowVer, 8: u32, u32);

/// C-ABI mirror of `SiftTDigestCentroid` (`src/agg/osa/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CSiftTDigestCentroid {
    pub mean: f64,
    pub weight: f64,
}
no_padding!(CSiftTDigestCentroid, 16, align 8: f64, f64);

/// C-ABI mirror of `SiftCardZone` (`agg/cost/card_est.h`) and of the integer view of `SiftZone`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftCardZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}
no_padding!(CSiftCardZone, 24: i64, i64, u32, u32);

/// C-ABI mirror of `SiftTimeStride` (`col/granule/tstride.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftTimeStride {
    pub time_min: i64,
    pub time_max: i64,
}
no_padding!(CSiftTimeStride, 16: i64, i64);

/// C-ABI mirror of `SiftScopePair` (`col/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct CSiftScopePair {
    pub member: i64,
    pub key: i64,
}
no_padding!(CSiftScopePair, 16: i64, i64);

/// C-ABI mirror of `SiftTomb` (`core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftTomb {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
}
no_padding!(CSiftTomb, 32: u64, u32, u32, u64, u16, u16, u32);

/// C-ABI mirror of `SiftI128` (`agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftI128 {
    pub lo: u64,
    pub hi: i64,
}
no_padding!(CSiftI128, 16: u64, i64);

impl From<i128> for CSiftI128 {
    #[inline]
    fn from(v: i128) -> Self {
        Self { lo: v as u64, hi: (v >> 64) as i64 }
    }
}

impl From<CSiftI128> for i128 {
    #[inline]
    fn from(v: CSiftI128) -> Self {
        (i128::from(v.hi) << 64) | i128::from(v.lo)
    }
}

/// C-ABI mirror of `SiftInterval16` (`agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftInterval16 {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}
no_padding!(CSiftInterval16, 16, align 16: i64, i32, i32);

/// C-ABI mirror of `SiftGranuleDesc` (`col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftGranuleDesc {
    pub data_off: u64,
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub single_cmin: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub tid_min: u64,
    pub tid_max: u64,
    pub row_base: u64,
}
no_padding!(
    CSiftGranuleDesc,
    64,
    align 8: u64, u32, u16, u16, u32, u32, u64, u64, u64, u64, u64
);

/// C-ABI mirror of `SiftTierPartRef` (`core/f2/tier.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftTierPartRef {
    pub part_gen: u64,
    pub part_id: u32,
    pub flags: u32,
    pub byte_len: u64,
    pub header_len: u32,
    pub stream_crc32c: u32,
    pub obj_hash: [u64; 2],
    pub policy_id: u32,
    pub rel_number: u32,
    pub tiered_at: i64,
    pub expires_at: i64,
    pub tail: [u8; 24],
}
no_padding!(
    CSiftTierPartRef,
    96,
    align 8: u64, u32, u32, u64, u32, u32, [u64; 2], u32, u32, i64, i64, [u8; 24]
);

/// C-ABI mirror of `SiftCompactLineageHdr` (`col/f2/compact/lineage.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftCompactLineageHdr {
    pub magic: u32,
    pub version: u16,
    pub reserved: u16,
    pub flags: u32,
    pub nsources: u32,
    pub ngranules: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub pad: u32,
    pub folded_att_bloom: u64,
    pub folded_delta_gen: u64,
    pub out_nrows: u64,
}
no_padding!(
    CSiftCompactLineageHdr,
    56,
    align 8: u32, u16, u16, u32, u32, u32, u32, u32, u32, u64, u64, u64
);

/// C-ABI mirror of `SiftTidIndexEntry` (`col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftTidIndexEntry {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}
no_padding!(CSiftTidIndexEntry, 24, align 8: u64, u64, u64);

/// C-ABI mirror of `SiftGranuleState` (`col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftGranuleState {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}
no_padding!(
    CSiftGranuleState,
    56,
    align 8: u32, u32, u64, u64, u64, u64, u32, u32, u32, u32
);

impl CSiftGranuleState {
    /// The state of the granule at `slot`. A granule without deletes and column changes has none.
    pub fn find(states: &[Self], slot: u32) -> Option<&Self> {
        states.binary_search_by_key(&slot, |state| state.slot).ok().map(|at| &states[at])
    }
}

/// C-ABI mirror of `SiftSecDirEntry` (`col/f2/part/format.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}
no_padding!(CSiftSecDirEntry, 24, align 8: u16, u16, u32, u64, u64);

/// C-ABI mirror of `SiftManifestScopeRef` (`core/f2/manifest/manifest.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CSiftManifestScopeRef {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}
no_padding!(CSiftManifestScopeRef, 16, align 8: u16, u8, u8, u32, u64);

/// C-ABI mirror of `SiftArrayLayout` (`agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftArrayLayout {
    pub n_parents: u32,
    pub n_elems: u32,
    pub block_elem_off: *const u32,
    pub lengths: *const u32,
    pub offsets: *const u32,
}
no_padding!(
    CSiftArrayLayout,
    32,
    align 8: u32, u32, *const u32, *const u32, *const u32
);

impl CSiftArrayLayout {
    pub const EMPTY: Self = Self {
        n_parents: 0,
        n_elems: 0,
        block_elem_off: core::ptr::null(),
        lengths: core::ptr::null(),
        offsets: core::ptr::null(),
    };
}

impl Default for CSiftArrayLayout {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// C-ABI mirror of `SiftColDef` (`col/api/leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}
no_padding!(
    CSiftColDef,
    40,
    align 8: i16, i16, u8, u8, u16, i16, u8, [u8; 5], *const c_char, u8, u8, u8, [u8; 5], *const c_char
);

impl CSiftColDef {
    pub const EMPTY: Self = Self {
        id: 0,
        parent: -1,
        kind: 0,
        store: 0,
        flags: 0,
        attno: 0,
        col_type: 0,
        _pad0: [0; 5],
        path: core::ptr::null(),
        scale: 0,
        lanes: 0,
        lane: 0,
        _pad1: [0; 5],
        name: core::ptr::null(),
    };
}

impl Default for CSiftColDef {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// C-ABI mirror of `SiftF2PullStats` (`src/col/f2/part/ffi.h`, 224 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PullStats {
    pub partitions_skipped: i64,
    pub parts_skipped: i64,
    pub granules_key_skipped: i64,
    pub granules_router_skipped: i64,
    pub cache: [u64; 8],
    pub granules_zone_skipped: i64,
    pub granules_dict_skipped: i64,
    pub granules_bloom_skipped: i64,
    pub granules_skip_skipped: i64,
    pub granules_elem_skipped: i64,
    pub granules_elem_dict_skipped: i64,
    pub granules_elem_elided: i64,
    pub granules_read: i64,
    pub child_chunks: i64,
    pub child_streams_skipped: i64,
    pub child_dict_granules: i64,
    pub child_dict_sparse: i64,
    pub child_str_granules: i64,
    pub dirty_rows: i64,
    pub aio_batches: i64,
    pub aio_blocks: i64,
}
no_padding!(
    CSiftF2PullStats,
    224,
    align 8: i64, i64, i64, i64, [u64; 8], i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64
);

/// C-ABI mirror of `SiftSampleGranule` (`src/agg/ext.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}
no_padding!(CSiftSampleGranule, 32, align 8: u32, u16, u16, f32, u32, u64, u64);

/// C-ABI mirror of `SiftDuStats` (`src/agg/accumulator.h`, 128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftDuStats {
    pub fused: u64,
    pub converted: u64,
    pub finished: u64,
    pub accepted: u64,
    pub buckets: u64,
    pub largest: u64,
    pub retained: u64,
    pub allocated: u64,
    pub used: u64,
    pub peak: u64,
    pub visits: u64,
    pub probes: u64,
    pub comparisons: u64,
    pub sort_bound: u64,
    pub sorted: u64,
    pub emitted: u64,
}
no_padding!(
    CSiftDuStats,
    128,
    align 8: u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64
);

/// C-ABI mirror of `SiftCardPartition` (`src/agg/ext.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}
no_padding!(CSiftCardPartition, 24, align 8: u64, i64, i64);

/// C-ABI mirror of `SiftTidHashHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}
no_padding!(CSiftTidHashHdr, 16, align 4: u32, u16, u16, u32, u32);

/// C-ABI mirror of `SiftProjPartServe` (`src/col/f2/proj/proj.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftProjPartServe {
    pub serve: u8,
    pub why: u8,
    pub proj_gen: u64,
}
const _: () = assert!(core::mem::size_of::<CSiftProjPartServe>() == 16);

/// C-ABI mirror of `SiftPartColIdentity` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}
no_padding!(CSiftPartColIdentity, 8, align 2: i16, u8, u8, u8, u8, u16);

impl From<&CSiftPartColIdentity> for CSiftPartColIdentity {
    #[inline]
    fn from(p: &Self) -> Self {
        *p
    }
}

/// C-ABI mirror of `SiftProjLink` (`src/col/f2/proj/proj.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftProjLink {
    pub src_gen: u64,
    pub proj_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}
no_padding!(CSiftProjLink, 32, align 8: u64, u64, u64, u32, u32);

/// C-ABI mirror of `SiftTournKey` (`src/agg/two/ffi.h`, 2 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}
no_padding!(CSiftTournKey, 2, align 1: bool, bool);

/// C-ABI mirror of `SiftTournBound` (`src/agg/two/ffi.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTournBound {
    pub known: bool,
    pub has_null: bool,
    pub all_null: bool,
    pub min: i64,
    pub max: i64,
}
const _: () = assert!(core::mem::size_of::<CSiftTournBound>() == 24);

/// C-ABI mirror of `SiftAggPathBound` (`src/agg/expr/pg.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggPathBound {
    pub stream: core::ffi::c_int,
    pub slot: core::ffi::c_int,
    pub value: f64,
}
no_padding!(CSiftAggPathBound, 16, align 8: core::ffi::c_int, core::ffi::c_int, f64);

/// C-ABI mirror of `SiftUnColumn` (`src/agg/two/ffi.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftUnColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
}
const _: () = assert!(core::mem::size_of::<CSiftUnColumn>() == 8);
