//! Exact C ABI struct mirrors and thin leaf externs for Wave 2 storage,
//! COW root, tail relocation, and build-scan runtime modules.

#[cfg(feature = "testing")]
pub(crate) use super::pg_host::sift_pg_scan_pair_fold;
pub(crate) use super::pg_host::{
    sift_pg_base_readiness_eval, sift_pg_bridge_coverage, sift_pg_buffile_close,
    sift_pg_buffile_create_temp, sift_pg_buffile_read_exact, sift_pg_buffile_write,
    sift_pg_bulk_run_eligible, sift_pg_col_meta_compat_flags, sift_pg_col_meta_high_water,
    sift_pg_derived_get, sift_pg_derived_ledger_account_part, sift_pg_derived_ledger_write_below,
    sift_pg_derived_move_idle_tail, sift_pg_derived_tail_cut, sift_pg_derived_tail_take_extents,
    sift_pg_f2_gate, sift_pg_fileset_create_parts, sift_pg_fileset_export_close,
    sift_pg_fileset_open_parts_rd, sift_pg_fsm_alloc_below, sift_pg_fsm_move_meta_below,
    sift_pg_fsm_note_orphans, sift_pg_fsm_release, sift_pg_gen_map_init, sift_pg_hold_interrupts,
    sift_pg_horizon_vac_begin, sift_pg_index_ready_ok, sift_pg_limit_exceeded_err,
    sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes, sift_pg_mcxt_create_exact,
    sift_pg_mcxt_parent, sift_pg_meta_map, sift_pg_part_blocks, sift_pg_part_move_tail,
    sift_pg_part_move_tail_guarded, sift_pg_part_write_scope, sift_pg_phase_visit_store,
    sift_pg_plan_cache_get, sift_pg_plan_cache_get_plan, sift_pg_read_next_fxid,
    sift_pg_readiness_env, sift_pg_rel_locator_copy, sift_pg_rel_nblocks,
    sift_pg_scan_build_on_granule, sift_pg_scan_build_try_preagg, sift_pg_scan_granule_done,
    sift_pg_scan_parts_add, sift_pg_scan_parts_new, sift_pg_scan_sibling_preagg_open,
    sift_pg_scan_source, sift_pg_scope_am_ref, sift_pg_scope_am_ref_header, sift_pg_source_next,
    sift_pg_struct_walk_partitions, sift_pg_tail_blocks_from, sift_pg_tail_write_below_cut,
    sift_pg_tail_write_preferred, sift_pg_transform_part_blocks, sift_pg_uncommitted_track_extents,
    sift_pg_uncommitted_track_part_guard,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

pub(crate) use sift_abi::ffi::CSiftExtent;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::SiftScopePoolC;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};

use super::scan_storage::CSiftScopeStorage;

/// Exact C ABI mirror of `ScopeObjectOutput` (1480 bytes).
#[repr(C)]
pub(crate) struct CScopeObjectOutput {
    pub pool: SiftScopePoolC,
    pub limit: u64,
}

/// Exact C ABI mirror of `SiftPartHeaderData` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPartHeaderData {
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

/// Exact C ABI mirror of `SiftPart` (264 bytes).
#[repr(C)]
pub(crate) struct CSiftPart {
    pub hdr: CPartHeaderData,
    pub _pin: *mut c_void,
    pub _secdir: *mut c_void,
    pub extents: *mut CSiftExtent,
    pub _pagestart: *mut u64,
    pub header_blk: u32,
    pub _pad0: u32,
    pub _extlist_pages: *mut u32,
    pub nextlist_pages: i32,
    pub _pad1: u32,
    pub _inline_payload: *mut c_char,
    pub _inline_len: u32,
    pub is_packed: bool,
    pub _pack_slot: u8,
    pub _pad2: [u8; 2],
    pub remote: *mut c_void,
    pub _pad3: [u8; 25],
    pub read_uncached: bool,
    pub _tail: [u8; 54],
}

/// Exact C ABI mirror of `SiftSecInput` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftSecInput {
    pub tag: u16,
    pub flags: u16,
    pub _pad0: u32,
    pub data: *const c_void,
    pub len: u64,
    pub inline_in_header: bool,
    pub _pad1: [u8; 7],
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    pub fill_arg: *mut c_void,
}

impl CSiftSecInput {
    #[inline]
    pub(crate) fn from_bytes(tag: u16, data: *const c_void, len: u64) -> Self {
        Self {
            tag,
            flags: 1,
            _pad0: 0,
            data,
            len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        }
    }

    #[inline]
    pub(crate) fn from_fill(
        tag: u16,
        flags: u16,
        len: u64,
        fill: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char),
        fill_arg: *mut c_void,
    ) -> Self {
        Self {
            tag,
            flags,
            _pad0: 0,
            data: ptr::null(),
            len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: Some(fill),
            fill_arg,
        }
    }
}

/// Exact C ABI mirror of `SiftPartMove` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftPartMove {
    pub header_blk: u32,
    pub _pad0: u32,
    pub made: *mut CSiftExtent,
    pub nmade: i32,
    pub _pad1: u32,
    pub freed: *mut CSiftExtent,
    pub nfreed: i32,
    pub _pad2: u32,
}

/// Prefix of `SiftDerivedBuild` up to `cow_clean` at offset 361.
#[repr(C)]
pub(crate) struct CDerivedBuildCow {
    pub _pad: [u8; 361],
    pub cow_clean: bool,
}

/// Exact C ABI mirror of `SiftScopeInputPart` (328 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeInputPart {
    pub d: CSiftPartDesc,
    pub part_id: u64,
    pub base: u32,
    pub _pad: u32,
}

