//! Shared helpers, stats, and phase-visit constants for `f2::preagg`.

pub(crate) use crate::f2::consts::{
    F2C_PV_ELIDE, F2C_PV_ELIDE_CHILDREN, F2C_PV_ELIDE_GRANULE, F2C_PV_ELIDE_GROUP_END,
    F2C_PV_ELIDE_SAME_REFS, F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT,
    F2C_PV_LDEP_MAP_HASH, F2C_PV_LDEP_RANGE_OVERLAP, F2C_PV_LDEP_SORT_UNIQUE,
    F2C_PV_LDEP_V2_CONTAINS, F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_V2_POOLED_VAL,
    F2C_PV_LDEP_V2_VALIDATE, F2C_PV_LDEP_VEC_PUSH, F2C_PV_SOA_BINS_PICK, F2C_PV_SOA_BINS_TRACK,
    F2C_PV_SOA_PACK_BINS, F2C_PV_SOA_PACK_FACT, F2C_PV_SOA_PUT_MEAS_HEAD,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2::consts::{
    F2C_PV_SOA_GET_MEAS_HEAD, F2C_PV_SOA_UNPACK_BINS, F2C_PV_SOA_UNPACK_FACT,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

/// Converts a failed host callback `(SiftStatus, SiftErrBuf)` into a typed `SiftError`.
pub(crate) fn host_err_from_buf(
    st: sift_abi::SiftStatus,
    eb: &sift_abi::SiftErrBuf,
) -> sift_host::SiftError {
    let n = (eb.msg_len as usize).min(eb.msg.len());
    let msg = core::str::from_utf8(&eb.msg[..n])
        .unwrap_or("host callback error")
        .to_owned();
    if st == sift_abi::SiftStatus::ErrCorruptIndex {
        sift_host::SiftError::CorruptIndex {
            msg,
            detail: String::new(),
        }
    } else {
        sift_host::SiftError::InvalidParam { msg }
    }
}

/// Copies an unaligned POD value `T` from raw bytes.
///
/// # Safety
/// `src` must be valid for `size_of::<T>()` readable bytes.
#[inline]
pub(crate) unsafe fn read_pod<T: Default>(src: *const u8) -> T {
    let mut out = T::default();
    // SAFETY: caller guarantees `src` covers `size_of::<T>()` readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(src, (&raw mut out).cast::<u8>(), size_of::<T>());
    }
    out
}

/// Copies `hdr` to the start of `buf` and returns a mutable slice of `count` trailing `T` elements.
///
/// # Safety
/// `buf` must hold `size_of::<H>() + count * size_of::<T>()` writable bytes, and `buf + size_of::<H>()`
/// must be properly aligned for `T`.
#[inline]
pub(crate) unsafe fn write_pod_and_tail<'a, H, T>(
    buf: *mut u8,
    hdr: &H,
    count: usize,
) -> &'a mut [T] {
    // SAFETY: caller guarantees `buf` holds the header and `count` aligned `T` elements.
    unsafe {
        ptr::copy_nonoverlapping(core::ptr::from_ref(hdr).cast::<u8>(), buf, size_of::<H>());
        slice::from_raw_parts_mut(buf.add(size_of::<H>()).cast::<T>(), count)
    }
}

/// Inserts non-zero hash `h | 1` into open-addressed power-of-two table `seen`.
/// Returns `true` if the hash was newly inserted.
#[inline]
pub(crate) fn hash_insert_unique(seen: &mut [u64], mut h: u64) -> bool {
    h |= 1;
    let mask = seen.len() - 1;
    let mut at = (h as usize) & mask;
    while seen[at] != 0 && seen[at] != h {
        at = (at + 1) & mask;
    }
    if seen[at] == 0 {
        seen[at] = h;
        true
    } else {
        false
    }
}

/// Returns a slice from a raw pointer when `len > 0` and non-null, otherwise an empty slice.
///
/// # Safety
/// When `len > 0` and `ptr` is non-null, `ptr` must cover `len` valid elements.
#[inline]
pub(crate) unsafe fn raw_slice_or_empty<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    {
        // SAFETY: caller guarantees `ptr` covers `len` readable elements.
        unsafe { crate::guard::opt_slice(ptr, len) }
    }
}

/// Returns a mutable slice from a raw pointer when `len > 0` and non-null, otherwise empty.
///
/// # Safety
/// When `len > 0` and `ptr` is non-null, `ptr` must cover `len` uniquely owned writable elements.
#[inline]
pub(crate) unsafe fn raw_slice_mut_or_empty<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    {
        // SAFETY: caller guarantees `ptr` covers `len` writable elements.
        unsafe { crate::guard::opt_slice_mut(ptr, len) }
    }
}

