//! Format 2 index column delta orchestration (`col_delta/fallback`, `host`,
//! `remap_cache`, `srv`, `validate`), backed by `sift-f2-agg::col_delta` and
//! thin PostgreSQL leaf primitives in `src/host_pg/f2_coldelta_pg.c`.

pub(crate) use crate::r3_core_ffi::crt::runtime::sift_part_cd_appends;
pub mod host_fb;
pub mod pg_leaves;
pub mod pg_op;
pub mod remap;
pub mod srv_scan;
pub mod srv_stage;
pub mod validate;

pub(crate) use self::pg_leaves::{
    sift_cd_pg_chain_load_try, sift_cd_pg_col_delta_point_try, sift_cd_pg_delta_changes,
    sift_cd_pg_locate_ord_try, sift_cd_pg_locate_pub_if_try, sift_cd_pg_move_deleted_try,
    sift_cd_pg_part_spec_clone_try, sift_cd_pg_part_tail_read_captured_try,
    sift_cd_pg_point_row_read_try, sift_cd_pg_slab_page_check, sift_cd_pg_slab_visit_try,
    sift_cd_pg_snapshot_map_try, sift_cd_pg_stage_action_try, sift_cd_pg_stage_upd_prep_try,
    sift_cd_pg_store_spec_try, sift_cd_pg_validate_locate_try, sift_cd_pg_vis_filter,
    sift_cd_pg_vis_inserted, sift_cd_pg_walk_reverse_try, sift_cd_pg_xid_cache_init,
};
pub(crate) use self::pg_op::{
    sift_cd_pg_chunk_space, sift_cd_pg_col_info, sift_cd_pg_corrupt_try, sift_cd_pg_diff_env_info,
    sift_cd_pg_horizon_pinned_try, sift_cd_pg_host_load_info_try, sift_cd_pg_l0_scan_try,
    sift_cd_pg_mcxt_op, sift_cd_pg_misc_hook, sift_cd_pg_rel_info, sift_cd_pg_remap_init_try,
    sift_cd_pg_restore_close_try, sift_cd_pg_restore_open_try, sift_cd_pg_restore_step_try,
    sift_cd_pg_scan_info, sift_cd_pg_scan_set_cd, sift_cd_pg_serial_err_try,
    sift_cd_pg_stage_fields, sift_cd_pg_tmp_io_try, sift_cd_pg_validate_consts,
    sift_cd_pg_xid_status,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftColDeltaStage, CSiftColDeltaTarget};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc,
    CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::r3_f2_fm_ffi::col_delta_core::CSiftColDeltaChain;
use crate::r3_f2_fm_ffi::col_delta_diff::CSiftF2DiffResult;
use crate::r3_f2_fm_ffi::col_delta_overlay::{CSiftColDeltaCollector, CSiftColDeltaGranMap};
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

pub(crate) const CD_ATT_TID_REMAP: i16 = 0;
pub(crate) const CD_LA_INDEXED_DIR: u16 = 1 << 4;
pub(crate) const CD_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
pub(crate) const CD_MAX_PAGES: u32 = 60_000;
pub(crate) const CD_PAGE_ROOM: u64 = (SIFT_PAGE_PAYLOAD as u64) - 64;
pub(crate) const CD_STAGE_BYTES: u64 = 128 * 1024;
pub(crate) const CD_COMPAT_NATIVE_MVCC: u64 = 1 << 1;

/// C-ABI mirror of `SiftColDeltaAnchor` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCdAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

/// C-ABI mirror of `SiftColDeltaPrune` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCdPrune {
    pub part_gen: u64,
    pub by_granule: bool,
    pub _pad0: [u8; 3],
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub _pad1: u32,
    pub attnum_bloom: u64,
}

/// C-ABI mirror of `SiftColDeltaOps` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCdOps {
    pub ctx: *mut c_void,
    pub visible: Option<unsafe extern "C" fn(*mut c_void, u32, u32) -> bool>,
    pub is_current: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    pub in_progress: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    pub is_aborted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
}

/// C-ABI mirror of `SiftCdScanInfo` from `src/host_pg/f2_coldelta_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCdScanInfo {
    pub cd: *mut c_void,
    pub cx: *mut c_void,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub has_bound: bool,
    pub _pad0: [u8; 3],
    pub bound_leaf: c_int,
    pub has_union_keys: bool,
    pub _pad1: [u8; 3],
}

/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/cache.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub _pad0: u32,
    pub parts: *mut CSiftPartDesc,
}

/// C-ABI prefix mirror of `SiftPlanSnapshot` (`src/col/f2/cache.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanSnapshotPrefix {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub tail_appends: u64,
    pub tail_addr_frac: f64,
    pub tail_has_l0: bool,
    pub _pad1: [u8; 7],
    pub tail_stats_cached: bool,
    pub _pad2: [u8; 3],
    pub npartitions: c_int,
    pub partitions: *mut CSiftPartitionEntry,
    pub partlists: *mut CPlanPartList,
}

/// C-ABI mirror of `SiftF2Loc` (`src/col/f2/gbuf/gbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Loc {
    pub entry: CSiftPartitionEntry,
    pub gb: *mut c_void,
    pub row: u16,
    pub _pad0: [u8; 6],
    pub captured_version: u64,
}

