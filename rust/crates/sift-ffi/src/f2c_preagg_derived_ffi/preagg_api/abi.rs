//! ABI-verified `#[repr(C)]` mirrors for preagg, derived, part, granule, and rowbuf structs.
//!
//! Sizes and offsets are compile-time asserted against the C headers.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageGran;

use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use super::super::lookup_deps::SiftDerivedListPart;
use super::super::preagg_plan::SiftPreaggPlan;
use super::CPreaggDvPart;

/// C-ABI mirror of `SiftPreaggStreamCaps` (`src/col/f2/preagg/contrib_tree.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggStreamCaps {
    pub summary_flags: u32,
    pub meas_flags: [u32; 16],
    pub bins_flags: u32,
    pub distinct_flags: u32,
    pub sketch_flags: u32,
}

const _: () = assert!(size_of::<CPreaggStreamCaps>() == 80);

/// C-ABI mirror of `SiftListLookupSource` (`src/col/f2/lookup/decl.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListLookupSource {
    pub index: *mut c_void,
    pub base: *mut c_void,
    pub schema: *const CColSchema,
    pub decl: *const c_void,
}

const _: () = assert!(size_of::<CListLookupSource>() == 32);

/// C-ABI mirror of `SiftPreaggIndexSpec` (`src/col/f2/preagg/am.h`, 19152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggIndexSpec {
    pub granularity: c_int,
    pub _pad0: u32,
    pub plan: SiftPreaggPlan,
    pub group_leaf: c_int,
    pub _pad1: u32,
    pub dict_leaves: *mut c_void,
    pub image_leaves: *mut c_void,
    pub input_leaves: *mut c_void,
    pub predicate: *mut c_void,
    pub att_bloom: u64,
    pub stream_caps: CPreaggStreamCaps,
    pub lookup: CListLookupSource,
    pub ncond_streams: c_int,
    pub _pad2: u32,
    pub cond_streams: [[u8; 344]; 16],
}

const _: () = assert!(size_of::<CPreaggIndexSpec>() == 19152);
const _: () = assert!(offset_of!(CPreaggIndexSpec, plan) == 8);
const _: () = assert!(offset_of!(CPreaggIndexSpec, dict_leaves) == 13488);
const _: () = assert!(offset_of!(CPreaggIndexSpec, att_bloom) == 13520);
const _: () = assert!(offset_of!(CPreaggIndexSpec, lookup) == 13608);
const _: () = assert!(offset_of!(CPreaggIndexSpec, ncond_streams) == 13640);
const _: () = assert!(offset_of!(CPreaggIndexSpec, cond_streams) == 13648);

/// C-ABI mirror of `SiftDerivedBase` (`src/col/f2/derived/derived.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedBase {
    pub rel: *mut c_void,
    pub store: *mut CF2Store,
    pub leaf: *mut i16,
    pub required: *mut c_void,
}

const _: () = assert!(size_of::<CDerivedBase>() == 32);

/// C-ABI mirror of `SiftDerivedPredicate` (`src/col/f2/derived/derived.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedPredicate {
    pub estate: *mut c_void,
    pub context: *mut c_void,
    pub qual: *mut c_void,
    pub slot: *mut c_void,
    pub attrs: *mut c_void,
}

const _: () = assert!(size_of::<CDerivedPredicate>() == 40);

/// C-ABI mirror of `SiftPreaggPartInput` (`src/col/f2/preagg/build_read.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPartInput {
    pub base: *const CDerivedBase,
    pub part: *const CPart,
    pub remap: *const CColRemap,
    pub predicate: *const CDerivedPredicate,
    pub dv: *const CDv,
    pub cd_map: *mut c_void,
    pub local_dicts: *mut c_void,
}

const _: () = assert!(size_of::<CPreaggPartInput>() == 56);

/// C-ABI mirror of `SiftPreaggRange` (`src/col/f2/preagg/index_range.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggRange {
    pub first: u32,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub flags: u32,
    pub format_flags: u32,
    pub _pad0: u32,
    pub rows: u64,
    pub len: u64,
    pub buffer_offset: u64,
}

