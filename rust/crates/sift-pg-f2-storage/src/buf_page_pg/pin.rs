//! PostgreSQL pin-window, metadata lock, and plan-cache helpers ported from `postgres/buf/page/pin.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "testing")]
use std::sync::OnceLock;

#[cfg(feature = "testing")]
use sift_abi::HostCallInfo;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_VAR};
use sift_abi::ffi::CSiftColDef;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::handles::{
    ColView, F2Scan, PartPreds, SiftArena, SiftCfiltPred, SiftColPred, SiftColSchema, SiftErr, SiftF2ScopeLayout,
    SiftPendDelIndex, SiftPinPart, SiftPinReplayGranule, SiftScopeBaseBins, SiftScopeMapMeasures, SiftStrMemo,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgErrorData, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SIFT_COL_MAINT_ERR_LEN, SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS};
use sift_f2_wire::abi_consts::derived_cube::SIFT_AM_COL;
use sift_f2_wire::page::BLCKSZ;
use sift_f2_wire::scope_abi_types::CScopeLayoutDim;
use sift_f2_wire::synopses::spsy::{SIFT_SCOPE_LAYOUT_DIMS, SIFT_SCOPE_TOPK_RINGS_CAP};
use sift_host::SiftError;
use sift_host::pg_consts::{ERRCODE_UNDEFINED_TABLE, SIFT_MK_DERIVED_REFRESH};
use sift_host::pg_consts_shared::SIFT_ERR_SERIAL;
use sift_page::page::SIFT_FSM_BLKNO;
use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, MCXT_ALLOC_HUGE};
use sift_pg_base::abi::shared_types::{CCacheKind, CSiftColSchema, SyncCacheKind};
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::guard;
#[cfg(feature = "testing")]
use sift_pg_base::pg::pg_entry;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::abi::consts::SIFT_ARENA_ALIGN;
use sift_pg_core::sys::runtime::shm_par::{CShmArena, CShmErr, sift_err_fill};
use sift_pg_sys::pg;

use crate::f2::manifest::core_f2::sift_blk_share_now;
use crate::f2::manifest::core_f2_dsm_rt::sift_standby_recycled_attach;
use crate::f2::manifest::pg_io::CSiftXlog;
use crate::f2::manifest::rt::io_meta::{sift_blk_pin, sift_meta_seal, sift_store_open_meta, sift_xlog_catch_release};
use crate::f2::storage::abi::base::{CColPred, CVariantExcSummary};
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::build::scan::exec_gran::scan_span;
use crate::f2::storage::build::scan::types::{ABI_COLOP_KEY_EXISTS, CPartPreds};
use crate::f2::storage::build::scan::{load_rest, sift_f2_part_cfilt};
use crate::f2::storage::col_delta::srv_scan::sift_cdi_map_granule;
use crate::f2::storage::granule::core::sift_granule_prepare_dicts;
use crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release;
use crate::f2::storage::meta::plan::sift_col_meta_plan_cache_invalidate;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::pull_prune::abi::{CSiftCfiltPred, CSiftLazyGranule};
use crate::f2::storage::root::cache::{
    sift_f2s3_cache_bytes_rs, sift_f2s3_cache_evict_all_rs, sift_f2s3_cache_evict_one_rs, sift_f2s3_cache_oldest_rs,
};
#[cfg(feature = "testing")]
use crate::f2::storage::root::dml::track_host::sift_f2r_sql_rs;
use crate::f2::storage::root::leaf::{
    RootCacheEnv, RootErrorNote, RootNewFormat, RootReadScopeMap, RootRefreshInfo, RootScopeMapKey, RootSealOpen,
    RootTryMetaLock, RootUpgradeInfo,
};
#[cfg(feature = "testing")]
use crate::f2::storage::root::leaf::{RootTestInitHash, RootTestSeal, RootTestTrackXid};
use crate::f2::storage::root::rel::meta::{sift_f2s3_meta_seal_xact_cb_rs, sift_f2s3_meta_validate_rs};
use crate::f2::storage::root::scan::pin_win::CPinSlot;
use crate::f2::storage::root::view::sift_f2_decode_view_a;
use crate::f2::storage::store::op_dispatch::CSiftF2PinSlot;
use crate::host::CScopeLayoutFull;

const METAPAGE_BLKNO: u32 = 0;
const SIFT_STR_MEMO_SIZE: usize = 336;
const SHARE_ROW_EXCLUSIVE_LOCK: c_int = 6;
const SIFT_AM_TABLE: c_int = 3;
const SIFT_BUF_LOCK_NONE: c_int = 0;
const SIFT_BUF_LOCK_SHARE: c_int = 1;
const SIFT_BUF_LOCK_EXCLUSIVE: c_int = 2;
const SIFT_PAGE_DATA_OFF: usize = 24;
const SIFT_COL_META_SIZE: usize = 432;
const SIFT_COL_META_STRUCT_SIZE_OFF: usize = 10;
const SIFT_COL_META_SCHEMA_HASH_OFF: usize = 32;
const SIFT_COL_META_MANIFEST_VER_OFF: usize = 56;
const SIFT_CACHE_CLS_PLAN: usize = 0;
const SIFT_CACHE_CLS_COUNT: usize = 4;
const SIFT_STAT_LEAF_DIR_READ: usize = 24;
const SIFT_GRANULE_READ_BATCH: usize = 8;
const SIFT_PREAGG_CUBE_DESC_SIZE: usize = 152;
#[cfg(feature = "testing")]
const USECS_PER_SEC: i64 = 1_000_000;
const RELPERSISTENCE_UNLOGGED: c_char = b'u' as c_char;
const RELKIND_INDEX: c_char = b'i' as c_char;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_LOCATE_META: c_int = 39;
#[cfg(feature = "testing")]
const SIFT_STEP_SCOPE_MAP_COMPARE: usize = 4;
#[cfg(feature = "testing")]
const SIFT_STEP_UNIQUE_WARM_FP_PART: usize = 6;

const F2SCAN_SINK_OFF: usize = 8;
const F2SCAN_PART_SINK_OFF: usize = 24;
const F2SCAN_PART_OFF: usize = 80;
const F2SCAN_CANDS_OFF: usize = 88;
const F2SCAN_TIDS_UNNEEDED_OFF: usize = 96;
const F2SCAN_SINK_MAYBE_OFF: usize = 116;
const F2SCAN_CALLER_CX_OFF: usize = 144;
const F2SCAN_PREDS_OFF: usize = 152;
const F2SCAN_NPREDS_OFF: usize = 168;
const F2SCAN_CF_OK_OFF: usize = 2400;
const F2SCAN_BRIDGE_OFF: usize = 3856;
const F2SCAN_HEAP_DECIDE_OFF: usize = 3941;
const F2SCAN_SURVEY_OFF: usize = 3942;
const F2SCAN_PINWIN_OFF: usize = 5432;
const F2SCAN_PRELOADED_OFF: usize = 5440;

const PART_PIN_PART_OFF: usize = 160;
const PART_PIN_GDIR_OFF: usize = 480;
const PART_PIN_COL_MAP_OFF: usize = 512;

#[repr(C)]
struct CScanCacheStats {
    hits: [u64; SIFT_CACHE_CLS_COUNT],
    misses: [u64; SIFT_CACHE_CLS_COUNT],
}

#[repr(C)]
struct CCacheCounts {
    hits: AtomicU64,
    misses: AtomicU64,
}

#[repr(C)]
struct CPlanScopeMap {
    scope_ord: u16,
    loaded: bool,
    has_entity_month: bool,
    has_em_day_masks: bool,
    has_dsets: bool,
    _pad0: [u8; 2],
    meta_gen: u64,
    entity_month_pages: u32,
    schema_hash: u32,
    maps: [u8; 13_320],
    has_base_bins: bool,
    _pad1: [u8; 7],
    base_bins: [u8; 2_064],
    nrings: c_int,
    ring_cols: [c_int; SIFT_SCOPE_TOPK_RINGS_CAP as usize],
    ndims: c_int,
    dims: [CScopeLayoutDim; SIFT_SCOPE_LAYOUT_DIMS],
    nrollups: c_int,
    rollups: [u8; 16],
    nlist_cubes: u8,
    _pad2: u8,
    list_cubes: [u8; 72],
    _pad3: [u8; 2],
}
const _: () = assert!(size_of::<CPlanScopeMap>() == 17_168);

