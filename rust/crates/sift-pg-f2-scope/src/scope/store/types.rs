//! Exact C ABI struct mirrors and thin leaf externs for scope storage,
//! COW root, tail relocation, and build-scan runtime modules.

pub(crate) use crate::scope::store::pg::sift_pg_base_readiness_eval;
pub(crate) use crate::scope::store::pg::sift_pg_bridge_coverage;
pub(crate) use crate::scope::store::pg::sift_pg_buffile_close;
pub(crate) use crate::scope::store::pg::sift_pg_buffile_create_temp;
pub(crate) use crate::scope::store::pg::sift_pg_buffile_read_exact;
pub(crate) use crate::scope::store::pg::sift_pg_buffile_write;
pub(crate) use crate::scope::store::pg::sift_pg_bulk_run_eligible;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_compat_flags;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_high_water;
pub(crate) use crate::scope::store::pg::sift_pg_derived_get;
pub(crate) use crate::scope::store::pg::sift_pg_derived_ledger_account_part;
pub(crate) use crate::scope::store::pg::sift_pg_derived_ledger_write_below;
pub(crate) use crate::scope::store::pg::sift_pg_derived_move_idle_tail;
pub(crate) use crate::scope::store::pg::sift_pg_derived_tail_cut;
pub(crate) use crate::scope::store::pg::sift_pg_derived_tail_take_extents;
pub(crate) use crate::scope::store::pg::sift_pg_f2_gate;
pub(crate) use crate::scope::store::pg::sift_pg_fileset_create_parts;
pub(crate) use crate::scope::store::pg::sift_pg_fileset_export_close;
pub(crate) use crate::scope::store::pg::sift_pg_fileset_open_parts_rd;
pub(crate) use crate::scope::store::pg::sift_pg_fsm_alloc_below;
pub(crate) use crate::scope::store::pg::sift_pg_fsm_move_meta_below;
pub(crate) use crate::scope::store::pg::sift_pg_fsm_note_orphans;
pub(crate) use crate::scope::store::pg::sift_pg_fsm_release;
pub(crate) use crate::scope::store::pg::sift_pg_gen_map_init;
pub(crate) use crate::scope::store::pg::sift_pg_hold_interrupts;
pub(crate) use crate::scope::store::pg::sift_pg_horizon_vac_begin;
pub(crate) use crate::scope::store::pg::sift_pg_index_ready_ok;
pub(crate) use crate::scope::store::pg::sift_pg_limit_exceeded_err;
pub(crate) use crate::scope::store::pg::sift_pg_manifest_commit_scopes;
pub(crate) use crate::scope::store::pg::sift_pg_manifest_read_scopes;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_create_exact;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_parent;
pub(crate) use crate::scope::store::pg::sift_pg_meta_map;
pub(crate) use crate::scope::store::pg::sift_pg_part_blocks;
pub(crate) use crate::scope::store::pg::sift_pg_part_move_tail;
pub(crate) use crate::scope::store::pg::sift_pg_part_move_tail_guarded;
pub(crate) use crate::scope::store::pg::sift_pg_part_write_scope;
pub(crate) use crate::scope::store::pg::sift_pg_plan_cache_get;
pub(crate) use crate::scope::store::pg::sift_pg_plan_cache_get_plan;
pub(crate) use crate::scope::store::pg::sift_pg_read_next_fxid;
pub(crate) use crate::scope::store::pg::sift_pg_readiness_env;
pub(crate) use crate::scope::store::pg::sift_pg_rel_locator_copy;
pub(crate) use crate::scope::store::pg::sift_pg_rel_nblocks;
pub(crate) use crate::scope::store::pg::sift_pg_scan_build_on_granule;
pub(crate) use crate::scope::store::pg::sift_pg_scan_build_try_preagg;
pub(crate) use crate::scope::store::pg::sift_pg_scan_granule_done;
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::sift_pg_scan_pair_fold;
pub(crate) use crate::scope::store::pg::sift_pg_scan_parts_add;
pub(crate) use crate::scope::store::pg::sift_pg_scan_parts_new;
pub(crate) use crate::scope::store::pg::sift_pg_scan_sibling_preagg_open;
pub(crate) use crate::scope::store::pg::sift_pg_scan_source;
pub(crate) use crate::scope::store::pg::sift_pg_scope_am_ref;
pub(crate) use crate::scope::store::pg::sift_pg_scope_am_ref_header;
pub(crate) use crate::scope::store::pg::sift_pg_source_next;
pub(crate) use crate::scope::store::pg::sift_pg_struct_walk_partitions;
pub(crate) use crate::scope::store::pg::sift_pg_tail_blocks_from;
pub(crate) use crate::scope::store::pg::sift_pg_tail_write_below_cut;
pub(crate) use crate::scope::store::pg::sift_pg_tail_write_preferred;
pub(crate) use crate::scope::store::pg::sift_pg_transform_part_blocks;
pub(crate) use crate::scope::store::pg::sift_pg_uncommitted_track_extents;
pub(crate) use crate::scope::store::pg::sift_pg_uncommitted_track_part_guard;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