const _: () = assert!(size_of::<CPreaggRange>() == 48);

/// C-ABI mirror of `SiftPreaggRangeSink` (`src/col/f2/preagg/index_range.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggRangeSink {
    pub stage: Option<unsafe extern "C" fn(*mut c_void, *const c_void, CPreaggRange) -> bool>,
    pub arg: *mut c_void,
}

const _: () = assert!(size_of::<CPreaggRangeSink>() == 16);

/// C-ABI mirror of `SiftPreaggDvState` (`src/col/f2/preagg/am.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDvState {
    pub base_rel: *mut c_void,
    pub ndeltas: c_int,
    pub cap: c_int,
    pub deltas: *mut CPreaggDvPart,
}

const _: () = assert!(size_of::<CPreaggDvState>() == 24);

/// C-ABI mirror of `SiftDvGran` (`src/col/f2/del/delvec.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: c_int,
    pub _pad1: u32,
    pub rows: *mut u16,
    pub xmax: *mut c_void,
    pub xid_max: u64,
}

const _: () = assert!(size_of::<CDvGran>() == 40);
const _: () = assert!(offset_of!(CDvGran, rows) == 16);

/// C-ABI mirror of `SiftDv` (`src/col/f2/del/delvec.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDv {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub ndirty: c_int,
    pub stream_flags: u16,
    pub _pad0: [u8; 6],
    pub stream_xid_max: u64,
    pub gran: *mut CDvGran,
}

const _: () = assert!(size_of::<CDv>() == 48);
const _: () = assert!(offset_of!(CDv, gran) == 40);

/// C-ABI mirror of `SiftDvHeaderData` (`src/col/f2/del/delvec.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvHeaderData {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub ngranules: u32,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub xid_min: u64,
    pub xid_max: u64,
    pub ndead_total: u64,
    pub ndirty_granules: u32,
    pub stream_len: u32,
    pub nextents: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CDvHeaderData>() == 72);

/// C-ABI mirror of `SiftDvGranuleEntry` (`src/col/f2/del/delvec.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvGranuleEntry {
    pub granule_id: u32,
    pub kind: u16,
    pub ndead: u16,
    pub payload_off: u32,
    pub xmax_off: u32,
    pub xid_max: u64,
}

const _: () = assert!(size_of::<CDvGranuleEntry>() == 24);

/// C-ABI mirror of `SiftGranuleState` (`src/col/f2/preagg/cd_stamp.h`, 56 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleState {
    pub granule_id: u32,
    pub flags: u32,
    pub _rest: [u8; 48],
}

const _: () = assert!(size_of::<CGranuleState>() == 56);
const _: () = assert!(offset_of!(CGranuleState, flags) == 4);

/// C-ABI mirror of `SiftGranuleStateSec` (`src/col/f2/preagg/cd_stamp.h`, 16-byte header + flexible array).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleStateSec {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CGranuleStateSec>() == 16);

/// C-ABI mirror of `SiftTransformPreaggCorrs` (`src/col/f2/compact/transform_log.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTransformPreaggCorrs {
    pub complete: bool,
    pub _pad0: [u8; 7],
    pub max_seq: u64,
    pub ncorrs: u32,
    pub _pad1: u32,
    pub corrs: *mut c_void,
    pub payload: *mut u8,
    pub payload_bytes: u32,
    pub _pad2: u32,
}

const _: () = assert!(size_of::<CTransformPreaggCorrs>() == 48);

/// C-ABI mirror of `SiftCorrRowBuf` (`src/col/f2/compact/corr_row.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCorrRowBuf {
    pub cx: *mut c_void,
    pub corrs: *mut c_void,
    pub ncorrs: u32,
    pub corr_cap: u32,
    pub payload: *mut u8,
    pub payload_len: u32,
    pub payload_cap: u32,
    pub overflow: bool,
    pub enabled: bool,
    pub _pad0: [u8; 6],
}

