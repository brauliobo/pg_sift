//! Shared C-ABI struct mirrors and thin `SIFT_HOST_TRY`-guarded PostgreSQL
//! runtime hook declarations for `f2d_storage_ffi`.
//!
//! Every struct size and field offset is verified at compile time with
//! `StaticAssertDecl` in `src/col/f2/f2d_pg_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
pub use sift_abi::format::{
    SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_UNFROZEN,
};
pub use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};

// BLCKSZ - SizeOfPageHeaderData - sizeof(SiftPageOpaqueData)

pub const SIFT_CHINT_AUTO: u8 = 0;
pub const SIFT_CHINT_NUM64: u8 = 1;
pub const SIFT_CHINT_NUM128: u8 = 2;
pub const SIFT_CHINT_UUID: u8 = 3;
pub const SIFT_CHINT_INTERVAL: u8 = 4;
pub const SIFT_CHINT_BOOL: u8 = 5;
pub const SIFT_CHINT_VIEW: u8 = 6;

pub const SIFT_GDESC_ALL_FROZEN: u16 = 1 << 0;
pub const SIFT_GDESC_SINGLE_XACT: u16 = 1 << 4;

pub const SIFT_SEC_FLAG_REQUIRED: u16 = sift_f2_wire::tags::SIFT_SEC_FLAG_REQUIRED;
pub const SIFT_SEC_FLAG_INLINE: u16 = sift_f2_wire::tags::SIFT_SEC_FLAG_INLINE;
pub const SIFT_SEC_FLAG_COMPRESSED: u16 = sift_f2_wire::tags::SIFT_SEC_FLAG_COMPRESSED;
pub const SIFT_SEC_FLAG_NO_CRC: u16 = sift_f2_wire::tags::SIFT_SEC_FLAG_NO_CRC;
pub const SIFT_SEC_FLAG_BLOCKED: u16 = sift_f2_wire::tags::SIFT_SEC_FLAG_BLOCKED;

pub const SEC_GRANULES: u16 = sift_f2_wire::tags::SiftSectionTag::SecGranules as u16;
pub const SEC_ZONES: u16 = sift_f2_wire::tags::SiftSectionTag::SecZones as u16;
pub const SEC_TID_INDEX: u16 = sift_f2_wire::tags::SiftSectionTag::SecTidIndex as u16;
pub const SEC_VARIANT_EXC: u16 = sift_f2_wire::tags::SiftSectionTag::SecVariantExc as u16;
pub const SEC_SKIP_INDEX: u16 = sift_f2_wire::tags::SiftSectionTag::SecSkipIndex as u16;
pub const SEC_TID_HASH: u16 = sift_f2_wire::tags::SiftSectionTag::SecTidHash as u16;
pub const SEC_RANGE_ZONES: u16 = sift_f2_wire::tags::SiftSectionTag::SecRangeZones as u16;
pub const SEC_PREAGG: u16 = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
pub const SEC_PREAGG_ROLLUP: u16 = sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16;
pub const SEC_DERIVED_LIST: u16 = sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16;
pub const SEC_DYN_JSONB: u16 = sift_f2_wire::tags::SiftSectionTag::SecDynJsonb as u16;
pub const SEC_COMPACT_SOURCE_GENS: u16 =
    sift_f2_wire::tags::SiftSectionTag::SecCompactSourceGens as u16;
pub const SEC_GRANULE_SOURCE_GENS: u16 =
    sift_f2_wire::tags::SiftSectionTag::SecGranuleSourceGens as u16;
pub const SEC_TIME_DAYMASK: u16 = sift_f2_wire::tags::SiftSectionTag::SecTimeDaymask as u16;
pub const SEC_AGG_TOTALS: u16 = sift_f2_wire::tags::SiftSectionTag::SecAggTotals as u16;
pub const SEC_LOOKUP_DEPS: u16 = sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16;
pub const SEC_MERGEABLE_STATS: u16 = sift_f2_wire::tags::SiftSectionTag::SecMergeableStats as u16;
pub const SEC_PREAGG_CELL_COUNTS: u16 =
    sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16;
pub const SEC_GRANULE_STATE: u16 = sift_f2_wire::tags::SiftSectionTag::SecGranuleState as u16;