#[repr(C)]
struct CPinPart {
    pin: *mut CSiftF2PartPin,
    pin_slot: *mut CSiftF2PinSlot,
    pp: CPartPreds,
    preds: *const CColPred,
    npreds: c_int,
    _pad0: u32,
    schema: *const SiftColSchema,
    tids_unneeded: bool,
    _pad1: [u8; 7],
    host: *const c_void,
}

#[repr(C)]
struct CPinReplayGranule {
    lg: *mut CSiftLazyGranule,
    decided: *const bool,
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_plan_cache_stats: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_legacy_part_tail: AtomicBool = AtomicBool::new(false);

static F2S3_PLAN_COUNTS: CCacheCounts = CCacheCounts { hits: AtomicU64::new(0), misses: AtomicU64::new(0) };

static F2S3_PLAN_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"col_f2_part_cache".as_ptr(),
    oldest: Some(sift_f2s3_cache_oldest_rs),
    evict_one: Some(sift_f2s3_cache_evict_one_rs),
    evict_all: Some(sift_f2s3_cache_evict_all_rs),
    counts: (&raw const F2S3_PLAN_COUNTS).cast_mut().cast(),
    bytes: Some(sift_f2s3_cache_bytes_rs),
    ctx: ptr::null_mut(),
});

unsafe extern "C" {
    static mut sift_active_cache_stats: *mut CScanCacheStats;
    static mut sift_stat_v: [i64; 64];
    #[cfg(feature = "testing")]
    static sift_cache_stress: bool;
    #[cfg(feature = "testing")]
    static mut sift_steps: [u64; 16];
}

#[cfg(feature = "testing")]
fn f2r_test_sql_entry(id: c_int, call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    let mut out = 0usize;
    let mut isnull = false;
    let mut eb = SiftErrBuf::default();
    let st = sift_f2r_sql_rs(id, call.host(), &mut out, &mut isnull, &mut eb);
    if st != SiftStatus::Ok {
        // SAFETY: raises the error reported by `sift_f2r_sql_rs`.
        unsafe { crate::f2::storage::abi::sift_pg_raise_status(ptr::null_mut(), st, &eb) };
    }
    Ok((!isnull).then_some(out as i64))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_init_fork_hash_agrees(call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    f2r_test_sql_entry(2, call)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_write_cells(call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    f2r_test_sql_entry(3, call)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_track_seal_step(call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    f2r_test_sql_entry(4, call)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_track_seal_step_at(call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    f2r_test_sql_entry(5, call)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_track_xid(call: sift_pg_base::pg::SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    f2r_test_sql_entry(6, call)
}

#[inline]
const fn am_is_derived(am: c_int) -> bool {
    matches!(am, 5 | 6 | 7)
}

unsafe fn meta_validate(rel: *mut HostRel, page: *mut u8, for_write: bool) {
    // SAFETY: validates the metadata page header and F2 metadata invariants, raising on error.
    unsafe {
        let rd_rel = (*rel.cast::<pg::RelationData>()).rd_rel;
        let mut am = (crate::host::bindings().preagg.sift_derived_kind)((*rd_rel).relam);
        if !am_is_derived(am) {
            am = if (*rd_rel).relkind == RELKIND_INDEX { SIFT_AM_COL } else { SIFT_AM_TABLE };
        }
        let _ = sift_store_open_meta(&*rel, &*page.cast::<[u8; BLCKSZ]>(), am as u32, SIFT_COL_META_SIZE, for_write);
        let mut eb = SiftErrBuf::default();
        let st = sift_f2s3_meta_validate_rs(page.add(SIFT_PAGE_DATA_OFF), am_is_derived(am), &mut eb);
        if st != SiftStatus::Ok {
            crate::f2::storage::abi::sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
    }
}

unsafe fn lock_meta(rel: *mut HostRel, lockmode: c_int, recheck: bool) -> pg::Buffer {
    // SAFETY: pins and locks the metadata page, releasing the buffer via `sift_xlog_catch_release` on error.
    unsafe {
        if lockmode == SIFT_BUF_LOCK_EXCLUSIVE {
            let loc =
                (&raw const (*rel.cast::<pg::RelationData>()).rd_locator).cast::<sift_abi::ffi::CRelFileLocator>();
            sift_col_meta_plan_cache_invalidate(loc.as_ref());
        }
        sift_standby_recycled_attach();
        let buf = sift_blk_pin(&*rel, METAPAGE_BLKNO);
        #[cfg(feature = "testing")]
        if recheck {
            sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_F2_GATE_LOCATE_META);
        }
        #[cfg(not(feature = "testing"))]
        let _ = recheck;
        let holdoff = (&raw const pg::InterruptHoldoffCount).read();
        sift_pg_lock_buffer(buf, lockmode);
        let res = guard(|| {
            let page = pg::BufferGetPage(buf).cast::<u8>();
            meta_validate(rel, page, lockmode == SIFT_BUF_LOCK_EXCLUSIVE);
        });
        if let Err(err) = res {
            let mut xl = CSiftXlog::default();
            sift_xlog_catch_release(&mut xl, holdoff, buf);
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err::<(), SiftError>(err.into()));
        }
        buf
    }
}

/// # Safety
/// `rel` must be a valid open relation.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_col_meta_lock(rel: *mut HostRel, lockmode: c_int) -> pg::Buffer {
    // SAFETY: caller guarantees `rel` is a valid open relation.
    unsafe { lock_meta(rel, lockmode, false) }
}

/// # Safety
/// `buffer` must be a valid pinned PostgreSQL buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_pg_lock_buffer(buffer: pg::Buffer, mode: c_int) {
    let pg_mode = if mode == SIFT_BUF_LOCK_NONE {
        pg::BufferLockMode::BUFFER_LOCK_UNLOCK
    } else if mode == SIFT_BUF_LOCK_SHARE {
        pg::BufferLockMode::BUFFER_LOCK_SHARE
    } else {
        pg::BufferLockMode::BUFFER_LOCK_EXCLUSIVE
    };
    // SAFETY: caller guarantees `buffer` is valid and pinned.
    unsafe { pg::LockBuffer(buffer, pg_mode) };
}

unsafe extern "C-unwind" fn meta_seal_xact_cb(event: pg::XactEvent, _arg: *mut c_void) {
    sift_f2s3_meta_seal_xact_cb_rs(event.0 as c_int);
}

#[cfg(feature = "testing")]
const PIN_VISIT_SPECS: [(&[u8], &[u8]); 5] = [
    (b"core.cache.eviction", b"fingerprint.visits"),
    (b"core.cache.snapshot", b"admit_directory.visits"),
    (b"core.cache.snapshot", b"load.visits"),
    (b"core.cache.eviction", b"plan_scope_map_get.visits"),
    (b"core.cache.eviction", b"plan_scope_map_put.visits"),
];

#[cfg(feature = "testing")]
fn pin_visit_ids() -> &'static [usize; 5] {
    static TABLE: OnceLock<[usize; 5]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let phases = sift_pg_base::pg::bounds::phases();
        let resources = sift_pg_base::pg::bounds::resources();
        let mut out = [usize::MAX; 5];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
            let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else { continue };
            for (k, &(want_p, want_r)) in PIN_VISIT_SPECS.iter().enumerate() {
                if p == want_p && rid == want_r {
                    out[k] = i;
                }
            }
        }
        out
    })
}

