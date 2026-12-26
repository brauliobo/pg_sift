//! Rust implementations of derived plan, inspect, refresh, step, and source-collection
//! operations replacing ~1,000 LOC previously in `src/host_pg/f2_derived_pg_ops2.c`.

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_index_has_lookup;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_is_parallel_worker;
use crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_index_granularity;

mod shims;
use self::shims::*;
use crate::f2::manifest::fsm_rt_release::sift_fsm_quarantine_backpressure_min;
use crate::f2::scope::store::am_rt::sift_scope_am_release_superseded;
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_max_seq_at_version;
use crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush;
use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_can_write_est;
use crate::maint_pg_ffi::step_drain::sift_maint_step_watch_rel;
use crate::maint_pg_ffi::vacuum::sift_vacuum_maint_snap;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined;
use crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_vis_begin;

use crate::f2::preagg::inline_compat::sift_host_stat_add as sift_stat_add;
use crate::f2::preagg::inline_compat::u64set_has as sift_u64set_has;
use crate::f2::preagg::lookup_host_rs::{
    sift_derived_list_mvcc_ok, sift_derived_list_prepare_on, sift_derived_list_unlock,
    sift_derived_list_view_end, sift_lookup_planner_close, sift_lookup_planner_open,
};
use crate::r3_apc_ffi::bsort::sift_bsort_bytes_cmp;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_core_ffi::memtrack::sift_mem_end;
use crate::r3_core_ffi::progress_ops::sift_progress_begin;
use crate::r3_core_ffi::progress_ops::sift_progress_build_phase;
use crate::r3_core_ffi::progress_ops::sift_progress_end_more;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;

