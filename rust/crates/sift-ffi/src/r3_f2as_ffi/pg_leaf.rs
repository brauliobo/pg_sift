//! Shared PG leaf `extern "C"` declarations and C-ABI helpers for `r3_f2as_ffi`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaPatch;
use crate::f2d_storage_ffi::abi::{CColDef, CColPred, CGranuleDesc};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc,
    CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter,
};

pub const RELKIND_INDEX: c_char = b'i' as c_char;
pub const SIFT_CHUNK_HAS_OVERFLOW: u16 = 1 << 4;
pub const SIFT_COL_TID_IDX: c_int = 0;
pub const SIFT_CD_ATT_TID_REMAP: i16 = 0;
pub const SIFT_PAR_PART_L0_SLAB: u32 = 1 << 0;
const CD_MAP_LAYERS: usize = 4;

/// Verified C-ABI mirror of `SiftLazyGranule` (`col/granule/granule.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLazyGranule {
    pub part: *const CSiftPart,
    pub gd: CGranuleDesc,
    pub rec: *mut c_char,
    pub loaded: *mut bool,
    pub base: u64,
    pub prefix_len: u32,
    pub nchunks: u32,
}

/// Verified C-ABI mirror of `SiftF2Batch` (`col/f2/sink/sink.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Batch {
    pub views: *const CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const CSiftPartDesc,
    pub n: c_int,
    pub _pad0: u32,
    pub load_leaves: *const c_void,
    pub load_elems: *const c_void,
    pub leaf_zone: *const c_void,
    pub load_ctx: *mut c_void,
}

/// Verified C-ABI mirror of `SiftPlanPartList` (`col/f2/cache.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub _pad0: u32,
    pub parts: *mut CSiftPartDesc,
}

/// Verified C-ABI mirror of `F2AggGran` (`col/f2/agg/read.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2AggGran {
    pub n: c_int,
    pub _pad0: u32,
    pub views: *mut CColView,
    pub tid: *mut u64,
    pub live: *mut u64,
}

/// Verified C-ABI mirror of `F2AggGranState` (`col/f2/agg/read.h`, 224 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2AggGranState {
    pub p: *const c_void,
    pub g: u32,
    pub _pad0: u32,
    pub lg: CSiftLazyGranule,
    pub v: [u8; 64],
    pub gm: *const CSiftColDeltaGranMap,
    pub gran: CF2AggGran,
}

pub use sift_abi::ffi::CSiftTidIndexEntry;

/// Prefix of `SiftPendDelIndex` (`col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPendDelIndexPrefix {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *mut u64,
}

/// Verified C-ABI mirror of `SiftStoreScanOpts` (`col/f2/store/scan.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreScanOpts {
    pub rel: *mut c_void,
    pub store: *mut CSiftF2Store,
    pub snap: *mut c_void,
    pub scan: *mut c_void,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub _pad0: u32,
    pub leaves: *const c_int,
    pub nan_leaves: *const bool,
    pub nleaves: c_int,
    pub _pad1: u32,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub _pad2: u32,
    pub row_mask: *const c_void,
    pub bridge: *const c_void,
    pub router: *const c_void,
    pub bridge_seen: *mut u64,
    pub bridge_skipped: *mut u64,
    pub tid_range: bool,
    pub _pad3: [u8; 7],
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub plan: *const c_void,
    pub tids_unneeded: bool,
    pub deferred_leaves: bool,
    pub emit_maybe: bool,
    pub ext_recheck: bool,
    pub _pad4: u32,
    pub pinwin: *mut c_void,
    pub pinwin_done: *const c_void,
    pub gran_sink: *const c_void,
    pub gran_flush: *const c_void,
    pub gran_arg: *mut c_void,
    pub zones: *const CSiftColPrune,
    pub nzones: c_int,
    pub _pad5: u32,
    pub dyn_preds: *const c_void,
    pub ndyn_preds: c_int,
    pub _pad6: u32,
    pub grans: *mut c_void,
    pub bound: *const c_void,
    pub bound_leaf: c_int,
    pub _pad7: u32,
    pub dict_leaves: *const bool,
    pub part_dict_sink: *const c_void,
}

const _: () = {
    assert!(size_of::<CSiftLazyGranule>() == 104);
    assert!(size_of::<CF2Batch>() == 88);
    assert!(size_of::<CSiftPlanPartList>() == 32);
    assert!(size_of::<CF2AggGran>() == 32);
    assert!(size_of::<CF2AggGranState>() == 224);
    assert!(size_of::<CSiftTidIndexEntry>() == 24);
    assert!(size_of::<CSiftStoreScanOpts>() == 280);
};