const _: () = assert!(size_of::<CCorrRowBuf>() == 48);

/// C-ABI mirror of `SiftMergeLookupSources` (`src/col/f2/preagg/merge_lookup.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeLookupSources {
    pub n: c_int,
    pub _pad0: u32,
    pub recs: *mut *const SiftDerivedRecord,
    pub lineage: *mut u32,
    pub parts: *mut *mut CPart,
    pub dlps: *mut *mut SiftDerivedListPart,
    pub gmap: *mut CSiftCompactLineageGran,
}

const _: () = assert!(size_of::<CMergeLookupSources>() == 48);

/// C-ABI mirror of `SiftColRemap` (`src/col/f2/rowbuf/rowbuf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColRemap {
    pub ncols: c_int,
    pub _pad0: u32,
    pub phys: *const i16,
    pub missing: *const c_void,
    pub num64_scale: *const i16,
    pub incomplete: bool,
    pub _pad1: [u8; 7],
}

const _: () = assert!(size_of::<CColRemap>() == 40);

/// C-ABI mirror of `SiftF2HostOps` (`src/col/f2/store/store.h`, 128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2HostOps {
    pub host_kind: c_int,
    pub _pad0: [u8; 100],
    pub build_col_remap: Option<
        unsafe extern "C" fn(
            *const CF2Store,
            *mut c_void,
            *const CPart,
            *mut c_void,
        ) -> *mut CColRemap,
    >,
    pub _tail: [u8; 16],
}

const _: () = assert!(size_of::<CF2HostOps>() == 128);
const _: () = assert!(offset_of!(CF2HostOps, build_col_remap) == 104);

/// C-ABI mirror of `SiftPartSpec` (`src/col/f2/part/format.h`, 176 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartSpec {
    pub ncols: c_int,
    pub _mid0: [u8; 76],
    pub map_key: *const bool,
    pub _mid1: [u8; 12],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub _tail: [u8; 64],
}

const _: () = assert!(size_of::<CPartSpec>() == 176);
const _: () = assert!(offset_of!(CPartSpec, map_key) == 80);
const _: () = assert!(offset_of!(CPartSpec, compress_alg) == 100);
const _: () = assert!(offset_of!(CPartSpec, parent) == 104);

/// C-ABI mirror of `SiftColDef` (`src/col/api/schema.h`, 40 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CColDef {
    pub id: u16,
    pub parent: i16,
    pub _pad0: u8,
    pub store: u8,
    pub flags: u16,
    pub _pad1: [u8; 2],
    pub col_type: u8,
    pub _tail: [u8; 29],
}

const _: () = assert!(size_of::<CColDef>() == 40);
const _: () = assert!(offset_of!(CColDef, parent) == 2);
const _: () = assert!(offset_of!(CColDef, store) == 5);
const _: () = assert!(offset_of!(CColDef, flags) == 6);
const _: () = assert!(offset_of!(CColDef, col_type) == 10);

/// C-ABI mirror of `SiftColSchema` (`src/col/api/schema.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColSchema {
    pub ncols: c_int,
    pub _head: [u8; 12],
    pub cols: *mut CColDef,
    pub _tail: [u8; 24],
}

const _: () = assert!(size_of::<CColSchema>() == 48);
const _: () = assert!(offset_of!(CColSchema, ncols) == 0);
const _: () = assert!(offset_of!(CColSchema, cols) == 16);

/// C-ABI mirror of `SiftF2Store` (`src/col/f2/store/store.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Store {
    pub _head: [u8; 16],
    pub host: *const CF2HostOps,
    pub _mid0: [u8; 112],
    pub schema: *mut CColSchema,
    pub _mid1: [u8; 36],
    pub ncols: c_int,
    pub natts: c_int,
    pub _pad0: u32,
    pub att_first: *mut c_int,
    pub leaf_attno: *mut i16,
    pub _mid2: [u8; 67],
    pub headerless: bool,
    pub _mid3: [u8; 132],
    pub spec: CPartSpec,
    pub host_data: *mut c_void,
}