pub(crate) use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::SiftScopePoolC;
use crate::shared::CSiftPartitionEntry;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use crate::scope::store::scan_storage::CSiftScopeStorage;

/// Exact C ABI mirror of `ScopeObjectOutput` (1480 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeObjectOutput {
    pub pool: SiftScopePoolC,
    pub limit: u64,
}

/// Exact C ABI mirror of `SiftPartHeaderData` (104 bytes).
pub(crate) use crate::shared::CPartHeaderData;

/// Exact C ABI mirror of `SiftPart` (264 bytes).
pub(crate) use crate::shared::CSiftPart;

pub(crate) use crate::shared::CSecInput;

/// Exact C ABI mirror of `SiftPartMove` (40 bytes).
pub(crate) use crate::shared::CPartMove as CSiftPartMove;

/// Prefix of `SiftDerivedBuild` up to `cow_clean` at offset 361.
#[repr(C)]
pub(crate) struct CDerivedBuildCow {
    pub _pad: [u8; 361],
    pub cow_clean: bool,
}

/// Exact C ABI mirror of `SiftScopeInputPart` (328 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeInputPart {
    pub d: CSiftPartDesc,
    pub part_id: u64,
    pub base: u32,
    pub _pad: u32,
}

/// Exact C ABI mirror of `SiftScopeInput` (4056 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeInput {
    pub files: [u8; 44],
    pub _pad0: [u8; 4],
    pub(crate) local: [CScopeInputPart; 12],
    pub has_l0: bool,
    pub _pad1: [u8; 3],
    pub nparts: u32,
    pub granules: u32,
    pub ndistinct_parts: u32,
    pub first_part_id: u64,
    pub last_part_id: u64,
    pub rows: u64,
    pub pages: u64,
    pub max_gen: u64,
    pub multi_part_ids: bool,
    pub _pad2: [u8; 7],
    pub frontier: *const CScopeInput,
}

/// Exact C ABI mirror of `SiftScopePartSource` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopePartSource {
    pub nparts: u32,
    pub granules: u32,
    pub max_gen: u64,
    pub active_gen: u64,
    pub active_part_id: u64,
    pub multi_part_ids: bool,
    pub _pad: [u8; 7],
    pub arg: *mut c_void,
    pub write: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub write_owners: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
}

/// Exact C ABI mirror of `SiftScopeCursor` (232 bytes under testing, 216 otherwise).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeCursor {
    pub input: *mut CScopeInput,
    pub file: *mut sift_abi::HostBufFile,
    pub cx: *mut sift_abi::HostMemCtx,
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub cfg: *const c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub pm: *mut c_void,
    pub part: *mut crate::scope::store::structs::CScopeParts,
    pub stats: *mut c_void,
    pub(crate) source: CScopePartSource,
    pub peak: usize,
    #[cfg(feature = "testing")]
    pub descriptors: u32,
    #[cfg(feature = "testing")]
    pub max_parts: u32,
    #[cfg(feature = "testing")]
    pub granule_visits: u64,
    pub samples: u32,
    pub _pad0: u32,
    pub dim_zones: u64,
    pub opened: u32,
    pub windows: u32,
    pub max_window: u32,
    pub _pad1: u32,
    pub directory_bytes: u64,
    pub zone_bytes: u64,
    pub index: u32,
    pub next: u32,
}

