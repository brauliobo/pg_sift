//! C-ABI struct mirrors and PG leaf op dispatcher for Format 2.0 store/jsonb/ops/scan.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicU32;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_store::col_delta::run_pg_out;
use crate::f2_store::preagg::types::SiftPreaggCubeDesc;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_f2_gp_ffi::scan_ffi::types::{CSiftF2Batch, CSiftF2GranOffer};

pub(crate) const PG_RELKIND_INDEX: u64 = b'i' as u64;
pub(crate) const PG_FLOAT4OID: u32 = 700;
pub(crate) const PG_FLOAT8OID: u32 = 701;
pub(crate) const PG_NUMERICOID: u32 = 1700;
pub(crate) const PG_JSONBOID: u32 = 3802;
pub(crate) const PG_INVALID_BLOCK: u32 = u32::MAX;
pub(crate) const PG_USECS_PER_DAY: i64 = 86_400_000_000;

pub(crate) use crate::f2::storage::abi::consts::SIFT_F2_HOST_INDEX;
pub(crate) use crate::f2_store::abi::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_DICT_KIND_STR, SIFT_KEY_PLAN_EMPTY,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
};
pub(crate) use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR,
};
pub(crate) use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLOP_EQ, SIFT_COLOP_IIN, SIFT_COLOP_IN, SIFT_COLOP_PREFIX,
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TEXT, SIFT_COLTAG_WIDE_BLOB,
};
pub(crate) use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG,
};
pub(crate) const SIFT_F2_HOST_TABLE: c_int = 1;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COL_TID_IDX;
pub(crate) use crate::f2::storage::abi::consts::SIFT_POINT_ROWS_MAX;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SEL_SLACK;
pub(crate) const SIFT_SEC_VARIANT_EXC: c_int = 273;
pub(crate) use crate::f2::storage::abi::consts::SIFT_DICT_KIND_FSST;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PART_F21_DYN_JSONB;
pub(crate) const SIFT_GDESC_ALL_FROZEN: u32 = 1;
pub(crate) use crate::abi::SIFT_CDCOL_IS_NULL;
pub(crate) use crate::f2::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
pub(crate) const SIFT_DYN_Z_HAS_FLOAT: u16 = 2;
pub(crate) use crate::f2::storage::abi::consts::SIFT_TIDPROBE_NO;
pub(crate) use crate::f2::storage::abi::consts::SIFT_VIS_PART_CLEAN;
pub(crate) const SIFT_GVIS_SETTLED: c_int = 1;
pub(crate) const SIFT_GVIS_PER_ROW: c_int = 2;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PMEAS_F4;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_DIMS;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_MEAS;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SKIP_ALL_MATCH;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;
pub(crate) const SIFT_SSYN_HAS_SUMMARY: u32 = 1;
pub(crate) const SIFT_SSYN_CLUSTERED: u32 = 512;
pub(crate) const SIFT_DERIVED_READY: u8 = 2;
pub(crate) const SIFT_BIND_EXT_OP: u32 = 2;
pub(crate) const SIFT_BIND_CF_STR: u32 = 4;
pub(crate) const SIFT_BIND_UNDECIDED: u32 = 8;
pub(crate) const SIFT_BIND_FSST_OP: u32 = 16;
pub(crate) const SIFT_PRED_SET_BYTES: usize = 88;
pub(crate) const SIFT_TID_INDEX_ENTRY_BYTES: usize = 24;
pub(crate) const SIFT_ERRCTX_BYTES: usize = 200;
pub(crate) const SIFT_COL_PRUNE_BYTES: usize = 104;
pub(crate) const SAGG_J_INNER_EQUI: u8 = 1;
pub(crate) const SAGG_J_SEMI_EQUI: u8 = 3;
pub(crate) const SAGG_J_RANGE_SMALL: u8 = 5;
pub(crate) const SAGG_SRC_ATTR: u8 = 0;
pub(crate) const SAGG_SRC_ELEM: u8 = 2;

pub(crate) const JPATH_MASK_WORDS: usize = 8;
pub(crate) const JPATH_MAX_LEAF: usize = JPATH_MASK_WORDS * 64;
pub(crate) const JPATH_CACHE_SLOTS: usize = 64;

/// Mirror of `SiftPlanPartList` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStorePlanPartList {
    pub part_id: u64,
    pub _pad0: [u8; 8],
    pub nparts: c_int,
    pub _pad1: u32,
    pub parts: *const CSiftPartDesc,
}
const _: () = assert!(size_of::<CStorePlanPartList>() == 32);
const _: () = assert!(offset_of!(CStorePlanPartList, nparts) == 16);
const _: () = assert!(offset_of!(CStorePlanPartList, parts) == 24);