use super::api::abi::{CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use super::derived_abi::{
    SiftConnStamp, SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord,
    SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use super::derived_epochs::SiftDerivedEpoch;
use super::derived_host_ops::{sift_host_derived_ops_prepare, sift_host_derived_repalloc_sources};
use super::derived_ledger_api::retain::derived_epoch_add;
use super::derived_ledger_api::sift_derived_record;
use super::derived_maint_api::step::CRefreshMetaSnap;
use super::derived_plan_api::{
    CPlanSpecMeta, sift_derived_dirty_plan_build, sift_derived_dirty_plan_free,
    sift_derived_source_current,
};
use super::derived_status::sift_derived_dirty_add_part;
use super::lookup_deps::SiftDerivedListPart;
use sift_f2_derived::status::SiftDerivedDirty;

use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::SIFT_AM_SCOPE;
use crate::f2::preagg::common::SIFT_DERIVED_BUILDING;
use crate::f2::preagg::common::SIFT_DERIVED_READY;
const SIFT_PREAGG_GLOBAL: c_int = 2;
use crate::f2::preagg::common::SIFT_LOOKUP_OK;
const SIFT_JOB_ROLLUP: c_int = 6;
const SIFT_MK_TAIL_SHRINK: c_int = 8;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const SIFT_SKIP_STORAGE_BACKPRESSURE: c_int = 10;
const SIFT_SKIP_DEP_QUARANTINED: c_int = 13;
const SIFT_STAT_BASE_ROWS_RESCANNED: c_int = 31;
const SIFT_F2_PHASE_WRITE: c_int = 12;

#[repr(C)]
#[derive(Copy, Clone)]
struct CPartList {
    _head: [u8; 16],
    nparts: c_int,
    _pad0: u32,
    parts: *const SiftPartDesc,
}

const _: () = assert!(size_of::<CPartList>() == 32);
const _: () = assert!(offset_of!(CPartList, nparts) == 16);
const _: () = assert!(offset_of!(CPartList, parts) == 24);

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPartitionEntry {
    pub(crate) part_id: u64,
    _mid: [u8; 104],
    flags: u32,
    _tail: [u8; 76],
}

const _: () = assert!(size_of::<CPartitionEntry>() == 192);
const _: () = assert!(offset_of!(CPartitionEntry, flags) == 112);

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPartTailView {
    _head: [u8; 217],
    pub(crate) has_col_delta: bool,
    _tail: [u8; 46],
}

const _: () = assert!(size_of::<CPartTailView>() == 264);
const _: () = assert!(offset_of!(CPartTailView, has_col_delta) == 217);

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPlanSnapshot {
    _head: [u8; 16],
    pub(crate) manifest_version: u64,
    _mid0: [u8; 8],
    total_rows: u64,
    _mid1: [u8; 44],
    pub(crate) npartitions: c_int,
    pub(crate) partitions: *const CPartitionEntry,
    partlists: *const CPartList,
    pub(crate) tails: *const CPartTailView,
    _tail: [u8; 496],
}

const _: () = assert!(size_of::<CPlanSnapshot>() == 608);
const _: () = assert!(offset_of!(CPlanSnapshot, manifest_version) == 16);
const _: () = assert!(offset_of!(CPlanSnapshot, total_rows) == 32);
const _: () = assert!(offset_of!(CPlanSnapshot, npartitions) == 84);
const _: () = assert!(offset_of!(CPlanSnapshot, partitions) == 88);
const _: () = assert!(offset_of!(CPlanSnapshot, partlists) == 96);
const _: () = assert!(offset_of!(CPlanSnapshot, tails) == 104);

#[repr(C)]
#[derive(Copy, Clone)]
struct CLookupPlanner {
    view: CDerivedListBuildView,
    verdict: *mut c_void,
    ready: bool,
    _pad: [u8; 7],
}

const _: () = assert!(size_of::<CLookupPlanner>() == 296);
const _: () = assert!(offset_of!(CLookupPlanner, verdict) == 280);
const _: () = assert!(offset_of!(CLookupPlanner, ready) == 288);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeImpactPlan {
    _head: [u8; 2],
    can_handoff: bool,
    metadata_only_handoff: bool,
    pairs_dirty: bool,
    pairs_lock_busy: bool,
    _pad0: [u8; 2],
    dirty_parts: u32,
    _pad1: u32,
    dirty_granules: u64,
    dirty_rows: u64,
    est_rewrite_bytes: u64,
    _mid: [u8; 4],
    dirty_chunks: u32,
    total_chunks: u32,
    _pad2: u32,
}

const _: () = assert!(size_of::<CScopeImpactPlan>() == 56);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_parts) == 8);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_granules) == 16);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_rows) == 24);
const _: () = assert!(offset_of!(CScopeImpactPlan, est_rewrite_bytes) == 32);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_chunks) == 44);
const _: () = assert!(offset_of!(CScopeImpactPlan, total_chunks) == 48);

#[repr(C)]
#[derive(Copy, Clone)]
struct CDerivedDirtyPlan {
    _head: [u8; 8],
    parts: *mut c_void,
    nparts: c_int,
    _mid0: [u8; 12],
    dirty_parts: u64,
    dirty_rows: u64,
    candidate_granules: u64,
    _mid1: [u8; 16],
    est_rewrite_bytes: u64,
    _mid2: [u8; 8],
    lookup_dirty_parts: u64,
    lookup_dirty_granules: u64,
    lookup_kinds: u32,
    _tail: [u8; 44],
}

const _: () = assert!(size_of::<CDerivedDirtyPlan>() == 152);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, parts) == 8);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, nparts) == 16);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, dirty_parts) == 32);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, dirty_rows) == 40);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, candidate_granules) == 48);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, est_rewrite_bytes) == 72);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_dirty_parts) == 88);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_dirty_granules) == 96);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_kinds) == 104);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CTailShrinkRes {
    blocks_truncated: u64,
    lock_skipped: bool,
    standby_skipped: bool,
    _pad: [u8; 6],
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_derived_plan_hydrations: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_derived_l1_parts_walked: u64;
    fn qsort(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );

}

use crate::f2::preagg::common::sift_f2c_phase_visit;
use crate::f2::preagg::common::sift_manifest_new_gen;

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

