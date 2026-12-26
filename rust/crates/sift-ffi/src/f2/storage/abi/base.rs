//! Shared C-ABI struct mirrors and thin `SIFT_HOST_TRY`-guarded PostgreSQL
//! runtime hook declarations for `f2d_storage_ffi`.
//!
//! Every struct size and field offset is verified at compile time with
//! `StaticAssertDecl` in `src/col/f2/f2d_pg_hooks.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
pub use sift_abi::format::{
    SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_UNFROZEN,
};
pub use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};

use sift_abi::HostMemCtx;

use crate::c_host::{sift_host_alloc, sift_host_free};

// BLCKSZ - SizeOfPageHeaderData - sizeof(SiftPageOpaqueData)

pub use crate::f2::storage::abi::consts::{
    SIFT_CHINT_AUTO, SIFT_CHINT_BOOL, SIFT_CHINT_INTERVAL, SIFT_CHINT_NUM64, SIFT_CHINT_NUM128,
    SIFT_CHINT_UUID, SIFT_CHINT_VIEW,
};

pub use crate::f2::storage::abi::consts::{SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT};

pub use crate::f2::consts::SIFT_SEC_FLAG_REQUIRED;

pub use crate::f2::consts::SIFT_SEC_FLAG_INLINE;

pub use crate::f2::consts::SIFT_SEC_FLAG_COMPRESSED;

pub use crate::f2::consts::SIFT_SEC_FLAG_NO_CRC;

pub use crate::f2::consts::SIFT_SEC_FLAG_BLOCKED;

pub use crate::abi::consts::{SEC_GRANULES, SEC_TID_HASH, SEC_TID_INDEX};
pub use crate::f2::consts::{
    SEC_DERIVED_LIST, SEC_DYN_JSONB, SEC_PREAGG, SEC_PREAGG_ROLLUP, SEC_RANGE_ZONES,
    SEC_SKIP_INDEX, SEC_VARIANT_EXC, SEC_ZONES,
};

pub use crate::f2::consts::SEC_COMPACT_SOURCE_GENS;

pub use crate::f2::consts::{
    SEC_AGG_TOTALS, SEC_GRANULE_SOURCE_GENS, SEC_LOOKUP_DEPS, SEC_MERGEABLE_STATS, SEC_TIME_DAYMASK,
};

pub use crate::f2::consts::{SEC_GRANULE_STATE, SEC_PREAGG_CELL_COUNTS};

pub use sift_pg_col::host::types::{
    CColIn, CColPred, CColPromo, CColValue, CDictEnc, CDvXmaxEntry, CGranuleDesc, CPartBuf,
    CPartDesc, CPartHeaderData, CRangeZone, CRowVer, CSecDirEntry, CVariantExcSummary,
};

/// C-ABI mirror of `SiftExtent` (8 bytes).
pub use sift_abi::ffi::CSiftExtent as CExtent;

pub use sift_abi::ffi::CRelFileLocator;

pub type CSecFillFn =
    Option<unsafe extern "C" fn(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void)>;

/// C-ABI mirror of `SiftSecInput` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCrcSecInput {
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

pub use crate::f2::storage::granule::part::CPartDict;

/// C-ABI mirror of `SiftColDeltaPatch` (16 bytes).
pub use crate::abi::sift_types::CSiftColDeltaPatch as CColDeltaPatch;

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

/// C-ABI mirror of `SiftDvGran` (40 bytes).
pub use crate::f2::storage::l0::delvec::CDvGran;

/// C-ABI mirror of `SiftDv` (48 bytes).
pub use crate::f2::storage::l0::delvec::CDv;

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

const _: () = assert!(core::mem::size_of::<CPartBuf>() == 24);
const _: () = assert!(core::mem::size_of::<CExtent>() == 8);
const _: () = assert!(core::mem::size_of::<CRelFileLocator>() == 12);
const _: () = assert!(core::mem::size_of::<CSecDirEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CCrcSecInput>() == 48);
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

pub use crate::f2::storage::build::hooks::{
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

pub use crate::f2::storage::build::hooks_c::{
    sift_f2d_cache_adopt_and_commit, sift_f2d_col_def_is_net_or_usable, sift_f2d_col_def_store,
    sift_f2d_col_def_type, sift_f2d_current_mcxt, sift_f2d_daymask_open_into, sift_f2d_dict_code,
    sift_f2d_dv_cursor_find, sift_f2d_dv_cursor_init, sift_f2d_ensure_gstate_compat_try,
    sift_f2d_mcxt_switch, sift_f2d_meta_read_f2, sift_f2d_part_classify_exc_try,
    sift_f2d_pdel_idx_has, sift_f2d_pdel_idx_may_hit, sift_f2d_pin_open_scan_try,
    sift_f2d_pin_sync_growth, sift_f2d_xid_cache_snap_type, sift_f2d_xid_horizon_value,
};

pub use crate::f2::storage::root::stor_pg::{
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
    unsafe { crate::f2::storage::common::pg_mcxt_delete(cx.cast()) };
}

/// Resets a PostgreSQL `MemoryContext` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn sift_f2d_mcxt_reset(cx: *mut HostMemCtx) {
    // SAFETY: delegates to canonical `sift_host_pg_mcxt_reset`.
    unsafe { crate::f2::storage::common::pg_mcxt_reset(cx.cast()) };
}