/// Mirror of `SiftPlanSnapshot` (608 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanSnapshot {
    pub _pad0: [u8; 16],
    pub manifest_version: u64,
    pub _pad1: [u8; 8],
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub _pad2: [u8; 28],
    pub npartitions: c_int,
    pub partitions: *const CSiftPartitionEntry,
    pub partlists: *const CStorePlanPartList,
    pub tails: *const crate::f2d_storage_ffi::abi_structs::CSiftPartTailView,
    pub _pad3: [u8; 400],
    pub slabs_in_memory: bool,
    pub _pad4: [u8; 95],
}
const _: () = assert!(size_of::<CPlanSnapshot>() == 608);
const _: () = assert!(offset_of!(CPlanSnapshot, manifest_version) == 16);
const _: () = assert!(offset_of!(CPlanSnapshot, total_rows) == 32);
const _: () = assert!(offset_of!(CPlanSnapshot, total_dead) == 40);
const _: () = assert!(offset_of!(CPlanSnapshot, total_bytes) == 48);
const _: () = assert!(offset_of!(CPlanSnapshot, npartitions) == 84);
const _: () = assert!(offset_of!(CPlanSnapshot, partitions) == 88);
const _: () = assert!(offset_of!(CPlanSnapshot, partlists) == 96);
const _: () = assert!(offset_of!(CPlanSnapshot, tails) == 104);
const _: () = assert!(offset_of!(CPlanSnapshot, slabs_in_memory) == 512);

/// Unified C-ABI parameter block for `sift_store_pg_op`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStorePgOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub p5: *mut c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i0: i64,
    pub i1: i64,
    pub d0: f64,
    pub d1: f64,
    pub n0: c_int,
    pub n1: c_int,
    pub n2: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
}

impl Default for CStorePgOp {
    fn default() -> Self {
        // SAFETY: `CStorePgOp` is a plain C-ABI POD struct where all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

/// Mirror of `CStoreAttField` (`f2_store_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreAttField {
    pub atttypid: u32,
    pub atttypmod: i32,
    pub attcollation: u32,
    pub attisdropped: bool,
    pub attgenerated: u8,
    pub pad: u16,
    pub name: *const c_char,
}

impl Default for CStoreAttField {
    fn default() -> Self {
        Self {
            atttypid: 0,
            atttypmod: 0,
            attcollation: 0,
            attisdropped: false,
            attgenerated: 0,
            pad: 0,
            name: core::ptr::null(),
        }
    }
}

/// Mirror of `CStoreAttrPackInfo` (`f2_store_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStoreAttrPackInfo {
    pub atttypid: u32,
    pub attlen: i16,
    pub attbyval: bool,
    pub is_num64: bool,
    pub is_bare_bytes: bool,
    pub scale: u8,
    pub pad: [u8; 2],
}

/// Mirror of `struct SiftF2Packer` (`store.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Packer {
    pub kind: c_int,
    pub scale: u8,
    pub _pad0: u8,
    pub len: i16,
    pub attr: c_int,
    pub leaf: c_int,
}

/// Mirror of `CQualInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CQualInfo {
    pub attno: i16,
    pub is_nulltest: bool,
    pub argisrow: bool,
    pub vartype: u32,
}

/// Mirror of `CSpecColInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSpecColInfo {
    pub attno: i16,
    pub jleaf: i16,
    pub src: u8,
    pub slot: u8,
    pub kind: u8,
    pub pad: u8,
    pub typid: u32,
    pub has_bin: bool,
    pub date_source: bool,
    pub pad2: [u8; 6],
    pub stride_us: i64,
    pub origin: i64,
}

/// Mirror of `CSpecPreaggInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSpecPreaggInfo {
    pub relid: u32,
    pub is_table: bool,
    pub has_ext: bool,
    pub unnest: bool,
    pub has_resid: bool,
    pub elem_fn: u8,
    pub count_only_base: bool,
    pub has_route: bool,
    pub route_has_keys: bool,
    pub route_summary_oid: u32,
    pub route_share: f64,
    pub derived_list_preagg: u32,
    pub derived_preagg: u32,
    pub prune_share_ppm: i32,
    pub nparts: i32,
    pub has_vqual: bool,
    pub tid_range: bool,
    pub has_scope_weights: bool,
    pub rows: bool,
    pub lock_k: i32,
    pub affine: bool,
    pub pad: [u8; 3],
    pub key_runs: i32,
    pub key_share: f64,
    pub ndims: i32,
    pub elem_ncols: i32,
    pub nkeys: i32,
    pub nfcols: i32,
    pub naggs: i32,
    pub dim_mode: [u8; 16],
    pub dim_ok: [u8; 16],
    pub dim_fatt: [i16; 16],
    pub elem_col_leaf: [i32; 16],
    pub elem_col_type: [u32; 16],
    pub keys: [CSpecColInfo; SIFT_PREAGG_MAX_DIMS],
    pub fcols: [CSpecColInfo; SIFT_PREAGG_MAX_DIMS],
    pub aggs: [CSpecColInfo; SIFT_PREAGG_MAX_MEAS],
}