const _: () = assert!(size_of::<CF2Store>() == 592);
const _: () = assert!(offset_of!(CF2Store, host) == 16);
const _: () = assert!(offset_of!(CF2Store, schema) == 136);
const _: () = assert!(offset_of!(CF2Store, ncols) == 180);
const _: () = assert!(offset_of!(CF2Store, natts) == 184);
const _: () = assert!(offset_of!(CF2Store, att_first) == 192);
const _: () = assert!(offset_of!(CF2Store, leaf_attno) == 200);
const _: () = assert!(offset_of!(CF2Store, headerless) == 275);
const _: () = assert!(offset_of!(CF2Store, spec) == 408);

/// C-ABI mirror of `SiftPartHeaderData` (`src/col/f2/part/format.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartHeaderData {
    pub _head: [u8; 16],
    pub part_gen: u64,
    pub _mid0: [u8; 6],
    pub ncols: u16,
    pub nrows: u64,
    pub _mid1: [u8; 8],
    pub ngranules: u32,
    pub granule_rows: u32,
    pub _mid2: [u8; 16],
    pub total_extents: u32,
    pub _mid3: [u8; 12],
    pub inline_meta_len: u32,
    pub _mid4: [u8; 4],
    pub extents_off: u32,
    pub _tail: [u8; 4],
}

const _: () = assert!(size_of::<CPartHeaderData>() == 104);
const _: () = assert!(offset_of!(CPartHeaderData, part_gen) == 16);
const _: () = assert!(offset_of!(CPartHeaderData, ncols) == 30);
const _: () = assert!(offset_of!(CPartHeaderData, nrows) == 32);
const _: () = assert!(offset_of!(CPartHeaderData, ngranules) == 48);
const _: () = assert!(offset_of!(CPartHeaderData, granule_rows) == 52);
const _: () = assert!(offset_of!(CPartHeaderData, total_extents) == 72);
const _: () = assert!(offset_of!(CPartHeaderData, inline_meta_len) == 88);
const _: () = assert!(offset_of!(CPartHeaderData, extents_off) == 96);

/// C-ABI mirror of `SiftPart` (`src/col/f2/part/format.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPart {
    pub hdr: CPartHeaderData,
    pub _mid0: [u8; 16],
    pub extents: *mut c_void,
    pub _mid1: [u8; 8],
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _mid2: [u8; 16],
    pub is_packed: bool,
    pub _pad1: [u8; 3],
    pub remote: *mut c_void,
    pub _tail: [u8; 80],
}

const _: () = assert!(size_of::<CPart>() == 264);
const _: () = assert!(offset_of!(CPart, extents) == 120);
const _: () = assert!(offset_of!(CPart, header_blk) == 136);
const _: () = assert!(offset_of!(CPart, extlist_pages) == 144);
const _: () = assert!(offset_of!(CPart, nextlist_pages) == 152);
const _: () = assert!(offset_of!(CPart, is_packed) == 172);
const _: () = assert!(offset_of!(CPart, remote) == 176);

/// C-ABI mirror of `SiftRowBuf` (`src/col/f2/rowbuf/rowbuf.h`, 272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowBuf {
    pub ncols: c_int,
    pub _pad0: u32,
    pub kinds: *mut c_int,
    pub n: c_int,
    pub max: c_int,
    pub _mid0: [u8; 40],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub _mid1: [u8; 32],
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub _mid2: [u8; 24],
    pub cx: *mut c_void,
    pub _tail: [u8; 48],
}

const _: () = assert!(size_of::<CRowBuf>() == 272);
const _: () = assert!(offset_of!(CRowBuf, i) == 64);
const _: () = assert!(offset_of!(CRowBuf, isnull) == 96);
const _: () = assert!(offset_of!(CRowBuf, parent) == 128);
const _: () = assert!(offset_of!(CRowBuf, estart) == 168);
const _: () = assert!(offset_of!(CRowBuf, cx) == 216);