/// C-ABI mirror of `SiftPartBuf` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}

/// C-ABI mirror of `SiftExtent` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CExtent {
    pub start: u32,
    pub nblocks: u32,
}

pub use sift_abi::ffi::CRelFileLocator;

/// C-ABI mirror of `SiftSecDirEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}

pub type CSecFillFn =
    Option<unsafe extern "C" fn(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void)>;

/// C-ABI mirror of `SiftSecInput` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSecInput {
    pub tag: u16,
    pub flags: u16,
    pub pad: u32,
    pub data: *const c_void,
    pub len: u64,
    pub crc32c: u32,
    pub pad2: u32,
    pub fill: CSecFillFn,
    pub fill_arg: *mut c_void,
}

/// C-ABI mirror of `SiftPartHeaderData` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartHeaderData {
    pub magic: u32,
    pub version: u16,
    pub nsec: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u16,
    pub ncols: u16,
    pub nrows: u64,
    pub stream_bytes: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub total_extents: u32,
    pub ninline_extents: u32,
    pub extlist_blk: u32,
    pub inline_meta_off: u32,
    pub inline_meta_len: u32,
    pub secdir_off: u32,
    pub extents_off: u32,
    pub fmt21_flags: u32,
}

/// C-ABI mirror of `SiftPartDesc` (312 bytes; opaque tail beyond known fields).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDesc {
    pub part_gen: u64,
    pub level: u16,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub _rest: [u8; 312 - 64],
}

/// C-ABI mirror of `SiftGranuleDesc` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleDesc {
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

/// C-ABI mirror of `SiftPackedSlot` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPackedSlot {
    pub part_gen: u64,
    pub part_id: u32,
    pub off: u16,
    pub len: u16,
}

/// C-ABI mirror of `SiftPackItem` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPackItem {
    pub part_gen: u64,
    pub part_id: u32,
    pub _pad0: u32,
    pub image: *const c_char,
    pub len: u16,
    pub _pad1: [u8; 6],
}

/// C-ABI mirror of `SiftColIn` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColIn {
    pub kind: i32,
    pub _pad0: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub _pad1: u8,
    pub scale: i8,
    pub _pad2: u8,
    pub group1: u16,
    pub _pad3: u16,
    pub eoff: *const u32,
    pub _res0: *const c_void,
    pub _res1: *const c_void,
    pub dcode: *const u32,
    pub pdict: *const CDictEnc,
    pub astext: bool,
    pub _tail: [u8; 15],
}

/// C-ABI mirror of `SiftPartDict` (`src/col/granule/granule.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDict {
    pub col: u16,
    pub kind: u8,
    pub _pad: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}

/// C-ABI mirror of `SiftDictEnc` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictEnc {
    pub n: u32,
    pub _pad: u32,
    pub p: *const *const c_char,
    pub len: *const u32,
    pub row_codes: *const u32,
    pub _tail: *const c_void,
}

/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColPromo {
    pub _head: u16,
    pub kind: u8,
    pub _b3: u8,
    pub _b4: u8,
    pub orig_tag: u8,
    pub _tail: u16,
}

/// C-ABI mirror of `SiftColDeltaPatch` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_bits: u64,
}

/// C-ABI mirror of `SiftVariantExcSummary` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftRangeZone` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRangeZone {
    pub granule: u32,
    pub col: i32,
    pub type_oid: u32,
    pub nvalues: u32,
    pub min: [i64; 2],
    pub max: [i64; 2],
}

/// C-ABI mirror of `SiftVisStats` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVisStats {
    pub parts_clean: u32,
    pub parts_settled_dv: u32,
    pub granules_settled: u32,
    pub granules_per_row: u32,
    pub rows_checked: u64,
}

/// C-ABI mirror of `SiftPendDelRec` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftRowVer` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