/// Mirror of `SiftCell` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad0: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub _pad1: u32,
    pub xp: *const c_char,
    pub xplen: u32,
    pub _pad2: u32,
}
const _: () = assert!(size_of::<CSiftCell>() == 56);

/// Mirror of `SiftPartColIdentity` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPartColIdentity {
    pub attno: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub _pad: [u8; 3],
}
const _: () = assert!(size_of::<CSiftPartColIdentity>() == 8);

pub(crate) use super::types_scan::*;

/// Mirror of `SiftPreaggPart` (13512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPart {
    pub _pad0: [u8; 14],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad1: [u8; 20],
    pub cube: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub _tail: [u8; 6176],
}
const _: () = assert!(size_of::<CSiftPreaggPart>() == 13512);
const _: () = assert!(offset_of!(CSiftPreaggPart, ncubes) == 14);
const _: () = assert!(offset_of!(CSiftPreaggPart, ngranules) == 16);
const _: () = assert!(offset_of!(CSiftPreaggPart, cube) == 40);

/// Mirror of `SiftScopeSpan` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeSpan {
    pub all: bool,
    pub hi_open: bool,
    pub _pad: [u8; 6],
    pub lo: i64,
    pub hi: i64,
}
const _: () = assert!(size_of::<CSiftScopeSpan>() == 24);

/// Mirror of `SiftScopeMembers` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMembers {
    pub n: u32,
    pub _pad0: u32,
    pub member: *mut i64,
    pub _pad1: [u8; 8],
}
const _: () = assert!(size_of::<CSiftScopeMembers>() == 24);

/// Mirror of `SiftScopePlanSynopsisKey` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsisKey {
    pub key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CSiftScopePlanSynopsisKey>() == 24);

/// Mirror of `SiftScopePlanSynopsis` (2032 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsis {
    pub _pad0: [u8; 8],
    pub flags: u32,
    pub _pad1: [u8; 36],
    pub derived_state: u8,
    pub _pad1b: [u8; 31],
    pub summary_gen: u64,
    pub _pad2: [u8; 16],
    pub total_granules: u64,
    pub _pad3: [u8; 8],
    pub median_key_rows: u64,
    pub _rest: [u8; 1904],
}
const _: () = assert!(size_of::<CSiftScopePlanSynopsis>() == 2032);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, flags) == 8);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, derived_state) == 48);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, summary_gen) == 80);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, total_granules) == 104);
const _: () = assert!(offset_of!(CSiftScopePlanSynopsis, median_key_rows) == 120);

/// Mirror of `SiftScopeL2Root` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeL2Root {
    pub key: i64,
    pub row_count: u64,
    pub _rest: [u8; 88],
}
const _: () = assert!(size_of::<CSiftScopeL2Root>() == 104);

/// Mirror of `SiftScopeRouter` (40 bytes: `SiftScopeReadMask` at 0..24 + tail).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRouter {
    pub n: u32,
    pub _pad0: u32,
    pub want: *const u64,
    pub kept: u64,
    pub _rest: [u8; 16],
}
const _: () = assert!(size_of::<CSiftScopeRouter>() == 40);
const _: () = assert!(offset_of!(CSiftScopeRouter, kept) == 16);

/// Mirror of `SiftExcEntry` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftExcEntry {
    pub _pad0: [u8; 7],
    pub reserved: u8,
}
const _: () = assert!(size_of::<CSiftExcEntry>() == 8);

/// Mirror of `SiftExcReader` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftExcReader {
    pub _pad0: [u8; 88],
    pub entries: *const CSiftExcEntry,
    pub _pad1: [u8; 16],
    pub n_entries: u32,
    pub _pad2: [u8; 12],
}
const _: () = assert!(size_of::<CSiftExcReader>() == 128);
const _: () = assert!(offset_of!(CSiftExcReader, entries) == 88);
const _: () = assert!(offset_of!(CSiftExcReader, n_entries) == 112);