fn pin_visit(idx: usize) {
    #[cfg(feature = "testing")]
    {
        let id = pin_visit_ids()[idx];
        if id < 4096 {
            // SAFETY: single-backend visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = idx;
}

pub(crate) fn f2r_count_hits() {
    #[cfg(feature = "testing")]
    sift_plan_cache_stats[0].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn f2r_count_refreshes() {
    #[cfg(feature = "testing")]
    sift_plan_cache_stats[1].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn f2r_count_builds() {
    #[cfg(feature = "testing")]
    sift_plan_cache_stats[2].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn f2r_count_private_builds() {
    #[cfg(feature = "testing")]
    sift_plan_cache_stats[3].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn f2r_count_partlists_read() {
    #[cfg(feature = "testing")]
    sift_plan_cache_stats[4].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn f2r_visit_fingerprint() {
    pin_visit(0);
}

pub(crate) fn f2r_visit_admit_directory() {
    pin_visit(1);
}

pub(crate) fn f2r_visit_load() {
    pin_visit(2);
}

pub(crate) fn f2r_visit_plan_scope_map_get() {
    pin_visit(3);
}

pub(crate) fn f2r_visit_plan_scope_map_put() {
    pin_visit(4);
}

pub(crate) fn f2r_count_unique_warm_fp_part(delta: u64) {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend test step counter array.
    unsafe {
        sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] += delta;
    }
    #[cfg(not(feature = "testing"))]
    let _ = delta;
}

pub(crate) fn f2r_count_scope_map_compare(delta: u64) {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend test step counter array.
    unsafe {
        sift_steps[SIFT_STEP_SCOPE_MAP_COMPARE] += delta;
    }
    #[cfg(not(feature = "testing"))]
    let _ = delta;
}

pub(crate) fn f2r_read_leaf_dir() {
    // SAFETY: single-backend statistics array + shared stats hook.
    unsafe {
        sift_stat_v[SIFT_STAT_LEAF_DIR_READ] += 1;
    }
    (crate::host::bindings().agg.sift_stats_share)(SIFT_STAT_LEAF_DIR_READ as c_int, 1);
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_cache_env(rel: *mut HostRel, out: *mut RootCacheEnv, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads relation locator, invalidation counter, command id, and plan memo context.
        unsafe {
            let pg_rel = &*rel.cast::<pg::RelationData>();
            (*out).spc_oid = pg_rel.rd_locator.spcOid;
            (*out).db_oid = pg_rel.rd_locator.dbOid;
            (*out).rel_number = pg_rel.rd_locator.relNumber;
            (*out).inval = (&raw const pg::SharedInvalidMessageCounter).read();
            (*out).cid = pg::GetCurrentCommandId(false);
            (*out).memo_cx = sift_pg_col::am::connection_api::sift_col_plan_memo(&mut (*out).plan_id);
            (*out).is_unique = !pg_rel.rd_index.is_null() && (*pg_rel.rd_index).indisunique;
            #[cfg(feature = "testing")]
            {
                (*out).stress = (&raw const sift_cache_stress).read();
            }
            #[cfg(not(feature = "testing"))]
            {
                (*out).stress = false;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_cache_init(out: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: creates the plan snapshot cache context and registers `F2S3_PLAN_KIND`.
        unsafe {
            let crt = &crate::host::bindings().crt;
            *out = (crt.sift_cache_create_context)(c"sift cache plan snapshots".as_ptr());
            (crt.sift_cache_register)(&F2S3_PLAN_KIND.0);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn f2r_cache_note(hit: bool) -> bool {
    if hit {
        F2S3_PLAN_COUNTS.hits.fetch_add(1, Ordering::Relaxed);
    } else {
        F2S3_PLAN_COUNTS.misses.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: `sift_active_cache_stats` is a backend-local pointer to the active scan's cache stats or null.
    unsafe {
        let active = (&raw const sift_active_cache_stats).read();
        if let Some(st) = active.as_mut() {
            if hit {
                st.hits[SIFT_CACHE_CLS_PLAN] += 1;
            } else {
                st.misses[SIFT_CACHE_CLS_PLAN] += 1;
            }
        }
    }
    hit
}

pub(crate) const fn f2r_scope_map_size() -> usize {
    size_of::<CPlanScopeMap>()
}

pub(crate) const fn f2r_cube_size() -> usize {
    SIFT_PREAGG_CUBE_DESC_SIZE
}

/// # Safety
/// `map` and `out` must be valid pointers.
pub(crate) unsafe fn f2r_scope_map_key(map: *const c_void, out: *mut RootScopeMapKey) {
    // SAFETY: caller guarantees `map` points to `CPlanScopeMap` and `out` is valid.
    unsafe {
        let m = &*map.cast::<CPlanScopeMap>();
        (*out).loaded = m.loaded;
        (*out).ord = m.scope_ord;
        (*out).meta_gen = m.meta_gen;
    }
}

/// # Safety
/// `map`, `maps`, `out` must be valid (`dims`, `bins` may be null); `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_read_scope_map(
    map: *const c_void,
    ord: i32,
    meta_gen: u64,
    maps: *mut c_void,
    dims: *mut c_void,
    bins: *mut c_void,
    out: *mut RootReadScopeMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads cached scope map into caller-provided buffers.
        unsafe {
            let m = &*map.cast::<CPlanScopeMap>();
            if m.loaded && i32::from(m.scope_ord) == ord && m.meta_gen == meta_gen {
                (*out).found = true;
                (*out).has_bins = m.has_base_bins;
                (*out).schema_hash = m.schema_hash;
                opt_slice_mut(maps.cast::<u8>(), m.maps.len()).copy_from_slice(&m.maps);
                if !bins.is_null() {
                    opt_slice_mut(bins.cast::<u8>(), m.base_bins.len()).copy_from_slice(&m.base_bins);
                }
                if let Some(d) = dims.cast::<CScopeLayoutFull>().as_mut() {
                    d.has_entity_month = m.has_entity_month;
                    d.entity_month_pages = m.entity_month_pages;
                    d.has_dsets = m.has_dsets;
                    d.ndims = m.ndims;
                    d.dims = m.dims;
                    d.nrollups = m.nrollups;
                    d.rollups = m.rollups;
                    d.has_em_day_masks = m.has_em_day_masks;
                    d.nlist_cubes = u16::from(m.nlist_cubes);
                    d.list_cubes[..72].copy_from_slice(&m.list_cubes);
                    d.ring_cols = ptr::null_mut();
                    for q in 0..(m.nrings.max(0) as usize).min(m.ring_cols.len()) {
                        d.ring_cols =
                            sift_pg_base::pg::server::bms_add_member(d.ring_cols.cast(), m.ring_cols[q]).cast();
                    }
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `map` and `maps` must be valid (`dims`, `bins` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_write_scope_map(
    map: *mut c_void,
    ord: i32,
    meta_gen: u64,
    schema_hash: u32,
    maps: *const SiftScopeMapMeasures,
    dims: *const SiftF2ScopeLayout,
    has_bins: bool,
    bins: *const SiftScopeBaseBins,
) {
    // SAFETY: zero-initializes `CPlanScopeMap` and populates it from the provided layout and measures.
    unsafe {
        map.cast::<u8>().write_bytes(0, size_of::<CPlanScopeMap>());
        let m = &mut *map.cast::<CPlanScopeMap>();
        m.scope_ord = ord as u16;
        m.loaded = true;
        m.meta_gen = meta_gen;
        m.schema_hash = schema_hash;
        let maps_len = m.maps.len();
        m.maps.copy_from_slice(opt_slice(maps.cast::<u8>(), maps_len));
        m.has_base_bins = has_bins;
        if !bins.is_null() {
            let bins_len = m.base_bins.len();
            m.base_bins.copy_from_slice(opt_slice(bins.cast::<u8>(), bins_len));
        }
        if let Some(d) = dims.cast::<CScopeLayoutFull>().as_ref() {
            m.has_entity_month = d.has_entity_month;
            m.entity_month_pages = d.entity_month_pages;
            m.has_dsets = d.has_dsets;
            m.ndims = d.ndims;
            m.dims = d.dims;
            m.nrollups = d.nrollups;
            m.rollups = d.rollups;
            m.has_em_day_masks = d.has_em_day_masks;
            m.nlist_cubes = d.nlist_cubes as u8;
            m.list_cubes.copy_from_slice(&d.list_cubes[..72]);
            let mut k = -1;
            while (m.nrings as usize) < usize::from(SIFT_SCOPE_TOPK_RINGS_CAP) {
                k = pg::bms_next_member(d.ring_cols.cast(), k);
                if k < 0 {
                    break;
                }
                m.ring_cols[m.nrings as usize] = k;
                m.nrings += 1;
            }
        }
    }
}

#[cfg(feature = "testing")]
unsafe fn rel_must_exist(relid: u32) -> Result<u32, SiftError> {
    // SAFETY: checks `RELOID` syscache for `relid`.
    let tup = unsafe { pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, relid as pg::Datum) };
    if tup.is_null() {
        return Err(SiftError::host_sqlstate(
            ERRCODE_UNDEFINED_TABLE,
            format!("relation with OID {relid} does not exist"),
        ));
    }
    // SAFETY: `tup` was returned by `SearchSysCache1`.
    unsafe { pg::ReleaseSysCache(tup) };
    Ok(relid)
}

#[cfg(feature = "testing")]
#[inline]
unsafe fn fcinfo_arg(fcinfo: *mut HostCallInfo, idx: usize) -> (u64, bool) {
    // SAFETY: `args` flexible array follows `FunctionCallInfoBaseData`.
    unsafe {
        let base = fcinfo.cast::<pg::FunctionCallInfoBaseData>();
        let arg = (*base).args.as_ptr().add(idx);
        ((*arg).value as u64, (*arg).isnull)
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// `fcinfo` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_test_init_hash(
    fcinfo: *mut HostCallInfo,
    out: *mut RootTestInitHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads `INIT_FORKNUM` metapage schema hash for testing.
        unsafe {
            let oid = fcinfo_arg(fcinfo, 0).0 as u32;
            let oid = match rel_must_exist(oid) {
                Ok(v) => v,
                Err(e) => return Err(e),
            };
            let idx = pg::index_open(oid, ACCESS_SHARE_LOCK);
            (*out).idx = idx.cast();
            let buf = pg::ReadBufferExtended(
                idx,
                pg::ForkNumber::INIT_FORKNUM,
                METAPAGE_BLKNO,
                pg::ReadBufferMode::RBM_NORMAL,
                ptr::null_mut(),
            );
            pg::LockBuffer(buf, pg::BufferLockMode::BUFFER_LOCK_SHARE);
            let page = pg::BufferGetPage(buf).cast::<u8>();
            (*out).hash = page.add(SIFT_PAGE_DATA_OFF + SIFT_COL_META_SCHEMA_HASH_OFF).cast::<u32>().read_unaligned();
            pg::UnlockReleaseBuffer(buf);
            Ok(())
        }
    })
    .map_err(SiftError::from)
    .and_then(|r| r);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

#[cfg(feature = "testing")]
/// # Safety
/// `fcinfo` must be a valid pointer.
pub(crate) unsafe fn f2r_test_reset(fcinfo: *mut HostCallInfo) -> bool {
    // SAFETY: reads bool argument 0 from `fcinfo`.
    unsafe { fcinfo_arg(fcinfo, 0).0 as u8 != 0 }
}

#[cfg(feature = "testing")]
/// # Safety
/// `fcinfo` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_test_track_xid(
    fcinfo: *mut HostCallInfo,
    out: *mut RootTestTrackXid,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: opens index, heap, and active snapshot for testing.
        unsafe {
            let oid = fcinfo_arg(fcinfo, 0).0 as u32;
            let oid = match rel_must_exist(oid) {
                Ok(v) => v,
                Err(e) => return Err(e),
            };
            let idx = pg::index_open(oid, ACCESS_SHARE_LOCK);
            (*out).idx = idx.cast();
            (*out).heap = pg::table_open((*(*idx).rd_index).indrelid, ACCESS_SHARE_LOCK).cast();
            (*out).snap = pg::GetActiveSnapshot().cast();
            Ok(())
        }
    })
    .map_err(SiftError::from)
    .and_then(|r| r);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

#[cfg(feature = "testing")]
/// # Safety
/// `fcinfo` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_test_seal(
    fcinfo: *mut HostCallInfo,
    absolute: bool,
    out: *mut RootTestSeal,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: parses seal test SQL arguments and opens index/heap relations.
        unsafe {
            let (arg0, null0) = fcinfo_arg(fcinfo, 0);
            let (arg1, null1) = fcinfo_arg(fcinfo, 1);
            if absolute && (null0 || null1) {
                (*out).is_null = true;
            } else {
                let ioid = match rel_must_exist(arg0 as u32) {
                    Ok(v) => v,
                    Err(e) => return Err(e),
                };
                let hoid = if absolute { pg::IndexGetRelation(ioid, true) } else { 0 };
                (*out).idx = pg::index_open(ioid, ACCESS_SHARE_LOCK).cast();
                if hoid != 0 {
                    (*out).heap = pg::try_table_open(hoid, ACCESS_SHARE_LOCK).cast();
                }
                if absolute {
                    (*out).allow_rearm = arg1 as u8 != 0;
                    let (arg2, null2) = fcinfo_arg(fcinfo, 2);
                    if !null2 {
                        (*out).ts = arg2 as i64;
                    }
                } else {
                    let secs = arg1 as i64;
                    if secs >= 0 {
                        (*out).ts = pg::GetCurrentTimestamp() - secs * USECS_PER_SEC;
                    }
                }
            }
            Ok(())
        }
    })
    .map_err(SiftError::from)
    .and_then(|r| r);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_inspect_index(oid: u32, out: *mut *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: validates and opens `oid` as a ready `sift_col` index.
        unsafe {
            let crt = &crate::host::bindings().crt;
            (crt.sift_inspect_expect)(oid, c"sift_col".as_ptr(), ptr::null());
            let idx = (crt.sift_try_open_index)(oid, ACCESS_SHARE_LOCK);
            if idx.is_null() {
                return Err(SiftError::host_sqlstate(
                    ERRCODE_UNDEFINED_TABLE,
                    format!("relation with OID {oid} does not exist"),
                ));
            }
            (crt.sift_check_inspect)((*idx.cast::<pg::RelationData>()).rd_id);
            (crt.sift_inspect_require_ready)(idx);
            *out = idx;
            Ok(())
        }
    })
    .map_err(SiftError::from)
    .and_then(|r| r);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `err` must be valid or null.
pub(crate) unsafe fn f2r_seal_callback(unreg: bool, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: registers or unregisters `meta_seal_xact_cb` with PostgreSQL.
        unsafe {
            if unreg {
                pg::UnregisterXactCallback(Some(meta_seal_xact_cb), ptr::null_mut());
            } else {
                pg::RegisterXactCallback(Some(meta_seal_xact_cb), ptr::null_mut());
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_seal_open(oid: u32, out: *mut RootSealOpen, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: looks up `INDEXRELID` syscache and opens heap/index if valid.
        unsafe {
            let has_top = pg::GetTopTransactionIdIfAny() != 0;
            (*out).has_top_xid = has_top;
            if has_top {
                pg::CommandCounterIncrement();
                let tuple = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, oid as pg::Datum);
                if !tuple.is_null() {
                    let index = pg::GETSTRUCT::<pg::FormData_pg_index>(tuple);
                    let hoid = if (*index).indisvalid { (*index).indrelid } else { 0 };
                    pg::ReleaseSysCache(tuple);
                    (*out).keep = hoid == 0;
                    if hoid != 0 {
                        (*out).heap = pg::table_open(hoid, ACCESS_SHARE_LOCK).cast();
                        (*out).idx = pg::index_open(oid, ACCESS_SHARE_LOCK).cast();
                        (*out).workers_off = (crate::host::bindings().maint.sift_maint_workers_disabled)();
                        (*out).top_xid = pg::GetTopTransactionId();
                    }
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

#[inline]
fn xid_precedes(id1: u32, id2: u32) -> bool {
    if id1 < 3 || id2 < 3 { id1 < id2 } else { (id1.wrapping_sub(id2) as i32) < 0 }
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_seal_visible(
    rel: *mut HostRel,
    xmin: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: compares `xmin` against oldest non-removable transaction ID for `rel`.
        unsafe {
            let oldest = pg::GetOldestNonRemovableTransactionId(rel.cast());
            *out = xid_precedes(xmin, oldest);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be a valid open relation; `err` valid or null.
pub(crate) unsafe fn f2r_seal_snapshot(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: locks relation with `ShareRowExclusiveLock` and pushes transaction snapshot.
        unsafe {
            pg::LockRelationOid((*rel.cast::<pg::RelationData>()).rd_id, SHARE_ROW_EXCLUSIVE_LOCK);
            pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn f2r_pop_snapshot() {
    // SAFETY: pops active snapshot pushed by `f2r_seal_snapshot`.
    unsafe { pg::PopActiveSnapshot() };
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_upgrade_info(
    rel: *mut HostRel,
    out: *mut RootUpgradeInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: checks format version ceiling and relation F2 metadata eligibility.
        unsafe {
            let ceil = (&raw const sift_pg_base::pg::externs::sift_format_write_ceiling).read();
            let ver = (&raw const sift_pg_base::pg::externs::sift_format_version).read();
            let crt = &crate::host::bindings().crt;
            if ceil >= c_int::from(SIFT_F2_FMT_2_4)
                && ver >= c_int::from(SIFT_F2_FMT_2_4)
                && pg::RelationGetNumberOfBlocks(rel.cast()) != 0
                && (crt.sift_meta_is_f2)(rel)
            {
                (*out).eligible = true;
                (*out).minor = (crt.sift_meta_resolve_minor)(rel);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_manifest_version(rel: *mut HostRel, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: locks metapage in share mode, reads `manifest_version`, and unlocks/releases buffer.
        unsafe {
            let buf = lock_meta(rel, SIFT_BUF_LOCK_SHARE, true);
            let page = pg::BufferGetPage(buf).cast::<u8>();
            *out = page.add(SIFT_PAGE_DATA_OFF + SIFT_COL_META_MANIFEST_VER_OFF).cast::<u64>().read_unaligned();
            pg::UnlockReleaseBuffer(buf);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_try_meta_lock(
    rel: *mut HostRel,
    write: bool,
    out: *mut RootTryMetaLock,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut locked_buf: pg::Buffer = 0;
    let res = guard(|| {
        // SAFETY: conditionally locks metapage buffer and validates metadata.
        unsafe {
            let buf = pg::ReadBuffer(rel.cast(), METAPAGE_BLKNO);
            let locked = if write { pg::ConditionalLockBuffer(buf) } else { sift_blk_share_now(buf) };
            (*out).locked = locked;
            if locked {
                if !write {
                    sift_standby_recycled_attach();
                }
                locked_buf = buf;
                meta_validate(rel, pg::BufferGetPage(buf).cast::<u8>(), write);
                (*out).buf = buf;
            } else {
                pg::ReleaseBuffer(buf);
            }
        }
    })
    .map_err(SiftError::from);
    if res.is_err() && locked_buf != 0 {
        // SAFETY: unlock and release `locked_buf` on error, matching `pin.c` catch block.
        unsafe {
            (*out).locked = false;
            if locked_buf > 0 {
                pg::InterruptHoldoffCount += 1;
            }
            pg::UnlockReleaseBuffer(locked_buf);
        }
    }
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be a valid open relation; `err` valid or null.
pub(crate) unsafe fn f2r_seal_init(rel: *mut HostRel, hash: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: updates and WAL-logs `INIT_FORKNUM` metapage for unlogged relations.
        unsafe {
            if (*(*rel.cast::<pg::RelationData>()).rd_rel).relpersistence == RELPERSISTENCE_UNLOGGED {
                let ib = pg::ReadBufferExtended(
                    rel.cast(),
                    pg::ForkNumber::INIT_FORKNUM,
                    METAPAGE_BLKNO,
                    pg::ReadBufferMode::RBM_NORMAL,
                    ptr::null_mut(),
                );
                pg::LockBuffer(ib, pg::BufferLockMode::BUFFER_LOCK_EXCLUSIVE);
                let page = pg::BufferGetPage(ib).cast::<u8>();
                pg::CritSectionCount += 1;
                page.add(SIFT_PAGE_DATA_OFF + SIFT_COL_META_SCHEMA_HASH_OFF).cast::<u32>().write_unaligned(hash);
                let struct_size =
                    page.add(SIFT_PAGE_DATA_OFF + SIFT_COL_META_STRUCT_SIZE_OFF).cast::<u16>().read_unaligned();
                sift_meta_seal(page.cast::<[u8; BLCKSZ]>().as_mut(), usize::from(struct_size));
                pg::MarkBufferDirty(ib);
                pg::log_newpage_buffer(ib, true);
                pg::CritSectionCount -= 1;
                pg::UnlockReleaseBuffer(ib);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` or `smgr` must be valid, `build` must fill the 3 pages, `err` valid or null.
pub(crate) unsafe fn f2r_write_pages(
    rel: *mut HostRel,
    smgr: *mut c_void,
    fork: i32,
    use_wal: bool,
    build: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *const c_void),
    arg: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: allocates bulk-write pages, invokes `build`, writes all pages, and finishes bulk write.
        unsafe {
            let (smgr_rel, forknum) = if !rel.is_null() {
                let pg_rel = rel.cast::<pg::RelationData>();
                let smgr_ptr = if (*pg_rel).rd_smgr.is_null() {
                    pg::smgropen((*pg_rel).rd_locator, (*pg_rel).rd_backend)
                } else {
                    (*pg_rel).rd_smgr
                };
                (smgr_ptr, pg::ForkNumber::INIT_FORKNUM)
            } else {
                (smgr.cast::<pg::SMgrRelationData>(), pg::ForkNumber(fork as _))
            };
            let bulk = pg::smgr_bulk_start_smgr(smgr_rel, forknum, use_wal);
            const NBUFS: usize = (SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS) as usize;
            let mut bufs: [pg::BulkWriteBuffer; NBUFS] = [ptr::null_mut(); NBUFS];
            for slot in &mut bufs {
                let b = pg::smgr_bulk_get_buf(bulk);
                (*b).data.as_mut_ptr().cast::<u8>().write_bytes(0, BLCKSZ);
                *slot = b;
            }
            build(
                (*bufs[METAPAGE_BLKNO as usize]).data.as_mut_ptr().cast::<u8>(),
                (*bufs[SIFT_FIRST_SLAB_BLKNO as usize]).data.as_mut_ptr().cast::<u8>(),
                (*bufs[SIFT_FSM_BLKNO as usize]).data.as_mut_ptr().cast::<u8>(),
                arg,
            );
            for (b, &buf) in bufs.iter().enumerate() {
                pg::smgr_bulk_write(bulk, b as pg::BlockNumber, buf, true);
            }
            pg::smgr_bulk_finish(bulk);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_new_format(am: i32, out: *mut RootNewFormat, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads format version ceiling or new-relation format minor.
        unsafe {
            (*out).minor = if am_is_derived(am) {
                (&raw const sift_pg_base::pg::externs::sift_format_write_ceiling).read() as u16
            } else {
                (crate::host::bindings().crt.sift_new_relation_format_minor)()
            };
            (*out).block_size = BLCKSZ;
            #[cfg(feature = "testing")]
            {
                (*out).modern = !sift_test_legacy_part_tail.load(Ordering::Relaxed);
            }
            #[cfg(not(feature = "testing"))]
            {
                (*out).modern = true;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `error`, `msg`, and `out` must be valid pointers (`msg` has `capacity` bytes).
pub(crate) unsafe fn f2r_error_note(error: *const PgErrorData, msg: *mut u8, capacity: usize, out: *mut RootErrorNote) {
    // SAFETY: formats `error->message` (+ optional `: detail`) truncated safely at UTF-8/MB boundary.
    unsafe {
        let ed = &*error.cast::<pg::ErrorData>();
        let mut combined = [0u8; SIFT_COL_MAINT_ERR_LEN * 2];
        let msg_bytes = if ed.message.is_null() { &[][..] } else { CStr::from_ptr(ed.message).to_bytes() };
        let det_bytes = if ed.detail.is_null() { &[][..] } else { CStr::from_ptr(ed.detail).to_bytes() };
        let (src_ptr, src_len) = if !det_bytes.is_empty() {
            let mut pos = 0usize;
            let cap = combined.len() - 1;
            let n1 = msg_bytes.len().min(cap);
            combined[..n1].copy_from_slice(&msg_bytes[..n1]);
            pos += n1;
            for &b in b": " {
                if pos < cap {
                    combined[pos] = b;
                    pos += 1;
                }
            }
            let n2 = det_bytes.len().min(cap - pos);
            combined[pos..pos + n2].copy_from_slice(&det_bytes[..n2]);
            pos += n2;
            combined[pos] = 0;
            (combined.as_ptr(), pos)
        } else {
            (msg_bytes.as_ptr(), msg_bytes.len())
        };
        (*out).sqlstate = ed.sqlerrcode as u32;
        (*out).ts = pg::GetCurrentTimestamp();
        let clipped = pg::pg_mbcliplen(src_ptr.cast(), src_len as c_int, (capacity - 1) as c_int).max(0) as usize;
        opt_slice_mut(msg, clipped).copy_from_slice(opt_slice(src_ptr, clipped));
    }
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_refresh_info(
    rel: *mut HostRel,
    out: *mut RootRefreshInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads timestamp, recovery state, and whether `rel` is a derived AM.
        unsafe {
            let am = (*(*rel.cast::<pg::RelationData>()).rd_rel).relam;
            let cat = &*sift_pg_base::pg::externs::sift_catalog();
            (*out).ts = pg::GetCurrentTimestamp();
            (*out).recovery = pg::RecoveryInProgress();
            (*out).derived = am == cat.proj_am || am == cat.preagg_am || am == cat.scope_am;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be a valid open relation; `err` valid or null.
pub(crate) unsafe fn f2r_clear_refresh_error(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: clears derived refresh job error for `rel`.
        let oid = unsafe { (*rel.cast::<pg::RelationData>()).rd_id };
        (crate::host::bindings().maint.sift_maint_clear_job_err)(oid, SIFT_MK_DERIVED_REFRESH);
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

unsafe fn dlist_init(head: *mut pg::dlist_head) {
    // SAFETY: initializes circular doubly-linked list head to point to itself.
    unsafe {
        let h = &raw mut (*head).head;
        (*h).next = h;
        (*h).prev = h;
    }
}

unsafe fn dlist_push_tail(head: *mut pg::dlist_head, node: *mut pg::dlist_node) {
    // SAFETY: links `node` before `head->head`.
    unsafe {
        let h = &raw mut (*head).head;
        (*node).next = h;
        (*node).prev = (*h).prev;
        (*(*node).prev).next = node;
        (*h).prev = node;
    }
}

unsafe fn dlist_delete(node: *mut pg::dlist_node) {
    // SAFETY: unlinks `node` from its doubly-linked list.
    unsafe {
        (*(*node).prev).next = (*node).next;
        (*(*node).next).prev = (*node).prev;
    }
}

unsafe fn pin_slot_attach(pin: *mut CSiftF2PartPin, s: *mut CSiftF2PinSlot, slot: *mut *mut CSiftF2PartPin) {
    // SAFETY: attaches `s` onto `pin->holds`.
    unsafe {
        if !slot.is_null() {
            *slot = pin;
        }
        (*s).pin = pin;
        (*s).slot = slot;
        if pin.is_null() {
            return;
        }
        let holds = (&raw mut (*pin).holds).cast::<pg::dlist_head>();
        if (*holds).head.next.is_null() {
            dlist_init(holds);
        }
        dlist_push_tail(holds, &raw mut (*s).node);
    }
}

unsafe fn pin_slot_detach(s: *mut CSiftF2PinSlot) {
    // SAFETY: detaches `s` from its pin's hold list.
    unsafe {
        if (*s).pin.is_null() {
            return;
        }
        dlist_delete(&raw mut (*s).node);
        if !(*s).slot.is_null() {
            *(*s).slot = ptr::null_mut();
        }
        (*s).pin = ptr::null_mut();
        (*s).slot = ptr::null_mut();
    }
}

type SiftPinReplayFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut CSiftF2PartPin, u32);
type SiftPinPartOkFn = unsafe extern "C" fn(*mut c_void, *const c_void) -> bool;

#[repr(C)]
union FnCast<F: Copy> {
    raw: *const c_void,
    func: F,
}

unsafe fn pin_replay_one(
    rel: *mut HostRel,
    snap: *mut HostSnap,
    s: *mut F2Scan,
    replay: *const c_void,
    rarg: *mut c_void,
    pt: *const CPinPart,
    g: u32,
    preloaded: *const SiftPinReplayGranule,
) {
    // SAFETY: replays one granule either through `pt->host` callback or `scan_span`, restoring `F2Scan` fields on exit.
    unsafe {
        if !(*pt).host.is_null() {
            let f: SiftPinReplayFn = FnCast { raw: replay }.func;
            f(rarg, (*pt).host, (*pt).pin, g);
            return;
        }
        let sb = s.cast::<u8>();
        let part_slot = sb.add(F2SCAN_PART_OFF).cast::<*const c_void>();
        let tu_slot = sb.add(F2SCAN_TIDS_UNNEEDED_OFF).cast::<bool>();
        let pinwin_slot = sb.add(F2SCAN_PINWIN_OFF).cast::<*mut c_void>();
        let preloaded_slot = sb.add(F2SCAN_PRELOADED_OFF).cast::<*const SiftPinReplayGranule>();
        let part_sink = sb.add(F2SCAN_PART_SINK_OFF).cast::<*const c_void>().read_unaligned();

        let saved_part = part_slot.read_unaligned();
        let saved_tu = tu_slot.read();
        let saved_pinwin = pinwin_slot.read_unaligned();

        pinwin_slot.write_unaligned(ptr::null_mut());
        preloaded_slot.write_unaligned(preloaded);
        let pin_desc = (*(*pt).pin).desc.as_ptr().cast::<c_void>();
        part_slot.write_unaligned(pin_desc);
        tu_slot.write((*pt).tids_unneeded);

        let res = guard(|| {
            if !part_sink.is_null() {
                let mut tu = tu_slot.read();
                (crate::host::bindings().agg.sift_f2_call_part_sink)(&*s.cast(), pin_desc.cast(), false, &mut tu);
                tu_slot.write(tu);
            }
            scan_span(rel, s.cast(), (*pt).schema.cast(), (*pt).pin, &(*pt).pp, g, g + 1, ptr::null(), snap);
        });

        pinwin_slot.write_unaligned(saved_pinwin);
        preloaded_slot.write_unaligned(ptr::null());
        part_slot.write_unaligned(saved_part);
        tu_slot.write(saved_tu);

        if let Err(err) = res {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err::<(), SiftError>(err.into()));
        }
    }
}

/// # Safety
/// `w_ptr` and `cx_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_f2s3_pin_win_init_cx_try(
    w_ptr: *mut c_void,
    drop_cb: unsafe extern "C" fn(*mut c_void),
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: creates the pin window AllocSet and registers its reset callback.
        unsafe {
            let cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
                pg::CurrentMemoryContext.cast(),
                c"sift pin window".as_ptr(),
            );
            #[cfg(feature = "testing")]
            sift_pg_col::gran::host::sift_r3_cfilt_shm_ensure();
            sift_pg_base::pg::owned::sift_on_reset(&*cx, Some(drop_cb), w_ptr.cast());
            *cx_out = cx;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `c_part` must point to a valid `CPinPart`.
pub(crate) unsafe fn sift_f2s3_pin_win_release_part(c_part: *mut SiftPinPart) {
    // SAFETY: detaches and releases the pinned part if still held.
    unsafe {
        let p = &*c_part.cast::<CPinPart>();
        let pin = (*p.pin_slot).pin;
        if !pin.is_null() {
            pin_slot_detach(p.pin_slot);
            (*pin).ext_holds -= 1;
            sift_f2_pin_release(pin.cast());
        }
    }
}

/// # Safety
/// `arena` must point to a valid `CShmArena`.
pub(crate) unsafe fn sift_f2s3_pin_win_memo_new(arena: *mut SiftArena) -> *mut SiftStrMemo {
    // SAFETY: allocates zeroed `CStrMemo` from `arena`.
    unsafe { (*arena.cast::<CShmArena>()).alloc(SIFT_STR_MEMO_SIZE, SIFT_ARENA_ALIGN, true).cast() }
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_win_attach_part_try(
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const PartPreds,
    preds: *const SiftColPred,
    npreds: c_int,
    tids_unneeded: bool,
    host: *const c_void,
    c_part_out: *mut *mut SiftPinPart,
    part_gen_out: *mut u64,
    pp_cf_out: *mut *const SiftCfiltPred,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: allocates `CPinPart` + `CSiftF2PinSlot` in `cx` and attaches it to `pin`.
        unsafe {
            let p = pg::MemoryContextAllocZero(cx.cast(), size_of::<CPinPart>()).cast::<CPinPart>();
            (*p).pin = pin;
            let ps = pg::MemoryContextAlloc(cx.cast(), size_of::<CSiftF2PinSlot>()).cast::<CSiftF2PinSlot>();
            (*p).pin_slot = ps;
            pin_slot_attach(pin, ps, ptr::null_mut());
            (*pin).refcnt.set((*pin).refcnt.get() + 1);
            (*pin).ext_holds += 1;
            (*p).pp = *pp.cast::<CPartPreds>();
            (*p).pp.cd_map = ptr::null();
            (*p).preds = preds.cast();
            (*p).npreds = npreds;
            (*p).schema = schema;
            (*p).tids_unneeded = tids_unneeded;
            (*p).host = host;
            *c_part_out = p.cast();
            *part_gen_out = (*pin).part_gen;
            *pp_cf_out = (*pp.cast::<CPartPreds>()).cf.cast();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `schema`, `pp`, `want`, and `eligible` must be valid pointers.
pub(crate) unsafe fn f2e_pin_eligible(
    schema: *const SiftColSchema,
    pp: *const PartPreds,
    granule: u32,
    want: *const bool,
    ncols: i32,
    eligible: *mut bool,
) {
    // SAFETY: checks whether all wanted columns are eligible for pinned decoding.
    unsafe {
        *eligible = true;
        let sc = &*schema.cast::<CSiftColSchema<SiftColDef>>();
        let cols = sc.cols();
        let pp = &*pp.cast::<CPartPreds>();
        for k in 0..ncols.max(0) as usize {
            if !*want.add(k) {
                continue;
            }
            let col = &cols[k];
            let has_path = !col.path_bytes().is_empty();
            let has_kinds =
                col.store != SIFT_COLS_VAR && has_path && col.lane == 0 && (col.flags & SIFT_COLD_DERIVED) == 0;
            let is_wide = col.lanes > 1;
            if sift_f2_exc_has(pp.exc, pp.nexc, granule, k as c_int) || (has_path && (!has_kinds || is_wide)) {
                *eligible = false;
                break;
            }
        }
    }
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_win_take_check_try(
    s: *mut F2Scan,
    pin: *mut CSiftF2PartPin,
    pp: *const PartPreds,
    g: u32,
    decided: *const bool,
    px: *const SiftPendDelIndex,
    part_ok: *const c_void,
    part_arg: *mut c_void,
    ok_out: *mut bool,
    preds_out: *mut *const SiftColPred,
    npreds_out: *mut c_int,
    tids_unneeded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: checks whether granule `g` of `pin` can be taken by the pin window.
        unsafe {
            let sb = s.cast::<u8>();
            let cands = sb.add(F2SCAN_CANDS_OFF).cast::<*const c_void>().read_unaligned();
            let bridge = sb.add(F2SCAN_BRIDGE_OFF).cast::<*const c_void>().read_unaligned();
            let sink = sb.add(F2SCAN_SINK_OFF).cast::<*const c_void>().read_unaligned();
            let sink_maybe = sb.add(F2SCAN_SINK_MAYBE_OFF).cast::<bool>().read();
            let heap_decide = sb.add(F2SCAN_HEAP_DECIDE_OFF).cast::<bool>().read();
            let survey = sb.add(F2SCAN_SURVEY_OFF).cast::<bool>().read();
            let npreds = sb.add(F2SCAN_NPREDS_OFF).cast::<c_int>().read_unaligned();
            let cf_ok = sb.add(F2SCAN_CF_OK_OFF).cast::<bool>();
            let preds = sb.add(F2SCAN_PREDS_OFF).cast::<*const CColPred>().read_unaligned();
            let tids_unneeded = sb.add(F2SCAN_TIDS_UNNEEDED_OFF).cast::<bool>().read();
            let pp = &*pp.cast::<CPartPreds>();
            let part_ok_fn: SiftPinPartOkFn = FnCast { raw: part_ok }.func;
            let mut ok = px.is_null()
                && cands.is_null()
                && bridge.is_null()
                && !sink.is_null()
                && !sink_maybe
                && !heap_decide
                && !survey
                && sift_cdi_map_granule(pp.cd_map.cast(), g).is_null()
                && (pp.sub_km.is_null() || (pp.sub_plan.is_null() && !pp.sub_time_use))
                && part_ok_fn(part_arg, (*pin).desc.as_ptr().cast());
            let mut k = 0usize;
            while ok && k < npreds.max(0) as usize {
                let pr = &*preds.add(k);
                if !*decided.add(k)
                    && (!*cf_ok.add(k)
                        || (pr.op != ABI_COLOP_KEY_EXISTS as i32 && sift_f2_exc_has(pp.exc, pp.nexc, g, pr.col)))
                {
                    ok = false;
                }
                k += 1;
            }
            *ok_out = ok;
            *preds_out = preds.cast();
            *npreds_out = npreds;
            *tids_unneeded_out = tids_unneeded;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_win_table_preds_try(
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    preds: *const SiftColPred,
    npreds: c_int,
    tcf_out: *mut *mut SiftCfiltPred,
    tcf_ok_out: *mut *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: compiles column filter predicates into `cx`.
        unsafe {
            let n = npreds.max(1) as usize;
            let compiled = pg::MemoryContextAlloc(cx.cast(), n * size_of::<CSiftCfiltPred>()).cast::<CSiftCfiltPred>();
            let valid = pg::MemoryContextAllocZero(cx.cast(), n * size_of::<bool>()).cast::<bool>();
            let sc = &*schema.cast::<CSiftColSchema<SiftColDef>>();
            let cols = sc.cols();
            let preds = preds.cast::<CColPred>();
            let mut ok = true;
            let mut k = 0usize;
            while ok && k < npreds.max(0) as usize {
                let pr = preds.add(k);
                let col_def = (&raw const cols[(*pr).col as usize]).cast::<CSiftColDef>();
                let v = sift_pg_col::gran::tramps::sift_cfilt_compile(compiled.add(k).cast(), col_def, pr.cast());
                *valid.add(k) = v;
                ok = v;
                k += 1;
            }
            *tcf_out = compiled.cast();
            *tcf_ok_out = valid;
            *ok_out = ok;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2e_pin_predicates(
    cx: *mut HostMemCtx,
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    pin: *const CSiftF2PartPin,
    preds: *const CColPred,
    filters: *mut c_void,
    valid: *const bool,
    pp: *mut CPartPreds,
    exceptions: *const CVariantExcSummary,
    count: i32,
    nexc: i32,
    reuse: bool,
    ready: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: prepares per-part `CPartPreds` filter array for the pin window.
        unsafe {
            *pp = CPartPreds::new_zeroed();
            let col_map = pin.cast::<u8>().add(PART_PIN_COL_MAP_OFF).cast::<*const c_void>().read_unaligned();
            *ready = col_map.is_null();
            if *ready {
                (*pp).exc = exceptions;
                (*pp).nexc = nexc;
                if reuse {
                    (*pp).cf = filters.cast();
                } else if count > 0 {
                    let old = pg::CurrentMemoryContext;
                    pg::CurrentMemoryContext = cx.cast();
                    let n = count as usize;
                    let cf_bytes = n * size_of::<CSiftCfiltPred>();
                    let dst = pg::palloc(cf_bytes).cast::<u8>();
                    opt_slice_mut(dst, cf_bytes).copy_from_slice(opt_slice(filters.cast::<u8>(), cf_bytes));
                    (*pp).cf = dst.cast();
                    let part = pin.cast::<u8>().add(PART_PIN_PART_OFF).cast::<*const c_void>().read_unaligned();
                    let _ = sift_f2_part_cfilt(
                        rel,
                        part.cast(),
                        schema.cast(),
                        (*pp).exc,
                        nexc,
                        preds,
                        count,
                        valid,
                        (*pp).cf,
                    );
                    pg::CurrentMemoryContext = old;
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
pub(crate) unsafe fn f2e_pin_reserve(
    cx: *mut HostMemCtx,
    part: *mut sift_pg_col::host::types::CSiftPart,
    decided: *const bool,
    want: *mut bool,
    slot: *mut CPinSlot,
    capacity: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: marks undecided predicate columns as wanted and grows `slot->slab` if needed.
        unsafe {
            let p = &*part.cast::<CPinPart>();
            for k in 0..p.npreds.max(0) as usize {
                if decided.is_null() || !*decided.add(k) {
                    let col = (*p.preds.add(k)).col as usize;
                    *want.add(col) = true;
                }
            }
            if capacity > (*slot).slab_cap {
                let slab = sift_pg_base::pg::server::MemoryContextAllocAligned(
                    cx,
                    capacity,
                    SIFT_ARENA_ALIGN,
                    MCXT_ALLOC_HUGE,
                );
                if !(*slot).slab.is_null() {
                    pg::pfree((*slot).slab);
                }
                (*slot).slab = slab.cast();
                (*slot).slab_cap = capacity;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `view` and `want` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2e_pin_dicts(view: *mut CGranuleView, want: *const bool, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: prepares granule dictionaries for wanted columns.
        unsafe { sift_granule_prepare_dicts(view.as_mut(), want) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_win_replay_try(
    rel: *mut HostRel,
    snap: *mut HostSnap,
    scan: *mut F2Scan,
    replay: *const c_void,
    replay_arg: *mut c_void,
    c_part: *const SiftPinPart,
    g: u32,
    preloaded: *const SiftPinReplayGranule,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: replays one granule through `pin_replay_one`.
        unsafe { pin_replay_one(rel, snap, scan, replay, replay_arg, c_part.cast(), g, preloaded) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_win_drain_batch_try(
    rel: *mut HostRel,
    snap: *mut HostSnap,
    scan: *mut F2Scan,
    replay: *const c_void,
    replay_arg: *mut c_void,
    c_part: *const SiftPinPart,
    gids: *const u32,
    decideds: *const *const bool,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: opens a batch of lazy granules, loads remaining columns, and replays each granule.
        unsafe {
            let mut batch: [CSiftLazyGranule; SIFT_GRANULE_READ_BATCH] =
                core::array::from_fn(|_| CSiftLazyGranule::new_zeroed());
            if (&raw const pg::InterruptPending).read() != 0 {
                pg::ProcessInterrupts();
            }
            let pt = &*c_part.cast::<CPinPart>();
            let pin_bytes = pt.pin.cast::<u8>();
            let part = pin_bytes.add(PART_PIN_PART_OFF).cast::<*const c_void>().read_unaligned();
            let gdir = pin_bytes.add(PART_PIN_GDIR_OFF).cast::<*const c_void>().read_unaligned();
            sift_pg_col::gran::tramps::sift_lazy_granule_open_batch(
                rel,
                part.cast(),
                gdir.cast(),
                gids,
                n,
                batch.as_mut_ptr().cast(),
            );
            for j in 0..n.max(0) as usize {
                let pr = CPinReplayGranule { lg: &raw mut batch[j], decided: *decideds.add(j) };
                load_rest(rel, scan.cast(), pt.schema.cast(), &raw mut batch[j], pr.decided, !pt.tids_unneeded);
                pin_replay_one(rel, snap, scan, replay, replay_arg, pt, *gids.add(j), (&raw const pr).cast());
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `defs` and `leaves` must be valid for `nleaves` entries.
pub(crate) unsafe fn sift_f2s3_pin_win_json_has_kinds(
    defs: *const CSiftColDef,
    leaves: *const c_int,
    nleaves: c_int,
) -> bool {
    // SAFETY: checks whether any listed leaf has JSON kind tracking.
    unsafe {
        let defs = defs.cast::<SiftColDef>();
        for i in 0..nleaves.max(0) as usize {
            let d = &*defs.add(*leaves.add(i) as usize);
            if d.store != SIFT_COLS_VAR
                && !d.path_bytes().is_empty()
                && d.lane == 0
                && (d.flags & SIFT_COLD_DERIVED) == 0
            {
                return true;
            }
        }
        false
    }
}

/// # Safety
/// `scan` must point to a valid `F2Scan`.
pub(crate) unsafe fn sift_f2s3_pin_win_scan_cx_swap(scan: *mut F2Scan, new_cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: swaps `scan->caller_cx`.
    unsafe {
        let slot = scan.cast::<u8>().add(F2SCAN_CALLER_CX_OFF).cast::<*mut HostMemCtx>();
        let old = slot.read_unaligned();
        slot.write_unaligned(new_cx);
        old
    }
}

/// # Safety
/// `c_part`, `npreds_out`, `cf_out`, and `cf_stride_out` must be valid pointers.
pub(crate) unsafe fn sift_f2s3_pin_slot_part_preds(
    c_part: *const SiftPinPart,
    npreds_out: *mut c_int,
    cf_out: *mut *const SiftCfiltPred,
    cf_stride_out: *mut usize,
) {
    // SAFETY: reads predicate count, filter pointer, and stride from `CPinPart`.
    unsafe {
        let p = &*c_part.cast::<CPinPart>();
        *npreds_out = p.npreds;
        *cf_out = p.pp.cf.cast();
        *cf_stride_out = size_of::<CSiftCfiltPred>();
    }
}

/// # Safety
/// `err` must point to a valid `CShmErr`.
pub(crate) unsafe fn sift_f2s3_pin_slot_err_serial(err: *mut SiftErr, k: c_int) {
    // SAFETY: fills `CShmErr` with `SIFT_ERR_SERIAL`.
    unsafe {
        sift_err_fill(
            err.cast::<CShmErr>(),
            SIFT_ERR_SERIAL,
            k as u32,
            0,
            c"a predicate the stored chunk cannot test".as_ptr(),
        );
    }
}

/// # Safety
/// All non-null pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s3_pin_slot_decode_view_a(
    c_part: *const SiftPinPart,
    view: *const CGranuleView,
    nrows_gran: u32,
    arena: *mut SiftArena,
    err: *mut SiftErr,
    memo: *const SiftStrMemo,
    leaf: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut ColView,
) -> bool {
    // SAFETY: delegates to `sift_f2_decode_view_a` for column `leaf`.
    unsafe {
        let p = &*c_part.cast::<CPinPart>();
        let sc = &*p.schema.cast::<CSiftColSchema<SiftColDef>>();
        let col = (&raw const sc.cols()[leaf as usize]).cast();
        sift_f2_decode_view_a(arena, err, memo, col, view, leaf, nrows_gran as c_int, codes, rows, nrows, out.cast())
    }
}