/// Exact C ABI mirror of `SiftManifestRead` (32 bytes).
#[repr(C)]
pub(crate) struct CManifestRead {
    pub entries: *const CSiftPartitionEntry,
    pub n: i32,
    pub _pad: u32,
    pub version: u64,
    pub _rest: u64,
}

/// Exact C ABI mirror of `SiftSourcePage` (5000 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSourcePage {
    pub _pad0: u32,
    pub n: u32,
    pub parts: [CSiftPartDesc; 16],
}

/// Exact C ABI mirror of `SiftScopePartMapEntry` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// Exact C ABI mirror of `SiftGenMap` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CGenMap {
    pub gen_arr: *mut u64,
    pub val_arr: *mut u32,
    pub mask: u32,
    pub _pad: u32,
}

/// Exact C ABI mirror of `SiftScopeGranSource` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeGranSource {
    pub raw: [u64; 8],
}

/// Exact C ABI mirror of `SiftScopeStorage` full layout (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeStorageFull {
    pub base: *mut c_void,
    pub summaries: *mut c_void,
    pub summary_gen: u64,
    pub build: *mut crate::scope::store::abi::CDerivedBuild,
    pub publication_cost: u64,
}

/// Exact C ABI mirror of `SiftScopeWrite` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeWrite {
    pub append: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u64)>,
    pub arg: *mut c_void,
    pub len: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub write_at: Option<unsafe extern "C" fn(*mut c_void, u64, *const c_void, u64)>,
    pub mark: Option<unsafe extern "C" fn(*mut c_void, u64, u64, u16)>,
    pub mark_reused: Option<unsafe extern "C" fn(*mut c_void, u64, u64, u16) -> bool>,
    pub reference_reused: bool,
    pub _pad: [u8; 7],
    pub borrow: *const c_void,
    pub borrow_source: *const c_void,
    pub stop: Option<unsafe extern "C" fn() -> bool>,
}

const _: () = {
    assert!(size_of::<CScopeObjectOutput>() == 1480);
    assert!(offset_of!(CScopeObjectOutput, limit) == 1472);
    assert!(size_of::<CSiftPart>() == 264);
    assert!(offset_of!(CSiftPart, extents) == 120);
    assert!(offset_of!(CSiftPart, header_blk) == 136);
    assert!(offset_of!(CSiftPart, nextlist_pages) == 152);
    assert!(offset_of!(CSiftPart, is_packed) == 172);
    assert!(offset_of!(CSiftPart, remote) == 176);
    assert!(offset_of!(CSiftPart, read_uncached) == 209);
    assert!(size_of::<CSecInput>() == 48);
    assert!(offset_of!(CSecInput, fill) == 32);
    assert!(size_of::<CSiftPartMove>() == 40);
    assert!(size_of::<CScopeInputPart>() == 328);
    assert!(size_of::<CScopeInput>() == 4056);
    assert!(offset_of!(CScopeInput, nparts) == 3988);
    assert!(offset_of!(CScopeInput, max_gen) == 4032);
    assert!(offset_of!(CScopeInput, frontier) == 4048);
    assert!(size_of::<CScopePartSource>() == 64);
    assert!(size_of::<CSourcePage>() == 5000);
    assert!(size_of::<CScopeStorageFull>() == 40);
    assert!(offset_of!(CScopeStorageFull, publication_cost) == 32);
    assert!(size_of::<CScopeWrite>() == 88);
    #[cfg(feature = "testing")]
    assert!(size_of::<CScopeCursor>() == 232);
    #[cfg(not(feature = "testing"))]
    assert!(size_of::<CScopeCursor>() == 216);
};

#[inline]
pub(crate) fn sift_pg_maint_step_spent() -> bool {
    sift_maint_step_spent(sift_f2_step_budget())
}

#[inline]
pub(crate) fn sift_pg_maint_step_can_reserve_since(
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    sift_maint_step_can_reserve_since(sift_f2_step_budget(), cost, count_write, started)
}

#[inline]
pub(crate) fn sift_pg_mem_budget_maint(div: i32, min_mb: i32) -> u64 {
    crate::host::sift_mem_budget_bytes(2, div, min_mb) as u64
}