/// Mirror of `JpathKey` for shared and local JSONB path coverage caches.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct JpathKey {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_bytes: u64,
    pub first_part_gen: u64,
    pub limit_bits: u64,
    pub l0_hash: u64,
    pub mask: [u64; JPATH_MASK_WORDS],
    pub first_header_blk: u32,
    pub snap_xmin: u32,
    pub snap_xmax: u32,
    pub snap_curcid: u32,
    pub schema_hash: u32,
    pub npartitions: u32,
    pub total_parts: u32,
    pub is_table: bool,
    pub has_limit: bool,
    pub has_l0: bool,
    pub _pad1: u8,
    pub strict_leaf1: u16,
    pub _pad2: u16,
}

impl Default for JpathKey {
    fn default() -> Self {
        Self {
            locator: CRelFileLocator::default(),
            _pad0: 0,
            manifest_version: 0,
            total_rows: 0,
            total_bytes: 0,
            first_part_gen: 0,
            limit_bits: 0,
            l0_hash: 0,
            mask: [0; JPATH_MASK_WORDS],
            first_header_blk: 0,
            snap_xmin: 0,
            snap_xmax: 0,
            snap_curcid: 0,
            schema_hash: 0,
            npartitions: 0,
            total_parts: 0,
            is_table: false,
            has_limit: false,
            has_l0: false,
            _pad1: 0,
            strict_leaf1: 0,
            _pad2: 0,
        }
    }
}

/// Shared memory slot for JSONB path coverage seqlock table.
#[repr(C)]
#[derive(Debug)]
pub struct JpathShmSlot {
    pub seq: AtomicU32,
    pub covered: bool,
    pub _pad: [u8; 3],
    pub key: JpathKey,
}

/// Shared memory table for JSONB path coverage cache.
#[repr(C)]
#[derive(Debug)]
pub struct JpathShm {
    pub next_victim: AtomicU32,
    pub _pad: u32,
    pub slots: [JpathShmSlot; JPATH_CACHE_SLOTS],
}