/// Reads an unaligned POD value `T` from a `*const c_void` section buffer when `len >= size_of::<T>()`.
///
/// # Safety
/// When `sec` is non-null, it must cover `len` readable bytes.
#[inline]
pub(crate) unsafe fn read_sec_pod<T: Default>(sec: *const c_void, len: u64) -> Option<T> {
    if sec.is_null() || (len as usize) < size_of::<T>() {
        return None;
    }
    // SAFETY: `sec` is non-null and holds at least `size_of::<T>()` readable bytes.
    Some(unsafe { read_pod(sec.cast::<u8>()) })
}

#[cfg(feature = "testing")]
/// C-ABI mirror of `SiftPreaggRefreshStats` in `src/col/f2/preagg/stats_test.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggRefreshStats {
    pub base_granules_decoded: i64,
    pub summary_granules_reused: i64,
    pub lookup_exact_matches: i64,
    pub summary_only_compaction_merges: i64,
    pub payload_bytes_written: i64,
    pub dict_reverse_lookups: i64,
    pub pred_measure_decodes_skipped: i64,
    pub pred_measure_decodes_unnecessary: i64,
    pub prior_payload_opens: i64,
    pub base_rows_rescanned: i64,
    pub dep_postings_decoded: i64,
    pub logical_slices_changed: i64,
    pub intermediate_cube_remaps: i64,
    pub contrib_children_merged: i64,
    pub contrib_tree_fallbacks: i64,
    pub unchanged_payload_bytes_rewritten: i64,
    pub blocks_read: i64,
    pub blocks_pruned: i64,
    pub stream_bytes_decoded: i64,
    pub svec_dict32_batches: i64,
    pub raw_cube_reads: i64,
    pub deps_sec_validations: i64,
    pub rdep_payload_evals: i64,
    pub rdep_parts_written: i64,
}

#[cfg(feature = "testing")]
/// C-ABI mirror of `SiftPreaggReadStats` in `src/core/reads.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggReadStats {
    pub source_traversals: u64,
    pub gran_reads: u64,
    pub payload_cache_hits: u64,
    pub cell_allocs: u64,
    pub cell_borrows: u64,
    pub fold_scratch_allocs: u64,
    pub whole_part_folds: u64,
    pub lookup_qual_parses: u64,
    pub lookup_qual_hits: u64,
    pub stored_opens: u64,
    pub stored_reuses: u64,
    pub shared_pass_hits: u64,
    pub shared_dim_hits: u64,
    pub shared_dist_hits: u64,
    pub shared_comp_hits: u64,
    pub cell_pass_evals: u64,
    pub worker_reduced_cells: u64,
    pub worker_reduced_groups: u64,
    pub spine_probe_hits: u64,
    pub spine_probe_misses: u64,
    pub rank_sort_skips: u64,
    pub soa_cells_decoded: u64,
    pub rollup_priced: u64,
    pub rollup_priced_pages: u64,
}

#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggRefreshStats>() == 24 * 8);
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggReadStats>() == 24 * 8);

unsafe extern "C" {
    pub(crate) static sift_format_version: c_int;
    pub(crate) static sift_format_write_ceiling: c_int;
    pub(crate) static sift_format_24_compat: c_int;

    #[cfg(feature = "testing")]
    pub(crate) static mut sift_preagg_refresh_stats: SiftPreaggRefreshStats;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_preagg_read_stats: SiftPreaggReadStats;
    pub fn sift_f2c_phase_visit(which: c_int);
}

#[cfg(feature = "testing")]
#[inline]
pub(crate) fn f2c_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2c_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
pub(crate) fn f2c_phase_visit(_which: c_int) {}

/// Returns true iff Format 2.4+ extended writes (such as PAG2 v9 seek blocks) are enabled.
#[inline]
pub(crate) fn format_24_ext_write_allowed() -> bool {
    // SAFETY: PostgreSQL GUC ints initialized at extension load and read-only during queries.
    unsafe {
        sift_format_version >= 4 && sift_format_write_ceiling >= 4 && sift_format_24_compat >= 1
    }
}

/// Converts between two identical-size `#[repr(C)]` mirrors of the same C struct without `transmute`.
///
/// # Safety
/// `A` and `B` must have identical ABI layout.
#[inline]
pub(crate) unsafe fn pod_cast<A, B>(v: A) -> B {
    const { assert!(size_of::<A>() == size_of::<B>()) };
    let md = core::mem::ManuallyDrop::new(v);
    // SAFETY: caller guarantees `A` and `B` share identical `#[repr(C)]` layout.
    unsafe { ptr::read(ptr::from_ref(&*md).cast::<B>()) }
}