/// C-ABI mirror of `SiftChunkRef` (`src/col/granule/int.h`, 16 bytes).
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug)]
pub struct CChunkRef {
    pub _head: [u8; 8],
    pub enc: u16,
    pub flags: u16,
    pub _tail: [u8; 4],
}

const _: () = assert!(size_of::<CChunkRef>() == 16);
const _: () = assert!(offset_of!(CChunkRef, enc) == 8);
const _: () = assert!(offset_of!(CChunkRef, flags) == 10);

/// C-ABI mirror of `SiftGranuleHeader` (`src/col/granule/int.h`, 16-byte header + flexible chunks).
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleHeader {
    pub _head: [u8; 4],
    pub nrows: u16,
    pub nchunks: u16,
    pub _tail: [u8; 8],
}

const _: () = assert!(size_of::<CGranuleHeader>() == 16);

/// C-ABI mirror of `SiftGranuleView` (`src/col/granule/int.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleView {
    pub _head: [u8; 16],
    pub hdr: *const CGranuleHeader,
    pub _tail: [u8; 40],
}

const _: () = assert!(size_of::<CGranuleView>() == 64);
const _: () = assert!(offset_of!(CGranuleView, hdr) == 16);

/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`, 40 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleDict {
    pub n: u32,
    pub _pad0: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub _pad1: [u8; 7],
    pub gcx_gen: u64,
}

const _: () = assert!(size_of::<CGranuleDict>() == 40);
const _: () = assert!(offset_of!(CGranuleDict, part) == 24);

/// C-ABI mirror of `SiftArrayLayout` (`src/col/granule/int.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArrayLayout {
    pub _head: [u8; 24],
    pub offsets: *const u32,
}

const _: () = assert!(size_of::<CArrayLayout>() == 32);
const _: () = assert!(offset_of!(CArrayLayout, offsets) == 24);

/// C-ABI mirror of `SiftStrCell` (`src/col/granule/int.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrCell {
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<CStrCell>() == 16);

/// C-ABI mirror of `SiftColDeltaGranMap` (`src/col/f2/col_delta/idx.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDeltaGranMap {
    pub _head: [u8; 8],
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub _tail: [u8; 16],
}

const _: () = assert!(size_of::<CColDeltaGranMap>() == 40);
const _: () = assert!(offset_of!(CColDeltaGranMap, attnum_bloom) == 8);
const _: () = assert!(offset_of!(CColDeltaGranMap, delta_cut) == 16);

/// C-ABI mirror of `SiftColDeltaPatch` (`src/col/f2/col_delta/idx.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_raw: u64,
}

const _: () = assert!(size_of::<CColDeltaPatch>() == 16);

/// C-ABI mirror of `SiftDerivedOps` (`src/col/f2/derived/derived.h`, 160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedOps {
    pub kind: c_int,
    pub _pad0: u32,
    pub options: *const c_void,
    pub ordered: bool,
    pub include: bool,
    pub parallel: bool,
    pub _pad1: [u8; 5],
    pub base_error: *const c_void,
    pub allow_parallel: Option<unsafe extern "C" fn(*const c_void) -> bool>,
    pub covers: *const c_void,
    pub validate: *const c_void,
    pub prepare_build: *const c_void,
    pub prepare_concurrent_scan: *const c_void,
    pub prepare: Option<
        unsafe extern "C" fn(*mut c_void, *mut c_void, *const CDerivedBase, bool) -> *mut c_void,
    >,
    pub build_part: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const CDerivedBase,
            *const c_void,
            *const SiftDerivedSourcePart,
            *mut SiftDerivedBuildPrefix,
        ),
    >,
    pub reuse_part: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftDerivedSourcePart,
            *const SiftDerivedRecord,
        ) -> bool,
    >,
    pub check_source: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CDerivedBase,
            *const SiftDerivedRecord,
            *mut c_void,
        ) -> bool,
    >,
    pub merge_part: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const CDerivedBase,
            *const c_void,
            *const SiftDerivedSourcePart,
            *const SiftDerivedLedger,
            *mut SiftDerivedBuildPrefix,
        ) -> bool,
    >,
    pub finish: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_void,
            *const SiftDerivedLedger,
            *mut SiftDerivedBuildPrefix,
        ),
    >,
    pub refresh_needed: Option<
        unsafe extern "C" fn(*mut c_void, *mut c_void, *const SiftDerivedLedger, bool) -> bool,
    >,
    pub build: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const c_void,
            *const SiftDerivedLedger,
            *const c_void,
            *mut c_void,
            *const c_void,
            u64,
        ) -> c_int,
    >,
    pub hash_options: *const c_void,
    pub col_delta_bloom: Option<unsafe extern "C" fn(*const c_void) -> u64>,
    pub relocate_tail: Option<
        unsafe extern "C" fn(*mut c_void, *const SiftDerivedLedger, *mut c_void, u64) -> bool,
    >,
}