// Verified field offsets in `SiftPlanSnapshot` (608 bytes).
pub const OFF_PLAN_MVER: usize = 16;
pub const OFF_PLAN_NPARTITIONS: usize = 84;
pub const OFF_PLAN_PARTITIONS: usize = 88;
pub const OFF_PLAN_PARTLISTS: usize = 96;
pub const OFF_PLAN_TAILS: usize = 104;

// Verified field offsets in `SiftGranuleView` (64 bytes) & `SiftGranuleHeader`.
pub const OFF_GV_HDR: usize = 16;
pub const OFF_GHDR_NCHUNKS: usize = 6;
pub const OFF_GHDR_CHUNKS: usize = 16;
pub const CHUNK_REF_SIZE: usize = 16;
pub const OFF_CREF_FLAGS: usize = 10;

/// Reads a `Copy` field at byte offset `off` from `base`.
///
/// # Safety
/// `base` must point to an object large enough to hold a valid aligned `T` at `off`.
#[inline]
pub unsafe fn rd_off<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees valid pointer and verified C offset.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

/// Writes a value at byte offset `off` from `base`.
///
/// # Safety
/// `base` must point to a writable object large enough to hold `T` at `off`.
#[inline]
pub unsafe fn wr_off<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: caller guarantees valid writable pointer and verified C offset.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

/// Returns the 64-bit column-delta attribute bloom bit for `attnum`.
#[inline]
pub const fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

/// Pure-Rust equivalent of `sift_cdi_gran_remaps`.
///
/// # Safety
/// `gm` must be null or a valid `CSiftColDeltaGranMap`.
#[inline]
pub unsafe fn cdi_gran_remaps(gm: *const CSiftColDeltaGranMap) -> bool {
    !gm.is_null() && (unsafe { (*gm).attnum_bloom } & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0
}

/// Pure-Rust equivalent of `sift_dvd_part_takes`.
#[inline]
pub const fn dvd_part_takes(d: &CSiftPartDesc) -> bool {
    d.dv_blk != u32::MAX && (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0 && d.ndead > 0
}

/// Pure-Rust equivalent of `sift_pdel_idx_may_hit_granule`.
///
/// # Safety
/// `px` and `ix` must be valid pointers.
#[inline]
pub unsafe fn pdel_may_hit(px: *const c_void, ix: *const CSiftTidIndexEntry) -> bool {
    // SAFETY: caller guarantees valid `px` and `ix`.
    let p = unsafe { &*px.cast::<CSiftPendDelIndexPrefix>() };
    // SAFETY: caller guarantees valid `ix`.
    let e = unsafe { &*ix };
    e.tid_max >= p.tid_min && e.tid_min <= p.tid_max && (e.blk_bloom & p.blk_bloom) != 0
}

/// Advances a `CSiftColDeltaPatchIter` by one patch (`sift_col_delta_patch_next`).
///
/// # Safety
/// `it` must have been initialized by `sift_col_delta_patches_all` / `sift_col_delta_patches_of`.
#[inline]
pub unsafe fn cd_patch_next(it: &mut CSiftColDeltaPatchIter) -> *const CSiftColDeltaPatch {
    while it.n > 0 {
        let i = (it.n - 1) as usize;
        if it.at[i] < it.end[i] {
            let p = it.at[i];
            // SAFETY: `p < it.end[i]` within layer slice.
            it.at[i] = unsafe { p.add(1) };
            return p;
        }
        it.n -= 1;
    }
    ptr::null()
}

/// Initializes a zeroed `CSiftColDeltaPatchIter`.
#[inline]
pub const fn cd_patch_iter_empty() -> CSiftColDeltaPatchIter {
    CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); CD_MAP_LAYERS],
        end: [ptr::null(); CD_MAP_LAYERS],
    }
}

/// Pure-Rust `sift_key_row_present(isnull, tag)`.
#[inline]
pub const fn key_row_present(isnull: bool, tag: u8) -> bool {
    !isnull || tag != 0
}

unsafe extern "C" {
    pub fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
}

pub(crate) const _PG_LEAF_OK: SiftStatus = SiftStatus::Ok;
pub use crate::r3_f2as_ffi::pg_leaf_ext::*;