/// C-ABI prefix mirror of `SiftF2GranuleBuf` (`src/col/f2/gbuf/gbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranuleBufPrefix {
    pub cache_hold: *mut c_void,
    pub refcnt: u32,
    pub _pad0: u32,
    pub cx: *mut HostMemCtx,
    pub store: *const CSiftF2Store,
    pub pin: *mut CSiftF2PartPin,
    pub pin_slot: [*mut c_void; 4],
    pub granule_id: u32,
    pub nrows: u16,
    pub ncols: u16,
    pub rec: *mut c_char,
    pub chunk_slices: *mut *mut c_char,
    pub nchunks: u32,
    pub prefix_len: u32,
    pub gran_base: u64,
    pub view: [u8; 64],
    pub gdesc: [u8; 64],
    pub tids: *mut u64,
}

/// C-ABI prefix mirror of `SiftColMetaPageData` (`SiftMetaCommon`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMetaCommon {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub am_kind: u16,
    pub struct_size: u16,
    pub crc32c: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
}

/// C-ABI mirror of `SiftF2KeyRange` (`src/core/scan_types.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KeyRange {
    pub lo: [u8; 40],
    pub hi: [u8; 40],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub _pad: [u8; 5],
    pub ilo: i64,
    pub ihi: i64,
}

/// C-ABI mirror of `SiftXidCache` (opaque 536-byte buffer in `core/xid_cache.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CXidCache {
    pub snap: *mut c_void,
    pub _rest: [u64; 66],
}

pub(crate) type RowAcceptFn =
    unsafe extern "C" fn(*const c_void, *const CSiftPartitionEntry, c_int, *mut c_void) -> bool;
pub(crate) type LocateRemapFn =
    unsafe extern "C" fn(*const c_void, *const c_void, u64, *mut CSiftF2Loc, *mut c_void) -> bool;

pub(crate) unsafe fn sift_col_delta_ops_make(
    ops: *mut CCdOps,
    ctx: *mut c_void,
    visible: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
) {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_ops_make(ops.cast(), ctx, visible);
    }
}

unsafe extern "C" {
    pub(crate) fn sift_f2_inval_hits(relhash: u32, hashvalue: u32) -> bool;
    pub(crate) fn sift_host_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_create_small(
        parent: *mut c_void,
        name: *const c_char,
        out_cx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_host_alloc_exact_cx(
        parent: *mut c_void,
        name: *const c_char,
        out_cx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Runs a fallible closure under `pg_rs_call` + `guard::run_ffi`, dropping all Rust locals
/// before any PostgreSQL error raise.
#[inline]
pub(crate) fn run_pg<F: FnOnce() -> Result<(), SiftError>>(rel: *mut c_void, f: F) {
    // SAFETY: `pg_rs_call` drops all Rust locals before calling `sift_pg_raise_status`.
    unsafe { pg_rs_call(rel, |eb| crate::guard::run_ffi(eb, f)) };
}

/// Runs a fallible closure returning `T` under `pg_rs_call_out` + `guard::run_ffi`.
#[inline]
pub(crate) fn run_pg_out<T, F: FnOnce() -> Result<T, SiftError>>(
    rel: *mut c_void,
    init: T,
    f: F,
) -> T {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before calling `sift_pg_raise_status`.
    unsafe {
        pg_rs_call_out(rel, init, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
    }
}

/// RAII guard that switches PG `CurrentMemoryContext` and restores it on `Drop`.
pub(crate) struct McxtGuard {
    old: *mut c_void,
}

impl McxtGuard {
    pub(crate) unsafe fn switch_to(cx: *mut c_void) -> Self {
        // SAFETY: `sift_cd_pg_mcxt_op(2, cx)` calls `MemoryContextSwitchTo(cx)`.
        let old = unsafe { sift_cd_pg_mcxt_op(2, cx) };
        Self { old }
    }
}

impl Drop for McxtGuard {
    fn drop(&mut self) {
        // SAFETY: restores the prior `CurrentMemoryContext`.
        unsafe {
            sift_cd_pg_mcxt_op(2, self.old);
        }
    }
}

#[inline]
pub(crate) fn cd_anchor_of(tv: &CSiftPartTailView) -> CCdAnchor {
    let mut a = CCdAnchor::default();
    // SAFETY: `tv.col_delta` is 32 bytes storing `SiftColDeltaAnchor`.
    unsafe {
        ptr::copy_nonoverlapping(
            tv.col_delta.as_ptr().cast::<u8>(),
            (&raw mut a).cast::<u8>(),
            core::mem::size_of::<CCdAnchor>(),
        );
    }
    a
}

#[inline]
pub(crate) fn cd_att_bit(attnum: i16) -> u64 {
    let mut h = (attnum as u16) as u64;
    h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15u64);
    1u64 << ((h >> 58) as u32)
}

pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2_pg_check_interrupts_try` wraps `CHECK_FOR_INTERRUPTS`.
    let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

pub(crate) fn cd_corrupt(
    rel: *mut c_void,
    msg: *const c_char,
    part_id: u64,
    has_part: bool,
) -> SiftError {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_cd_pg_corrupt_try` captures PG `SIFT_CORRUPT` under `SIFT_HOST_TRY`.
    let st = unsafe { sift_cd_pg_corrupt_try(rel, msg, part_id, has_part, &mut eb) };
    err_from_buf(st, &eb)
}

pub(crate) fn cd_serial_err(rel: *mut c_void, recycled: bool, part_id: u64) -> SiftError {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_cd_pg_serial_err_try` captures PG serialization error under `SIFT_HOST_TRY`.
    let st = unsafe { sift_cd_pg_serial_err_try(rel, recycled, part_id, &mut eb) };
    err_from_buf(st, &eb)
}