const _: () = assert!(size_of::<CDerivedOps>() == 160);

/// Returns pointer to the `SiftUncommittedGuard` embedded in `SiftDerivedBuild` at offset 520.
#[inline]
pub(crate) unsafe fn derived_build_guard_ptr(build: *mut SiftDerivedBuildPrefix) -> *mut c_void {
    // SAFETY: verified by gcc probe (`OFF SiftDerivedBuild.guard = 520`).
    unsafe { build.cast::<u8>().add(520).cast() }
}

/// Returns `guard.armed` from `SiftDerivedBuild` (`offset 520 + 1392`).
#[inline]
pub(crate) unsafe fn derived_build_guard_armed(build: *const SiftDerivedBuildPrefix) -> bool {
    // SAFETY: verified by gcc probe (`OFF SiftUncommittedGuard.armed = 1392`).
    unsafe { *build.cast::<u8>().add(520 + 1392).cast::<bool>() }
}

/// Returns `guard.cx` from `SiftDerivedBuild` (`offset 520 + 8`).
#[inline]
pub(crate) unsafe fn derived_build_guard_cx(build: *const SiftDerivedBuildPrefix) -> *mut c_void {
    // SAFETY: verified by gcc probe (`OFF SiftUncommittedGuard.cx = 8`).
    unsafe { *build.cast::<u8>().add(520 + 8).cast::<*mut c_void>() }
}

/// Returns `guard.rel` from `SiftDerivedBuild` (`offset 520 + 0`).
#[inline]
pub(crate) unsafe fn derived_build_guard_rel(build: *const SiftDerivedBuildPrefix) -> *mut c_void {
    // SAFETY: verified by gcc probe (`OFF SiftUncommittedGuard.rel = 0`).
    unsafe { *build.cast::<u8>().add(520).cast::<*mut c_void>() }
}

/// Helper to read `CChunkRef` at index `idx` from `CGranuleHeader`.
#[inline]
pub(crate) unsafe fn granule_hdr_chunk(hdr: *const CGranuleHeader, idx: usize) -> *const CChunkRef {
    // SAFETY: `chunks[]` is the flexible array member immediately following the 16-byte header.
    unsafe { hdr.cast::<u8>().add(16).cast::<CChunkRef>().add(idx) }
}

/// C-ABI mirror of `SiftColMetaPageData` (`src/col/f2/meta.h`, 432 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColMetaPageData {
    pub _head: [u8; 4],
    pub format_major: u16,
    pub format_minor: u16,
    pub _pad0: [u8; 2],
    pub struct_size: u16,
    pub _pad1: [u8; 4],
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub _mid0: [u8; 24],
    pub manifest_version: u64,
    pub _mid1: [u8; 12],
    pub high_water: u32,
    pub _mid2: [u8; 4],
    pub npartitions: u32,
    pub total_rows: u64,
    pub _mid3: [u8; 8],
    pub total_bytes: u64,
    pub _mid4: [u8; 32],
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub derived_link_gen: u64,
    pub _mid5: [u8; 64],
    pub failures_consec: u32,
    pub _mid6: [u8; 6],
    pub shrink_blocked: u16,
    pub _mid7: [u8; 2],
    pub inline_len: u16,
    pub _tail: [u8; 192],
}