pub(crate) use crate::host::sift_fsm_meta_move_set as sift_pg_fsm_meta_move_set;

#[inline]
pub(crate) unsafe fn sift_pg_horizon_vac_end(rel: *mut HostRel) {
    unsafe { crate::host::sift_horizon_vacuum_read_end(rel) };
}

#[inline]
pub(crate) unsafe fn sift_pg_uncommitted_abort_quiet(guard: *mut sift_abi::HostBuildGuard) {
    unsafe { crate::host::sift_uncommitted_guard_abort_quiet(guard.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_scan_sibling_preagg_close(sp: *mut c_void) {
    unsafe { crate::scope::store::sibling_preagg_rt::sift_f2s_sibling_preagg_close(sp.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_gen_map_put(gm: *mut CGenMap, gen_val: u64, val: u32) {
    unsafe { crate::scope::store::slot_rt::sift_f2s_gen_map_put(gm, gen_val, val) };
}

pub(crate) use sift_derived_part_hi_block as sift_pg_derived_part_hi_block;
pub(crate) use sift_derived_part_touches_tail as sift_pg_derived_part_touches_tail;
pub(crate) use sift_maint_step_active as sift_pg_maint_step_active;
pub(crate) use sift_maint_step_lock_waiter as sift_pg_maint_step_lock_waiter;
pub(crate) use sift_meta_is_f2 as sift_pg_meta_is_f2;
pub(crate) use sift_scope_am_owner as sift_pg_scope_am_owner;
pub(crate) use sift_scope_build_reports_granule as sift_pg_scan_build_reports;
pub(crate) use sift_source_begin as sift_pg_source_begin;

#[inline]
pub(crate) unsafe fn sift_scope_am_owner(st: *const CSiftScopeStorage) -> *mut c_void {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::scope::common`.
    unsafe { crate::f2::scope::common::sift_scope_am_owner(st.cast()) }
}

use crate::f2::scope::store::pg_leaf::sift_f2_step_budget;

#[inline]
pub(crate) fn sift_maint_step_spent(budget: u64) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_spent(budget)
}

#[inline]
fn sift_maint_step_can_reserve_since(
    budget: u64,
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_can_reserve_since(budget, cost, count_write, started)
}

#[inline]
pub(crate) fn sift_maint_step_active() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_active()
}

#[inline]
pub(crate) fn sift_maint_step_lock_waiter() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_lock_waiter()
}

pub(crate) use crate::f2::preagg::lookup::orch::sift_meta_is_f2;

pub(crate) use crate::f2::preagg::derived_maint_api::tail::sift_derived_part_hi_block;

pub(crate) use crate::f2::preagg::derived_maint_api::tail::sift_derived_part_touches_tail;

#[inline]
pub(crate) unsafe fn sift_source_begin(c: *mut c_void, e: *const CSiftPartitionEntry) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_source_begin(c.cast(), e.cast()) }
}

pub(crate) use crate::f2::cube::api::sift_scope_build_reports_granule;

#[inline]
pub(crate) fn extent_slots(version: u16, nchunks: u16) -> u32 {
    if version >= 6 {
        2 * u32::from(nchunks) + 6
    } else {
        2 * u32::from(nchunks) + 5
    }
}

#[inline]
pub(crate) fn payload_pages(bytes: u64) -> u64 {
    let p = crate::scope::store::SIFT_PAGE_PAYLOAD as u64;
    if bytes == 0 { 0 } else { bytes.div_ceil(p) }
}

pub(crate) unsafe fn enter_temp_mcxt_vac(
    rel: *mut HostRel,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<(*mut sift_abi::HostMemCtx, *mut sift_abi::HostMemCtx), SiftStatus> {
    let (cx, old) = unsafe { crate::scope::store::pg_leaf::enter_temp_mcxt(name, err)? };
    let st = unsafe { sift_pg_horizon_vac_begin(rel, err) };
    if st != SiftStatus::Ok {
        let _ = unsafe { crate::scope::store::pg_leaf::sift_pg_mcxt_switch(old.cast()) };
        let _ = unsafe { crate::scope::store::pg_leaf::sift_host_pg_mcxt_delete(cx.cast(), err) };
        return Err(st);
    }
    Ok((cx.cast(), old.cast()))
}