#[inline]
unsafe fn sift_f2_progress_parts(index: *mut c_void, total_rows: u64, n: c_int) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_progress_parts(index, total_rows, n) }
}

#[inline]
unsafe fn sift_f2_progress_phase(phase: c_int) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::f2::manifest::prog_vm_rt::sift_f2_progress_phase(phase)
}

#[inline]
unsafe fn sift_col_meta_note_ok(index: *mut c_void, job: c_int, start_ts: i64, shrunk: bool) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_note_ok(
            index, job, start_ts, shrunk,
        )
    }
}

/* ---- 1. Public C-ABI derived source helpers ---- */

/// Builds a `SiftDerivedSourcePart` for one partition entry (`sift_derived_source_part`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_derived_source_part(
    base: *mut c_void,
    plan: *const c_void,
    i: c_int,
    part: *const SiftPartDesc,
    att_bloom: u64,
    vis: *mut c_void,
) -> SiftDerivedSourcePart {
    // SAFETY: `plan` points to `CPlanSnapshot`.
    unsafe {
        let pl = plan.cast::<CPlanSnapshot>();
        let entry = (*pl).partitions.add(i as usize);
        let tv = (*pl).tails.add(i as usize);
        let patched = att_bloom != 0
            && (*tv).has_col_delta
            && (sift_col_delta_part_att_bloom(
                base,
                entry,
                tv,
                part,
                vis,
                (*pl).manifest_version,
                att_bloom,
            ) & att_bloom)
                != 0;
        SiftDerivedSourcePart {
            part: *part,
            part_id: (*entry).part_id as u32,
            patched,
            reuse: false,
            unchanged: false,
        }
    }
}

/// Checks whether derived AM tracks column deltas (`sift_derived_track_col_delta`).
///
/// # Safety
/// `ops` must be valid.
pub(crate) unsafe extern "C" fn sift_derived_track_col_delta(ops: *const c_void) -> bool {
    // SAFETY: `ops` points to `CDerivedOps`.
    unsafe { (*ops.cast::<CDerivedOps>()).col_delta_bloom.is_some() }
}

/// Collects L1+ source parts sorted by `part_gen` (`sift_derived_sources`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_derived_sources(
    base: *mut c_void,
    plan: *const c_void,
    mut att_bloom: u64,
    budget: u64,
    unchanged: *const c_void,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_f2c_phase_visit(68);
        let parts = sift_bsort_begin_raw(
            sift_f2c_current_mem_ctx().cast(),
            (budget / 4) as usize,
            -1,
            false,
            false,
            sift_bsort_bytes_cmp,
            ptr::null_mut(),
        );
        let mut vis = [0u64; 73];
        att_bloom = open_cd_vis(base, att_bloom, vis.as_mut_ptr().cast());
        let pl = plan.cast::<CPlanSnapshot>();
        for i in 0..(*pl).npartitions {
            let list = &*(*pl).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let part = list.parts.add(j);
                if (*part).level > 0 {
                    let mut src = sift_derived_source_part(
                        base,
                        plan,
                        i,
                        part,
                        att_bloom,
                        vis.as_mut_ptr().cast(),
                    );
                    src.unchanged =
                        !unchanged.is_null() && sift_u64set_has(unchanged, (*part).part_gen);
                    sift_bsort_put_raw(
                        parts,
                        (*part).part_gen,
                        (&raw const src).cast(),
                        size_of::<SiftDerivedSourcePart>() as u32,
                    );
                }
            }
        }
        sift_bsort_finish(parts);
        parts
    }
}

/* ---- 2. Plan & inspect helpers ---- */

pub(crate) unsafe fn sift_host_derived_preagg_spec_meta(
    spec: *const c_void,
    out: *mut CPlanSpecMeta,
) {
    // SAFETY: reads `CPreaggIndexSpec` fields directly (fixing C ncols mismatch too).
    unsafe {
        let s = &*spec.cast::<CPreaggIndexSpec>();
        *out = CPlanSpecMeta {
            granularity: s.granularity,
            ncols: s.plan.ncols,
            has_lookup: !s.lookup.decl.is_null(),
            has_predicate: !s.predicate.is_null(),
            has_dict_leaves: !s.dict_leaves.is_null(),
            _pad0: 0,
            _pad1: 0,
            att_bloom: s.att_bloom,
        };
    }
}