const _: () = assert!(size_of::<CColMetaPageData>() == 432);
const _: () = assert!(offset_of!(CColMetaPageData, format_minor) == 6);
const _: () = assert!(offset_of!(CColMetaPageData, struct_size) == 10);
const _: () = assert!(offset_of!(CColMetaPageData, compat_flags) == 16);
const _: () = assert!(offset_of!(CColMetaPageData, ro_compat_flags) == 24);
const _: () = assert!(offset_of!(CColMetaPageData, manifest_version) == 56);
const _: () = assert!(offset_of!(CColMetaPageData, high_water) == 76);
const _: () = assert!(offset_of!(CColMetaPageData, npartitions) == 84);
const _: () = assert!(offset_of!(CColMetaPageData, total_rows) == 88);
const _: () = assert!(offset_of!(CColMetaPageData, total_bytes) == 104);
const _: () = assert!(offset_of!(CColMetaPageData, derived_link_blk) == 144);
const _: () = assert!(offset_of!(CColMetaPageData, nderived_links) == 148);
const _: () = assert!(offset_of!(CColMetaPageData, derived_link_gen) == 152);
const _: () = assert!(offset_of!(CColMetaPageData, failures_consec) == 224);
const _: () = assert!(offset_of!(CColMetaPageData, shrink_blocked) == 234);
const _: () = assert!(offset_of!(CColMetaPageData, inline_len) == 238);

/// Inline mirror of `SiftDerivedPayloadRange`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct DerivedPayloadRange {
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
}

#[inline]
pub(crate) fn record_same_payload(a: &SiftDerivedRecord, b: &SiftDerivedRecord) -> bool {
    a.link.derived_gen != 0
        && a.link.derived_gen == b.link.derived_gen
        && a.part.header_blk == b.part.header_blk
}

#[inline]
pub(crate) fn record_payload_range(rec: &SiftDerivedRecord) -> DerivedPayloadRange {
    DerivedPayloadRange {
        payload_id: rec.link.derived_gen,
        logical_start: rec.granule,
        physical_start: super::super::derived_ledger_api::record_slice_offset(rec),
        len: super::super::derived_ledger_api::record_granule_span(rec),
    }
}

#[inline]
pub(crate) fn record_range_end(r: DerivedPayloadRange) -> u32 {
    r.logical_start + r.len
}

#[inline]
pub(crate) fn record_range_contains(r: DerivedPayloadRange, g: u32) -> bool {
    g >= r.logical_start && g < r.logical_start + r.len
}

#[inline]
pub(crate) fn record_range_slot(r: DerivedPayloadRange, g: u32) -> u32 {
    r.physical_start + (g - r.logical_start)
}

#[inline]
pub(crate) fn record_payload_slot(rec: &SiftDerivedRecord, g: u32) -> u32 {
    record_range_slot(record_payload_range(rec), g)
}

#[inline]
pub(crate) fn record_payload_base_granule(rec: &SiftDerivedRecord) -> u32 {
    rec.granule - super::super::derived_ledger_api::record_slice_offset(rec)
}

#[inline]
pub(crate) fn preagg_batch_target(budget: u64) -> u64 {
    (budget / 4).max(65_536).min(16_777_216 / 2)
}

/// Inline mirror of `SiftDerivedRepackSet`.
#[derive(Copy, Clone)]
pub(crate) struct DerivedRepackSet {
    pub pids: [u64; 64],
    pub n: usize,
    pub all: bool,
}

impl Default for DerivedRepackSet {
    fn default() -> Self {
        Self {
            pids: [0; 64],
            n: 0,
            all: false,
        }
    }
}

#[inline]
pub(crate) fn repack_contains(set: &DerivedRepackSet, pid: u64) -> bool {
    if set.all {
        return true;
    }
    for i in 0..set.n {
        if set.pids[i] == pid {
            return true;
        }
    }
    false
}