unsafe extern "C" {
    pub(crate) fn sift_store_pg_op(
        op: c_int,
        a: *mut CStorePgOp,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2_rel_hash(rel: *mut c_void) -> u32;
}

/// Invokes a C PG leaf op directly inside `SIFT_HOST_TRY`.
pub(crate) fn store_op_c(op: c_int, a: &mut CStorePgOp) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_store_pg_op` wraps all throwing PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_store_pg_op(op, a, &mut eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, &eb))
    }
}

/// Dispatches a store op in Rust (`op_dispatch`) or falls back to C `sift_store_pg_op`.
pub(crate) fn store_op(op: c_int, a: &mut CStorePgOp) -> Result<(), SiftError> {
    super::op_dispatch::dispatch_store_op(op, a)
}

/// Helper to run a fallible store closure and raise any error cleanly via PG.
pub(crate) fn run_store<T>(
    rel: *mut c_void,
    default: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    run_pg_out(rel, default, f)
}

/// Pure bit-set helper matching `sift_cd_att_bit` (`src/core/f2/col_delta/col_delta.h`).
#[inline]
pub(crate) fn cd_att_bit(attno: i16) -> u64 {
    1u64 << ((attno as u32) & 63)
}

/// Pure helper matching `sift_f2_path_tag_exact`.
#[inline]
pub(crate) fn path_tag_exact(tag: u8) -> bool {
    tag == 0 || tag == 1 || tag == 2
}

/// Pure helper matching `sift_partentry_disk_tail_blk`.
#[inline]
pub(crate) fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32 {
    if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
        e.l0_slab_blk
    } else {
        PG_INVALID_BLOCK
    }
}

/// Pure helper matching `sift_scan_mask_empty`.
#[inline]
pub(crate) fn scan_mask_empty(mask: &[u64], n: usize) -> bool {
    let words = n.div_ceil(64);
    mask.iter().take(words).all(|&w| w == 0)
}

/// Pure helper matching `sift_scan_mask_intersect`.
#[inline]
pub(crate) fn scan_mask_intersect(src: *const u64, dst: &mut [u64], n: usize) {
    if src.is_null() {
        return;
    }
    let words = n.div_ceil(64);
    // SAFETY: `src` holds at least `words` readable `u64` words.
    let s = unsafe { crate::guard::opt_slice(src, words) };
    for (d, &m) in dst.iter_mut().take(words).zip(s) {
        *d &= m;
    }
}

/// RAII guard for a PG `MemoryContext` that deletes it on drop unless disarmed.
pub(crate) struct StoreMcxtGuard {
    pub cx: *mut c_void,
    pub prev: *mut c_void,
}

impl StoreMcxtGuard {
    fn create(
        kind: c_int,
        parent: *mut c_void,
        name: &'static core::ffi::CStr,
    ) -> Result<Self, SiftError> {
        let mut op = CStorePgOp {
            n0: kind,
            p0: parent,
            p2: name.as_ptr().cast_mut().cast(),
            ..Default::default()
        };
        store_op(7, &mut op)?;
        Ok(Self {
            cx: op.p1,
            prev: core::ptr::null_mut(),
        })
    }

    pub(crate) fn new_allocset(
        parent: *mut c_void,
        name: &'static core::ffi::CStr,
    ) -> Result<Self, SiftError> {
        Self::create(0, parent, name)
    }

    pub(crate) fn new_small(
        parent: *mut c_void,
        name: &'static core::ffi::CStr,
    ) -> Result<Self, SiftError> {
        Self::create(1, parent, name)
    }

    pub(crate) fn switch_to(&mut self) -> Result<(), SiftError> {
        let mut op = CStorePgOp {
            n0: 7,
            p0: self.cx,
            ..Default::default()
        };
        store_op(7, &mut op)?;
        self.prev = op.p1;
        Ok(())
    }

    pub(crate) fn restore(&mut self) {
        if !self.prev.is_null() {
            let mut op = CStorePgOp {
                n0: 7,
                p0: self.prev,
                ..Default::default()
            };
            let _ = store_op(7, &mut op);
            self.prev = core::ptr::null_mut();
        }
    }

    pub(crate) fn disarm(&mut self) -> *mut c_void {
        self.restore();
        let c = self.cx;
        self.cx = core::ptr::null_mut();
        c
    }
}

impl Drop for StoreMcxtGuard {
    fn drop(&mut self) {
        self.restore();
        if !self.cx.is_null() {
            let mut op = CStorePgOp {
                n0: 5,
                p0: self.cx,
                ..Default::default()
            };
            let _ = store_op(7, &mut op);
        }
    }
}

/// Helper to allocate zeroed memory in `cx` (null = CurrentMemoryContext).
pub(crate) fn pg_alloc0(cx: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 2,
        p0: cx,
        u0: bytes.max(1) as u64,
        ..Default::default()
    };
    store_op(7, &mut op)?;
    Ok(op.p1)
}

/// Helper to allocate uninitialized memory in `cx` (null = CurrentMemoryContext).
pub(crate) fn pg_alloc(cx: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 3,
        p0: cx,
        u0: bytes.max(1) as u64,
        ..Default::default()
    };
    store_op(7, &mut op)?;
    Ok(op.p1)
}

/// Helper to allocate huge memory in `cx`.
pub(crate) fn pg_alloc_huge(cx: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 4,
        p0: cx,
        u0: bytes.max(1) as u64,
        ..Default::default()
    };
    store_op(7, &mut op)?;
    Ok(op.p1)
}

/// Helper to `pfree` a PG allocation.
pub(crate) fn pg_free(p: *mut c_void) {
    if !p.is_null() {
        let mut op = CStorePgOp {
            n0: 9,
            p0: p,
            ..Default::default()
        };
        let _ = store_op(7, &mut op);
    }
}

/// Helper to switch `CurrentMemoryContext` and return the previous one.
pub(crate) fn pg_mcxt_switch(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 7,
        p0: cx,
        ..Default::default()
    };
    store_op(7, &mut op)?;
    Ok(op.p1)
}

/// Helper to call `CHECK_FOR_INTERRUPTS()`.
pub(crate) fn pg_check_interrupts() -> Result<(), SiftError> {
    let mut op = CStorePgOp {
        n0: 10,
        ..Default::default()
    };
    store_op(7, &mut op)
}

/// Helper to read `CGranuleDesc` array element `g` from `pin.gdir`.
#[inline]
pub(crate) unsafe fn pin_gdir(pin: *const CSiftF2PartPin, g: u32) -> *const CGranuleDesc {
    // SAFETY: caller ensures `pin` is valid and `g < ngranules`.
    unsafe { (*pin).gdir.cast::<CGranuleDesc>().add(g as usize) }
}

/// Helper to read `SiftF2GranOffer` size check.
const _: () = assert!(size_of::<CSiftF2GranOffer>() == 168);
const _: () = assert!(size_of::<CSiftF2Batch>() == 88);