pub(crate) unsafe fn sift_host_derived_plan_collect_sources(
    base: *const c_void,
    _ops: *const c_void,
    preagg: *const c_void,
    plan_ptr: *mut *const c_void,
    cx: *mut c_void,
    n_out: *mut c_int,
) -> *mut SiftDerivedSourcePart {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let base_rel = (*base.cast::<CDerivedBase>()).rel;
        let mut plan = (*plan_ptr).cast::<CPlanSnapshot>();
        let mut att_bloom = if !preagg.is_null() {
            (*preagg.cast::<CPreaggIndexSpec>()).att_bloom
        } else {
            0
        };
        if plan.is_null() {
            plan = sift_plan_cache_get(base_rel, cx);
        }
        sift_plan_ensure_hydrated(base_rel, &mut plan, cx);
        *plan_ptr = plan.cast();
        let mut vis = [0u64; 73];
        if att_bloom != 0 {
            let snap = sift_vacuum_maint_snap(true);
            if snap.is_null() {
                att_bloom = 0;
            } else {
                sift_tbl_f2_vis_begin(vis.as_mut_ptr().cast(), base_rel, snap);
            }
        }
        let mut arr: *mut SiftDerivedSourcePart = ptr::null_mut();
        let mut n: c_int = 0;
        let mut cap: c_int = 0;
        for i in 0..(*plan).npartitions {
            let list = &*(*plan).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let part = list.parts.add(j);
                if (*part).level == 0 {
                    continue;
                }
                if n == cap {
                    cap = (cap * 2).max(16);
                    arr = sift_host_derived_repalloc_sources(arr, cap);
                }
                *arr.add(n as usize) = sift_derived_source_part(
                    base_rel,
                    plan.cast(),
                    i,
                    part,
                    att_bloom,
                    vis.as_mut_ptr().cast(),
                );
                n += 1;
            }
        }
        *n_out = n;
        arr
    }
}