/// Rust mirror of `sift_derived_part_repack_payloads` (`src/col/f2/derived/derived.h`).
pub(crate) unsafe fn part_repack_payloads(
    previous: *const SiftDerivedLedger,
    part_gen: u64,
    out: &mut DerivedRepackSet,
) -> bool {
    *out = DerivedRepackSet::default();
    if previous.is_null() {
        return false;
    }
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut seen_pid = [0u64; 64];
        let mut seen_total = [0u64; 64];
        let mut seen_live = [0u64; 64];
        let mut nseen = 0usize;
        let mut nrecs = 0usize;
        let mut pos = super::super::derived_ledger_api::sift_derived_lower(previous, part_gen);
        let mut rec = core::mem::MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        while super::super::derived_ledger_api::sift_derived_next_record(
            previous, part_gen, &mut pos, &mut rec,
        ) {
            let range = record_payload_range(&rec);
            let pid = range.payload_id;
            let rec_total = u64::from(rec.part.ngranules);
            let rec_live = u64::from(range.len);
            if pid == 0 || rec_total == 0 {
                continue;
            }
            nrecs += 1;
            let mut found = false;
            for i in 0..nseen {
                if seen_pid[i] == pid {
                    seen_live[i] += rec_live;
                    found = true;
                    break;
                }
            }
            if !found {
                if nseen == 64 {
                    out.all = true;
                    return true;
                }
                seen_pid[nseen] = pid;
                seen_total[nseen] = rec_total;
                seen_live[nseen] = rec_live;
                nseen += 1;
            }
        }
        let mut total = 0u64;
        let mut live = 0u64;
        for i in 0..nseen {
            total += seen_total[i];
            live += seen_live[i].min(seen_total[i]);
            if seen_live[i] < seen_total[i] && out.n < 64 {
                out.pids[out.n] = seen_pid[i];
                out.n += 1;
            }
        }
        if live == 0 || (total - live) * 100 < live * 15 {
            out.n = 0;
            return false;
        }
        if nrecs > nseen || nrecs * 2 > (100 + 15 - 1) / 15 + 1 || (nrecs as u64) * 2 >= live {
            out.all = true;
        }
        true
    }
}

/// Rust mirror of `sift_derived_apply_lookup_cert` (`src/col/f2/derived/derived.h`).
pub(crate) unsafe fn apply_lookup_cert(
    ledger: *const SiftDerivedLedger,
    record: *const SiftDerivedRecord,
    entity_stamp: &mut super::super::derived_abi::SiftConnStamp,
    lookup_stamp: &mut super::super::derived_abi::SiftConnStamp,
) {
    unsafe extern "C" {
        fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;
    }
    #[inline]
    unsafe fn apply_one(
        cert: &super::super::derived_abi::SiftConnStamp,
        cur: &mut super::super::derived_abi::SiftConnStamp,
        replace: bool,
    ) {
        if cert.lineage == 0 || cert.xmin == 0 {
            return;
        }
        // SAFETY: pure xid wraparound comparison.
        if replace
            || (cur.lineage == cert.lineage && unsafe { sift_pg_xid_precedes(cur.xmin, cert.xmin) })
        {
            *cur = *cert;
        }
    }
    // SAFETY: pointers may be null and are checked.
    unsafe {
        if !ledger.is_null() && (*ledger).lookup_certified {
            let full = (*ledger).header.synced_base_manifest_version != 0;
            apply_one(&(*ledger).certified_lookup[0], entity_stamp, full);
            apply_one(&(*ledger).certified_lookup[1], lookup_stamp, full);
        }
        if !record.is_null() && ((*record).link.flags & ((1u32 << 0) | (1u32 << 9))) != 0 {
            let full = ledger.is_null() || !(*ledger).lookup_certified;
            apply_one(&(*record).lookup_stamp[0], entity_stamp, full);
            apply_one(&(*record).lookup_stamp[1], lookup_stamp, full);
        }
    }
}