/// C-ABI mirror of `SiftDvXmaxEntry` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvXmaxEntry {
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftDvGran` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvGran {
    pub granule_id: u32,
    pub _pad0: u32,
    pub ndead: u32,
    pub _pad1: [u8; 20],
    pub xid_max: u64,
}

/// C-ABI mirror of `SiftDv` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDv {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub ndirty: u32,
    pub stream_flags: u16,
    pub _pad0: [u8; 6],
    pub stream_xid_max: u64,
    pub gran: *mut CDvGran,
}

/// C-ABI mirror of `SiftDictPredCache` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictPredCache {
    pub _head: [u8; 24],
    pub nwords64: u32,
    pub _pad: u32,
    pub bits: *const u64,
    pub maybe_bits: *const u64,
}

/// C-ABI mirror of `SiftBlockedSecStats` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlockedSecStats {
    pub blocks_decoded: u64,
    pub bytes_decoded: u64,
    pub comp_bytes_read: u64,
    pub dir_opens: u64,
    pub cache_hits: u64,
}

/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub r#type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}

/// C-ABI mirror of `SiftColValue` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColValue {
    pub v_bits: u64,
    pub len: u32,
    pub _pad: u32,
    pub _rest: [u8; 32],
}

impl CColValue {
    #[inline]
    pub const fn is_null(&self) -> bool {
        self._rest[8] != 0
    }

    #[inline]
    pub const fn i64_val(&self) -> i64 {
        self.v_bits as i64
    }

    #[inline]
    pub fn from_i64(val: i64, isnull: bool) -> Self {
        let mut rest = [0u8; 32];
        rest[8] = u8::from(isnull);
        Self {
            v_bits: val as u64,
            len: 0,
            _pad: 0,
            _rest: rest,
        }
    }

    #[inline]
    pub fn from_str_ptr(p: *const c_char, len: u32, isnull: bool) -> Self {
        let mut rest = [0u8; 32];
        rest[8] = u8::from(isnull);
        Self {
            v_bits: p as usize as u64,
            len,
            _pad: 0,
            _rest: rest,
        }
    }
}

/// C-ABI mirror of `SiftColPred` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColPred {
    pub col: i32,
    pub op: i32,
    pub nvals: i32,
    pub _pad0: u32,
    pub vals: *const CColValue,
    pub collid: u32,
    pub exc_pass: bool,
    pub _pad1: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CPartBuf>() == 24);
const _: () = assert!(core::mem::size_of::<CExtent>() == 8);
const _: () = assert!(core::mem::size_of::<CRelFileLocator>() == 12);
const _: () = assert!(core::mem::size_of::<CSecDirEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CSecInput>() == 48);
const _: () = assert!(core::mem::size_of::<CPartHeaderData>() == 104);
const _: () = assert!(core::mem::size_of::<CPartDesc>() == 312);
const _: () = assert!(core::mem::size_of::<CGranuleDesc>() == 64);
const _: () = assert!(core::mem::size_of::<CPackedSlot>() == 16);
const _: () = assert!(core::mem::size_of::<CPackItem>() == 32);
const _: () = assert!(core::mem::size_of::<CColIn>() == 120);
const _: () = assert!(core::mem::size_of::<CPartDict>() == 40);
const _: () = assert!(core::mem::size_of::<CDictEnc>() == 40);
const _: () = assert!(core::mem::size_of::<CColPromo>() == 8);
const _: () = assert!(core::mem::size_of::<CColDeltaPatch>() == 16);
const _: () = assert!(core::mem::size_of::<CVariantExcSummary>() == 16);
const _: () = assert!(core::mem::size_of::<CRangeZone>() == 48);
const _: () = assert!(core::mem::size_of::<CVisStats>() == 24);
const _: () = assert!(core::mem::size_of::<CPendDelRec>() == 16);
const _: () = assert!(core::mem::size_of::<CRowVer>() == 8);
const _: () = assert!(core::mem::size_of::<CDvXmaxEntry>() == 8);
const _: () = assert!(core::mem::size_of::<CDvGran>() == 40);
const _: () = assert!(core::mem::size_of::<CDv>() == 48);
const _: () = assert!(core::mem::size_of::<CDictPredCache>() == 48);
const _: () = assert!(core::mem::size_of::<CBlockedSecStats>() == 40);
const _: () = assert!(core::mem::size_of::<CColValue>() == 48);
const _: () = assert!(core::mem::size_of::<CColPred>() == 32);

/// Allocates `bytes` (at least 1) in `cx` (or `CurrentMemoryContext` when null) via `sift_host_alloc`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub(crate) unsafe fn pg_alloc(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    // SAFETY: `sift_host_alloc` is `SIFT_HOST_TRY`-guarded and accepts null `err`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, ptr::null_mut()) }
        .cast::<u8>()
}

/// Frees a PG-allocated pointer (no-op when null).
///
/// # Safety
/// `p` must be null or allocated in a PG `MemoryContext`.
#[inline]
pub(crate) unsafe fn pg_free(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` was allocated by PG.
        unsafe { sift_host_free(p) };
    }
}