/// Exact C ABI mirror of `SiftScopeInput` (4056 bytes).
#[repr(C)]
pub(crate) struct CScopeInput {
    pub files: [u8; 44],
    pub _pad0: [u8; 4],
    pub local: [CScopeInputPart; 12],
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
#[derive(Copy, Clone)]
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
pub(crate) struct CScopeCursor {
    pub input: *mut CScopeInput,
    pub file: *mut c_void,
    pub cx: *mut c_void,
    pub rel: *mut c_void,
    pub heap: *mut c_void,
    pub store: *mut c_void,
    pub cfg: *const c_void,
    pub snap: *mut c_void,
    pub pm: *mut c_void,
    pub part: *mut c_void,
    pub stats: *mut c_void,
    pub source: CScopePartSource,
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
pub(crate) struct CSourcePage {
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
#[derive(Copy, Clone)]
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
#[derive(Copy, Clone)]
pub(crate) struct CScopeStorageFull {
    pub base: *mut c_void,
    pub summaries: *mut c_void,
    pub summary_gen: u64,
    pub build: *mut c_void,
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
    assert!(size_of::<CSiftSecInput>() == 48);
    assert!(offset_of!(CSiftSecInput, fill) == 32);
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
pub(crate) unsafe fn sift_pg_maint_step_spent() -> bool {
    unsafe { sift_maint_step_spent(sift_f2_step_budget()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_maint_step_can_reserve_since(
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    unsafe { sift_maint_step_can_reserve_since(sift_f2_step_budget(), cost, count_write, started) }
}

#[inline]
pub(crate) unsafe fn sift_pg_mem_budget_maint(div: i32, min_mb: i32) -> u64 {
    crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(2, div, min_mb) as u64
}

#[inline]
pub(crate) unsafe fn sift_pg_fsm_meta_move_set(rel: *mut c_void) -> *mut c_void {
    unsafe { crate::f2::manifest::fsm_rehome_coalesce::sift_fsm_meta_move_set(rel) }
}

#[inline]
pub(crate) unsafe fn sift_pg_horizon_vac_end(rel: *mut c_void) {
    unsafe { crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end(rel) };
}

#[inline]
pub(crate) unsafe fn sift_pg_uncommitted_abort_quiet(guard: *mut c_void) {
    unsafe {
        crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_abort_quiet(guard.cast())
    };
}

#[inline]
pub(crate) unsafe fn sift_pg_scan_sibling_preagg_close(sp: *mut c_void) {
    unsafe { super::sibling_preagg_rt::sift_f2s_sibling_preagg_close(sp.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_gen_map_put(gm: *mut CGenMap, gen_val: u64, val: u32) {
    unsafe { super::slot_rt::sift_f2s_gen_map_put(gm, gen_val, val) };
}

pub(crate) use sift_derived_part_hi_block as sift_pg_derived_part_hi_block;
pub(crate) use sift_derived_part_touches_tail as sift_pg_derived_part_touches_tail;
pub(crate) use sift_maint_step_active as sift_pg_maint_step_active;
pub(crate) use sift_maint_step_lock_waiter as sift_pg_maint_step_lock_waiter;
pub(crate) use sift_meta_is_f2 as sift_pg_meta_is_f2;
pub(crate) use sift_scope_am_owner as sift_pg_scope_am_owner;
pub(crate) use sift_scope_build_reports_granule as sift_pg_scan_build_reports;
pub(crate) use sift_source_begin as sift_pg_source_begin;

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_am_owner(st: *const CSiftScopeStorage) -> *mut c_void {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::scope::common`.
    unsafe { crate::f2::scope::common::sift_scope_am_owner(st.cast()) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_f2_step_budget() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::pace_crash::sift_f2_step_budget()
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_maint_step_spent(budget: u64) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_spent(budget)
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_maint_step_can_reserve_since(
    budget: u64,
    cost: u64,
    count_write: bool,
    started: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_can_reserve_since(
        budget,
        cost,
        count_write,
        started,
    )
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_active() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_active()
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_lock_waiter() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::step_drain::sift_maint_step_lock_waiter()
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_meta_is_f2(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::io_meta::sift_meta_is_f2(rel) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_derived_part_hi_block(p: *const c_void) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::preagg::derived_maint_api::tail::sift_derived_part_hi_block(p) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_derived_part_touches_tail(
    p: *const c_void,
    cut: u32,
    pw_out: *mut u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::derived_maint_api::tail::sift_derived_part_touches_tail(p, cut, pw_out)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_source_begin(c: *mut c_void, e: *const CSiftPartitionEntry) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::manifest::mf_rt_aux::sift_source_begin(c.cast(), e.cast()) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_reports_granule(b: *const c_void, g: u32) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_reports_granule(b, g) }
}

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
    let p = super::SIFT_PAGE_PAYLOAD as u64;
    if bytes == 0 { 0 } else { bytes.div_ceil(p) }
}

pub(crate) unsafe fn enter_temp_mcxt_vac(
    rel: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let (cx, old) = unsafe { super::pg_leaf::enter_temp_mcxt(name, err)? };
    let st = unsafe { sift_pg_horizon_vac_begin(rel, err) };
    if st != SiftStatus::Ok {
        let _ = unsafe { super::pg_leaf::sift_pg_mcxt_switch(old) };
        let _ = unsafe { super::pg_leaf::sift_host_pg_mcxt_delete(cx.cast(), err) };
        return Err(st);
    }
    Ok((cx, old))
}