pub(crate) unsafe fn sift_host_derived_scope_pairs_changed(
    index: *mut c_void,
    scope_root: *const SiftDerivedRecord,
) -> bool {
    // SAFETY: builds 1-record ledger view on stack.
    unsafe {
        let mut one = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        one.records = scope_root.cast_mut();
        one.n = 1;
        sift_scope_am_pairs_changed_nowait(index, &one)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_host_derived_inspect_check_dirty(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    ledger: *const SiftDerivedLedger,
    scope_root: *const SiftDerivedRecord,
    state: u8,
    dirty: *mut SiftDerivedDirty,
    lplanner_buf: *mut c_void,
    spec_out: *mut *const c_void,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let lp = lplanner_buf.cast::<CLookupPlanner>();
        *spec_out = ptr::null();
        ptr::write_bytes(lp, 0, 1);
        if ops.is_null() {
            return 0;
        }
        if state == SIFT_DERIVED_READY {
            if (*ops).kind == SIFT_AM_SCOPE {
                if !scope_root.is_null() && (*scope_root).link.derived_gen != 0 {
                    (*dirty).pairs_dirty = sift_host_derived_scope_pairs_changed(index, scope_root);
                }
            } else if (*ops).kind == SIFT_AM_PREAGG && sift_host_derived_index_has_lookup(index) {
                let spec = sift_host_derived_ops_prepare(ops.cast(), heap, index, base)
                    .cast::<CPreaggIndexSpec>();
                *spec_out = spec.cast();
                if !spec.is_null() && !(*spec).lookup.decl.is_null() {
                    sift_lookup_planner_open(
                        index,
                        (&raw const (*spec).lookup).cast(),
                        true,
                        lp.cast(),
                    );
                    if (*lp).ready {
                        if !(*ledger).lookup_certified {
                            (*dirty).lookup_dirty = true;
                        } else {
                            let mut dlp =
                                MaybeUninit::<SiftDerivedListPart>::zeroed().assume_init();
                            sift_host_preagg_stamp_part(
                                &(*lp).view.header,
                                index,
                                (*lp).view.where_str,
                                &(*ledger).certified_lookup[0],
                                &(*ledger).certified_lookup[1],
                                &mut dlp,
                            );
                            if !sift_host_preagg_is_parallel_worker() {
                                sift_f2_journal_flush();
                            }
                            if sift_derived_list_mvcc_ok(&dlp, (*lp).view.snapshot) {
                                sift_derived_list_unlock(&dlp);
                            } else {
                                (*dirty).lookup_dirty = true;
                            }
                        }
                    } else {
                        (*dirty).lookup_unknown = true;
                    }
                }
            }
        }
        (*ops).kind
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_inspect_close_lplanner(lplanner_buf: *mut c_void) {
    // SAFETY: closes lookup planner if ready.
    unsafe {
        let lp = lplanner_buf.cast::<CLookupPlanner>();
        if (*lp).ready {
            sift_lookup_planner_close(lp.cast());
        }
    }
}

unsafe fn add_base_parts_leaf(
    base: *mut c_void,
    plan: &mut *const CPlanSnapshot,
    sealed_only: bool,
    dirty: *mut SiftDerivedDirty,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_plan_ensure_inputs(base, plan, sift_f2c_current_mem_ctx().cast(), 0);
        let pl = *plan;
        for i in 0..(*pl).npartitions {
            let list = &*(*pl).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let p = list.parts.add(j);
                if !sealed_only || (*p).level == 0 {
                    sift_derived_dirty_add_part(dirty, p);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_host_derived_inspect_dirty_exact(
    heap: *mut c_void,
    index: *mut c_void,
    binding: *const c_void,
    full: *const SiftDerivedLedger,
    state: u8,
    spec_in: *const c_void,
    lplanner_buf: *mut c_void,
    dirty: *mut SiftDerivedDirty,
    is_inc_check: unsafe extern "C" fn(*const c_void, c_int, u64) -> bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let mut spec = spec_in.cast::<CPreaggIndexSpec>();
        let lp = lplanner_buf.cast::<CLookupPlanner>();
        let base_rel = (*binding.cast::<CDerivedBase>()).rel;
        let base_guarded = sift_horizon_read_guard(base_rel);
        let mut plan = sift_plan_cache_get(base_rel, sift_f2c_current_mem_ctx().cast());
        if (*ops).build.is_some() {
            let mut splan = CScopeImpactPlan::default();
            if state == SIFT_DERIVED_READY
                && sift_scope_am_plan_impact(heap, base_rel, index, full, plan, &mut splan)
            {
                (*dirty).dirty_parts = i64::from(splan.dirty_parts);
                (*dirty).dirty_granules = splan.dirty_granules as i64;
                (*dirty).dirty_rows = splan.dirty_rows as i64;
                (*dirty).est_rewrite_bytes = splan.est_rewrite_bytes as i64;
                (*dirty).metadata_only_handoff = splan.metadata_only_handoff;
                (*dirty).full_rebuild = !splan.can_handoff
                    && splan.total_chunks > 0
                    && splan.dirty_chunks >= splan.total_chunks;
                (*dirty).pairs_dirty = splan.pairs_dirty;
                (*dirty).pairs_lock_busy = splan.pairs_lock_busy;
            } else {
                let bver = sift_col_meta_read(base_rel).manifest_version;
                (*dirty).full_rebuild = true;
                if state != SIFT_DERIVED_READY || bver > (*full).header.synced_base_manifest_version
                {
                    add_base_parts_leaf(base_rel, &mut plan, false, dirty);
                    if (*dirty).dirty_parts == 0
                        && bver > (*full).header.synced_base_manifest_version
                    {
                        (*dirty).dirty_parts = 1;
                        (*dirty).dirty_granules = 1;
                    }
                }
            }
        } else {
            let mut dplan = MaybeUninit::<CDerivedDirtyPlan>::zeroed().assume_init();
            let prev = if state == SIFT_DERIVED_READY || state == SIFT_DERIVED_BUILDING {
                full
            } else {
                ptr::null()
            };
            if spec.is_null() && (*ops).kind == SIFT_AM_PREAGG {
                spec = sift_host_derived_ops_prepare(ops.cast(), heap, index, binding).cast();
            }
            if !(*lp).ready
                && !spec.is_null()
                && !(*spec).lookup.decl.is_null()
                && state == SIFT_DERIVED_READY
            {
                sift_lookup_planner_open(
                    index,
                    (&raw const (*spec).lookup).cast(),
                    true,
                    lp.cast(),
                );
            }
            sift_derived_dirty_plan_build(
                heap,
                index,
                binding,
                ops.cast(),
                spec.cast(),
                prev,
                plan.cast(),
                if (*lp).ready {
                    (&raw mut (*lp).view).cast()
                } else {
                    ptr::null_mut()
                },
                if (*lp).ready {
                    (*lp).verdict
                } else {
                    (*full).verdict
                },
                ptr::null(),
                0,
                state == SIFT_DERIVED_READY,
                true,
                false,
                SiftDerivedResumeCursor::default(),
                0,
                (&raw mut dplan).cast(),
            );
            (*dirty).dirty_parts = dplan.dirty_parts as i64;
            (*dirty).dirty_granules = dplan.candidate_granules as i64;
            (*dirty).dirty_rows = dplan.dirty_rows as i64;
            (*dirty).est_rewrite_bytes = dplan.est_rewrite_bytes as i64;
            (*dirty).lookup_kinds = dplan.lookup_kinds;
            (*dirty).lookup_dirty_parts = dplan.lookup_dirty_parts as i64;
            (*dirty).lookup_dirty_granules = dplan.lookup_dirty_granules as i64;
            (*dirty).full_rebuild = state != SIFT_DERIVED_READY
                || !is_inc_check(dplan.parts, dplan.nparts, dplan.dirty_parts);
            sift_derived_dirty_plan_free((&raw mut dplan).cast());
            if (*dirty).base_behind && (*dirty).dirty_parts == 0 && (*dirty).dirty_granules == 0 {
                add_base_parts_leaf(base_rel, &mut plan, true, dirty);
                if (*dirty).dirty_parts > 0 {
                    (*dirty).full_rebuild = false;
                }
            }
        }
        (*dirty).exact = true;
        (*dirty).dirty_known = true;
        sift_horizon_read_unguard(base_rel, base_guarded);
    }
}

/* ---- 3. Refresh & step direct Rust helpers ---- */

pub(crate) unsafe fn sift_host_derived_read_meta_snap(
    rel: *mut c_void,
    meta_buf: *mut c_void,
    snap: *mut CRefreshMetaSnap,
) {
    // SAFETY: reads meta page and populates snapshot.
    unsafe {
        let m = sift_col_meta_read(rel);
        *meta_buf.cast::<CColMetaPageData>() = m;
        *snap = CRefreshMetaSnap {
            compat_flags: m.compat_flags,
            derived_links: m.nderived_links,
            failures_consec: m.failures_consec,
            manifest_version: m.manifest_version,
            shrink_blocked: m.shrink_blocked,
            _pad: [0; 6],
        };
    }
}

pub(crate) unsafe fn sift_host_derived_spec_prepare_lookup(
    ops: *const c_void,
    spec: *const c_void,
    defer_busy: bool,
    build: *mut c_void,
    status_out: *mut c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        *status_out = SIFT_LOOKUP_OK;
        let pa = spec.cast::<CPreaggIndexSpec>();
        if (*ops.cast::<CDerivedOps>()).kind != SIFT_AM_PREAGG || (*pa).lookup.decl.is_null() {
            return false;
        }
        let view = host_alloc_bytes(size_of::<CDerivedListBuildView>(), false)
            .cast::<CDerivedListBuildView>();
        *view = sift_derived_list_prepare_on((&raw const (*pa).lookup).cast(), defer_busy);
        *status_out = (*view).status;
        if (*view).status != SIFT_LOOKUP_OK {
            sift_derived_list_view_end(view);
            sift_host_free(view.cast());
            return true;
        }
        (*build.cast::<SiftDerivedBuildPrefix>()).lookup_view = view.cast();
        true
    }
}

pub(crate) unsafe fn sift_host_derived_collect_sorted_sources(
    base: *const c_void,
    ops: *const c_void,
    spec: *const c_void,
    plan: *const c_void,
    budget: u64,
    unchanged: *const c_void,
) -> *mut c_void {
    // SAFETY: computes bloom and delegates to `sift_derived_sources`.
    unsafe {
        let bloom = match (*ops.cast::<CDerivedOps>()).col_delta_bloom {
            Some(f) => f(spec),
            None => 0,
        };
        sift_derived_sources(
            (*base.cast::<CDerivedBase>()).rel,
            plan,
            bloom,
            budget,
            unchanged,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_build_parts_begin(
    index: *mut c_void,
    info: *const c_void,
    total_rows: u64,
    n: c_int,
    cand_rows: u64,
) {
    // SAFETY: direct progress calls.
    unsafe {
        if !info.is_null() {
            sift_f2_progress_parts(index, total_rows, n);
        } else {
            sift_progress_build_phase(c"scan".as_ptr(), cand_rows);
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_build_parts_raw(
    index: *mut c_void,
    total_rows: u64,
) {
    // SAFETY: direct call.
    unsafe { sift_f2_progress_parts(index, total_rows, 0) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_progress_phase_finish(
    _index: *mut c_void,
    info: *const c_void,
) {
    // SAFETY: direct call.
    unsafe {
        if info.is_null() {
            sift_progress_build_phase(c"finish".as_ptr(), 0);
        } else {
            sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
        }
    }
}

pub(crate) unsafe fn sift_host_derived_capture_epochs_pg(
    _base_rel: *mut c_void,
    plan: *const c_void,
    ledger: *mut SiftDerivedLedger,
    epoch_cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
) {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_CAPTURE_EPOCHS);
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let pl = plan.cast::<CPlanSnapshot>();
        let mut cap = 0usize;
        for i in 0..(*pl).npartitions {
            cap += (*(*pl).partlists.add(i as usize)).nparts as usize;
        }
        (*ledger).validated.part_gen = (*pl).manifest_version;
        (*ledger).validated.count = 0;
        (*ledger).has_dv = false;
        if cap == 0 {
            return;
        }
        (*ledger).epochs =
            host_alloc_bytes(cap * size_of::<SiftDerivedEpoch>(), false).cast::<SiftDerivedEpoch>();
        for i in 0..(*pl).npartitions {
            let pid = (*(*pl).partitions.add(i as usize)).part_id as u32;
            let list = &*(*pl).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let part = list.parts.add(j);
                if (*part).level > 0 {
                    derived_epoch_add(ledger, pid, part);
                }
            }
        }
        if (*ledger).validated.count > 1 {
            qsort(
                (*ledger).epochs.cast(),
                (*ledger).validated.count as usize,
                size_of::<SiftDerivedEpoch>(),
                epoch_cmp,
            );
        }
    }
}

pub(super) unsafe fn open_cd_vis(base_rel: *mut c_void, bloom: u64, vis: *mut c_void) -> u64 {
    if bloom == 0 {
        return 0;
    }
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let snap = sift_vacuum_maint_snap(true);
        if snap.is_null() {
            return 0;
        }
        sift_tbl_f2_vis_begin(vis, base_rel, snap);
        bloom
    }
}

mod ext;
pub(crate) use ext::*;