pub use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_aux_bloom_ok, sift_f2d_aux_skip_budget, sift_f2d_aux_skip_caps,
    sift_f2d_aux_trigram_ok, sift_f2d_cache_room, sift_f2d_collation_undecided,
    sift_f2d_colz_available, sift_f2d_colz_bound, sift_f2d_colz_compress, sift_f2d_colz_decompress,
    sift_f2d_colz_decompress_prefix, sift_f2d_dv_granule, sift_f2d_dv_read_try,
    sift_f2d_hash_bytes_ext, sift_f2d_limit_skip_off_max, sift_f2d_page_init_packed,
    sift_f2d_page_seal_used, sift_f2d_part_buf_append_try, sift_f2d_part_granule_dir_try,
    sift_f2d_part_open_desc_try, sift_f2d_part_read_bytes_try, sift_f2d_part_read_sec_bytes_try,
    sift_f2d_part_read_sec_kept_try, sift_f2d_part_read_sec_try, sift_f2d_part_read_tids_try,
    sift_f2d_part_read_vers_try, sift_f2d_part_section, sift_f2d_pdel_idx_build,
    sift_f2d_pin_granule_tids_try, sift_f2d_point_dir_open_try, sift_f2d_read_next_fxid,
    sift_f2d_undecided, sift_f2d_xid_cache_init, sift_f2d_xid_fxid_at, sift_f2d_xid_horizon_status,
};

pub use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{
    sift_f2d_cache_adopt_and_commit, sift_f2d_col_def_is_net_or_usable, sift_f2d_col_def_store,
    sift_f2d_col_def_type, sift_f2d_current_mcxt, sift_f2d_daymask_open_into, sift_f2d_dict_code,
    sift_f2d_dv_cursor_find, sift_f2d_dv_cursor_init, sift_f2d_ensure_gstate_compat_try,
    sift_f2d_mcxt_switch, sift_f2d_meta_read_f2, sift_f2d_part_classify_exc_try,
    sift_f2d_pdel_idx_has, sift_f2d_pdel_idx_may_hit, sift_f2d_pin_open_scan_try,
    sift_f2d_pin_sync_growth, sift_f2d_xid_cache_snap_type, sift_f2d_xid_horizon_value,
};

pub use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_alloc_huge, sift_f2d_cache_stats_zone, sift_f2d_dyn_deserialize_in_try,
    sift_f2d_format_version, sift_f2d_fsm_release_try, sift_f2d_mcxt_create,
    sift_f2d_meta_upgrade_minor_try, sift_f2d_pglz_compress, sift_f2d_pglz_decompress,
    sift_f2d_pred_i64_set_try, sift_f2d_range_zone_read_try, sift_f2d_register_preferred_cbs,
    sift_f2d_rel_locator, sift_f2d_rel_nblocks, sift_f2d_repalloc_huge, sift_f2d_snap_info,
    sift_f2d_top_xact_mcxt, sift_f2d_xid_snapshot_sees, sift_f2d_xid_visible_cached,
    sift_f2d_xlog_write_packed_try,
};

/// Deletes a PostgreSQL `MemoryContext` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn sift_f2d_mcxt_delete(cx: *mut HostMemCtx) {
    // SAFETY: delegates to canonical `sift_host_pg_mcxt_delete`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_delete(cx.cast()) };
}

/// Resets a PostgreSQL `MemoryContext` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn sift_f2d_mcxt_reset(cx: *mut HostMemCtx) {
    // SAFETY: delegates to canonical `sift_host_pg_mcxt_reset`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_reset(cx.cast()) };
}