#[allow(dead_code, clashing_extern_declarations)]
unsafe extern "C" {
    pub fn MemoryContextAlloc(a0: *mut core::ffi::c_void, a1: usize) -> *mut core::ffi::c_void;
    pub fn MemoryContextAllocHuge(a0: *mut core::ffi::c_void, a1: usize) -> *mut core::ffi::c_void;
    pub fn MemoryContextAllocZero(a0: *mut core::ffi::c_void, a1: usize) -> *mut core::ffi::c_void;
    pub fn bms_add_member(
        a0: *mut core::ffi::c_void,
        a1: core::ffi::c_int,
    ) -> *mut core::ffi::c_void;
    pub fn sift_manifest_read_parts(
        a0: *mut core::ffi::c_void,
        a1: *const core::ffi::c_void,
        a2: *mut core::ffi::c_int,
    ) -> *mut core::ffi::c_void;
    pub fn sift_uncommitted_guard_track_part(
        a0: *mut core::ffi::c_void,
        a1: *const core::ffi::c_void,
        a2: u32,
    );
}
pub use crate::abi::externs::MemoryContextDelete;
pub use crate::pg::externs::{
    MemoryContextMemAllocated, MemoryContextRegisterResetCallback, MemoryContextReset,
    UnlockRelationOid, UnregisterSnapshot, bms_is_member, bms_next_member, index_close,
    sift_col_delta_part_map_free, sift_crc32c, sift_manifest_new_gen,
};

#[cfg(feature = "testing")]
pub use crate::col::gran::tramps_b::sift_part_read_granule;
pub use crate::col::gran::tramps_b::{
    sift_granule_chunk_len, sift_granule_f8, sift_granule_ints, sift_granule_strs,
    sift_part_dict_load,
};

#[inline]
pub unsafe fn sift_part_granule_dir(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
) -> *const core::ffi::c_void {
    unsafe { crate::col::gran::tramps_b::sift_part_granule_dir(a0, a1.cast_const()).cast_const() }
}

#[inline]
pub unsafe fn sift_part_read_granule_into(
    a0: *mut core::ffi::c_void,
    a1: *const core::ffi::c_void,
    a2: u32,
    a3: *const bool,
    a4: *const core::ffi::c_void,
    a5: *mut core::ffi::c_void,
) {
    unsafe {
        crate::col::gran::tramps_b::sift_part_read_granule_into(a0, a1, a2, a3, a4, a5.cast());
    }
}

// Deduplicated domain constants.
pub use crate::abi::consts::ACCESS_SHARE_LOCK;

pub use crate::f2::consts::DERIVED_DICT_BYTES;
pub const DERIVED_LOOKUP_HEAP_PAGES: u32 = 1024;
pub use crate::f2::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
pub const GUARD_ARMED_OFF: usize = 1392;
pub use crate::abi::consts::NO_LOCK;
pub use crate::f2::consts::SIFT_AM_PREAGG;
pub const SIFT_AM_PROJ: core::ffi::c_int = 5;
pub use crate::f2::consts::SIFT_AM_SCOPE;

pub use crate::f2::consts::SIFT_CLNG_GRANULE_CONCAT;
pub const SIFT_CLNG_GRANULE_MAP: u32 = 1u32 << 1;
pub use crate::f2::consts::SIFT_CLNG_GRAN_EXACT;
pub const SIFT_DDEFER_BUDGET: u16 = 1u16 << 0;
pub const SIFT_DDEFER_LOCK_WAITER: u16 = 2;
pub use crate::f2::consts::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BUILDING,
};
pub const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;
pub const SIFT_DERIVED_DETACHED: u8 = 3;
pub const SIFT_DERIVED_DIAG_HAS_DIRTY: u16 = 1u16 << 0;
pub use crate::f2::consts::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_DERIVED_LIST_BYPASS_ONLY,
};
pub const SIFT_DERIVED_LIST_REFS: u16 = 2;
pub const SIFT_DERIVED_LOOKUP_REFS: u32 = 128;
pub const SIFT_DERIVED_PART_ID: u32 = 1;
pub use crate::f2::consts::{
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV,
};

pub use crate::f2::consts::SIFT_DICT_KIND_STR;
pub const SIFT_DPART_LINEAGE: core::ffi::c_int = 4;
pub const SIFT_DPART_REBUILD: core::ffi::c_int = 5;
pub const SIFT_DREBUILD_COL_DELTA: u16 = 8;
pub const SIFT_DREBUILD_DICT_OR_META: u16 = 64;
pub const SIFT_DREBUILD_DV: u16 = 2;
pub const SIFT_DREBUILD_LINEAGE: u16 = 32;
pub const SIFT_DREBUILD_UNSETTLED_DV: u16 = 4;
pub const SIFT_DTRIG_MANUAL: core::ffi::c_int = 5;
pub const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 131_072;
pub const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1_048_576;
pub const SIFT_F23_DERIVED_DIR_V3: u64 = 1_073_741_824;
pub const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 137_438_953_472;
pub const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 576_460_752_303_423_488;
pub use crate::f2::consts::SIFT_F2_HOST_TABLE;
pub const SIFT_FSM_QUEUE_CAP: usize = 505;
pub const SIFT_LDEP_HDR_HAS_RDEP: u16 = 1u16 << 2;
pub const SIFT_LOOKUP_BUSY: core::ffi::c_int = 1;
pub const SIFT_LOOKUP_OK: core::ffi::c_int = 0;
pub const SIFT_LOOKUP_SNAPSHOT: core::ffi::c_int = 5;

pub use crate::f2::consts::SIFT_MEM_MAX_BLOCK;
pub const SIFT_MLU_CLEAN: core::ffi::c_int = 0;
pub const SIFT_MLU_DIRTY: core::ffi::c_int = 2;
pub const SIFT_MLU_ROUTE_ONLY: core::ffi::c_int = 1;
pub const SIFT_MLU_UNUSABLE: core::ffi::c_int = 3;

pub use crate::f2::consts::SIFT_MSTEP_DEFERRED;

pub use crate::f2::consts::SIFT_MSTEP_DONE;

pub use crate::f2::consts::SIFT_MSTEP_MORE;
pub const SIFT_PAG_COND_VERSION: u16 = 1;
pub const SIFT_PAG_HAS_PACKED_DIST: u32 = 1u32 << 3;
#[cfg(feature = "testing")]
pub use crate::f2::consts::SIFT_PAG_NBINS;
pub const SIFT_PCOND_EQ: u8 = 1;
pub const SIFT_PCOND_ISNULL: u8 = 7;
pub const SIFT_PCOND_NOTNULL: u8 = 8;
pub const SIFT_PCOND_VAL_I64: u8 = 1;
pub use crate::f2::consts::{
    SIFT_PDIM_MONTH, SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64,
};

pub use crate::f2::consts::{
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
};
pub const SIFT_PREAGG_MAX_SKETCHES: usize = 16;

pub use crate::f2::consts::SIFT_PREAGG_PART;

pub use crate::f2::consts::SIFT_ROCOMPAT_SCOPE_BASE_ROWS;

pub use crate::f2::consts::SIFT_SEC_FLAG_BLOCKED;

pub use crate::f2::consts::SIFT_SEC_FLAG_COMPRESSED;
pub const SIFT_STAT_PREAGG_DICT_SORT_VALUES: core::ffi::c_int = 34;
pub const SPM_COUNT: core::ffi::c_int = 1;
pub const SPM_COUNT_DISTINCT: core::ffi::c_int = 6;
pub const SPM_COUNT_STAR: core::ffi::c_int = 0;
pub const SPM_MAX: core::ffi::c_int = 5;
pub const SPM_MIN: core::ffi::c_int = 4;
pub const STR_POOL_BYTES: usize = 16 << 20;
pub const UNCOMMITTED_GUARD_BYTES: usize = 1400;

// Deduplicated domain structs.
pub use crate::abi::pg_types::PgMemoryContextCallback as PgMcxtCallback;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPgIoCtxC {
    pub index: *mut core::ffi::c_void,
    pub guard: *mut core::ffi::c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggSketchSpec {
    pub leaf: u16,
    pub kind: u16,
    pub k: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedLeafInput {
    pub pruned: bool,
    pub has_derived: bool,
    pub live_enabled: bool,
    pub has_prior_cd: bool,
    pub cd_matches: bool,
    pub prior_cd_ready: bool,
    pub has_col_delta: bool,
    pub has_dv_delta: bool,
    pub baseline_valid: bool,
    pub has_rel_edit: bool,
    pub delta_bounded: bool,
}

#[inline]
pub const fn sift_derived_classify_leaf(inp: &CSiftDerivedLeafInput) -> u32 {
    if inp.pruned {
        return 4;
    }
    if !inp.has_derived {
        return 3;
    }
    if !inp.has_col_delta
        && !inp.has_dv_delta
        && !inp.has_rel_edit
        && (!inp.has_prior_cd || inp.cd_matches)
    {
        return crate::f2::consts::SIFT_COV_DIRECT;
    }
    if !inp.live_enabled || !inp.baseline_valid || !inp.delta_bounded {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    if inp.has_prior_cd && (!inp.cd_matches || inp.has_dv_delta) && !inp.prior_cd_ready {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    crate::f2::consts::SIFT_COV_CORRECT
}
