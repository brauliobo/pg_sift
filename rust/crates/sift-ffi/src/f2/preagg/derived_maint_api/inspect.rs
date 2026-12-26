//! Direct Rust orchestration replacing `src/col/f2/derived/inspect.c`.

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_interrupts;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_note_unusable_pg;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
unsafe fn sift_host_derived_status_run_pg(
    row: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    read_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        bool,
        *mut CDerivedStatusReadOut,
    ),
    due_cb: unsafe extern "C" fn(
        u8,
        bool,
        bool,
        i64,
        i64,
        i64,
        i64,
        *const SiftDerivedDirty,
    ) -> *const c_char,
) {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_status_run_pg(
            row, heap, base, index, read_cb, due_cb,
        )
    }
}
use crate::f2::preagg::derived_host_ops::{
    sift_host_derived_base_has_rel, sift_host_derived_bound, sift_host_derived_identity,
    sift_host_derived_pstrdup,
};
use crate::f2::preagg::derived_host_ops_ext::sift_host_derived_inspect_meta_info;
use crate::f2::preagg::derived_host_plan::{
    sift_host_derived_inspect_check_dirty, sift_host_derived_inspect_close_lplanner,
    sift_host_derived_inspect_dirty_exact, sift_host_derived_scope_pairs_changed,
};
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use sift_abi::HostMemCtx;
use sift_f2_derived::record::is_synthetic_gen;
use sift_f2_derived::status::SiftDerivedDirty;

use super::step::sift_derived_needs_refresh;
use crate::c_host::sift_host_free;
use crate::f2::preagg::derived_abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord, SiftDerivedResumeCursor,
};
use crate::f2::preagg::derived_demand::sift_derived_same_base;
use crate::f2::preagg::derived_epochs::sift_derived_epoch_pages;
use crate::f2::preagg::derived_ledger_api::dir::{
    sift_derived_ledger_first, sift_derived_ledger_read,
};
use crate::f2::preagg::derived_ledger_api::sift_derived_get;
use crate::f2::preagg::derived_status::{
    sift_derived_cached_diag_applies, sift_derived_dirty_quiet, sift_derived_lag_asks_pairs,
    sift_derived_lag_asks_refresh, sift_derived_lag_text, sift_derived_maint_due,
    sift_derived_payload_reps, sift_derived_plan_is_incremental, sift_derived_slack_bytes,
    sift_derived_within_diag_budget,
};
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_pc_ffi::lookup_impact_ffi::sift_lookup_impact_label;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_STALE;
use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::SIFT_AM_SCOPE;
use crate::f2::preagg::common::SIFT_DERIVED_BUILDING;
use crate::f2::preagg::common::SIFT_DERIVED_DETACHED;
use crate::f2::preagg::common::SIFT_DERIVED_DIAG_HAS_DIRTY;
use crate::f2::preagg::common::SIFT_DERIVED_READY;

type DerivedPartFn = unsafe extern "C" fn(*mut c_void, u64, *const SiftPartDesc, *mut c_void);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CInspectMetaInfo {
    pub derived_links: u32,
    pub is_scope: bool,
    pub _pad0: [u8; 3],
    pub base_npartitions: u32,
    pub _pad1: u32,
    pub base_total_rows: u64,
    pub base_manifest_ver: u64,
    pub obs_synced_ver: u64,
    pub granule_rows: u64,
    pub has_base_col_delta: bool,
    pub has_lookup_opt: bool,
    pub _pad2: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedStatusReadOut {
    pub state: u8,
    pub has_slack: bool,
    pub lagging: bool,
    pub _pad0: [u8; 5],
    pub dirty: SiftDerivedDirty,
    pub live_rows: i64,
    pub data_bytes: i64,
    pub slack_bytes: i64,
    pub derived_lag: *const c_char,
}

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

/// Visits every unique payload part in a derived index (`sift_derived_inspect_parts`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_inspect_parts(
    index: *mut c_void,
    meta: *const c_void,
    visit: Option<DerivedPartFn>,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG callbacks.
    unsafe {
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        let part_id = sift_derived_part_id(index);
        let scratch = if visit.is_some() {
            sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift derived part".as_ptr(),
            )
        } else {
            ptr::null_mut()
        };
        sift_derived_ledger_read(index, meta, &mut ledger, false);
        let reps = host_alloc_bytes((ledger.n.max(1) as usize) * size_of::<c_int>(), false)
            .cast::<c_int>();
        let n = sift_derived_payload_reps(ledger.records, ledger.n, false, reps);
        if let Some(cb) = visit {
            for i in 0..n {
                let old = MemoryContextSwitchTo(scratch);
                sift_host_derived_check_interrupts();
                let idx = *reps.add(i as usize);
                cb(
                    index,
                    u64::from(part_id),
                    &(*ledger.records.add(idx as usize)).part,
                    arg,
                );
                MemoryContextSwitchTo(old);
                MemoryContextReset(scratch);
            }
        }
        sift_host_free(reps.cast());
        if !scratch.is_null() {
            MemoryContextDelete(scratch);
        }
        if !ledger.records.is_null() {
            sift_host_free(ledger.records.cast());
            sift_host_free(ledger.blocks.cast());
        }
        n
    }
}

unsafe fn compute_derived_state(
    index: *mut c_void,
    base: *const c_void,
    header: *const SiftDerivedLinkHeader,
) -> u8 {
    // SAFETY: `index`, `base`, and `header` are valid.
    unsafe {
        let hr = &*header;
        if !sift_host_derived_base_has_rel(base) || hr.derived_state == SIFT_DERIVED_DETACHED {
            return SIFT_DERIVED_DETACHED;
        }
        if hr.derived_state == 0 {
            return SIFT_DERIVED_BUILDING;
        }
        let mut identity = SiftDerivedLinkHeader::default();
        sift_host_derived_identity(base, index, &mut identity);
        if !sift_derived_same_base(header, &identity) {
            return SIFT_DERIVED_STALE;
        }
        hr.derived_state
    }
}

/// Counts distinct non-synthetic source generations in `ledger` (`sift_derived_ledger_gens`).
///
/// # Safety
/// `ledger` must be valid.
pub(crate) unsafe fn derived_ledger_gens(ledger: *const SiftDerivedLedger) -> c_int {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_DER_LEDGER_GENS);
    // SAFETY: `ledger` is valid.
    unsafe {
        if (*ledger).gens_valid {
            return (*ledger).gens;
        }
        let mut n: c_int = 0;
        let mut prev = 0u64;
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        for i in 0..(*ledger).n {
            let pgen = (*sift_derived_get(ledger, i, item.as_mut_ptr()))
                .link
                .src_gen;
            if !is_synthetic_gen(pgen) && pgen != prev {
                n += 1;
            }
            prev = pgen;
        }
        let ml = ledger.cast_mut();
        (*ml).gens = n;
        (*ml).gens_valid = true;
        n
    }
}

/// Notes an unusable derived index candidate to the planner refusal tracker (`sift_derived_note_unusable`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_note_unusable(
    index: *mut c_void,
    base: *const c_void,
    header: *const SiftDerivedLinkHeader,
    arm: *const c_char,
) {
    // SAFETY: computes state and delegates refusal recording.
    unsafe {
        let st = compute_derived_state(index, base, header);
        sift_host_derived_note_unusable_pg(index, st, arm);
    }
}

unsafe extern "C" fn plan_is_inc_cb(parts: *const c_void, nparts: c_int, dirty_parts: u64) -> bool {
    // SAFETY: `parts` points to `SiftDerivedPartPlan[..nparts]`.
    unsafe { sift_derived_plan_is_incremental(parts.cast(), nparts, dirty_parts) }
}

unsafe fn derived_dirty_summary(
    heap: *mut c_void,
    index: *mut c_void,
    meta: *const c_void,
    binding: *const c_void,
    ledger: *const SiftDerivedLedger,
    scope_root: *const SiftDerivedRecord,
    state: u8,
) -> SiftDerivedDirty {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_DER_DIRTY_SUMMARY);
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut dirty = MaybeUninit::<SiftDerivedDirty>::zeroed().assume_init();
        if !sift_host_derived_base_has_rel(binding) || state == SIFT_DERIVED_DETACHED {
            dirty.dirty_known = true;
            return dirty;
        }
        let mut mi = CInspectMetaInfo::default();
        sift_host_derived_inspect_meta_info(index, meta, binding, ledger, state, &mut mi);
        let lr = &*ledger;
        let ep_pages = if lr.v3 && lr.validated.head != sift_abi::pg::INVALID_BLOCK_NUMBER {
            sift_derived_epoch_pages(lr.validated.count)
        } else {
            0
        };
        let exact_budget = sift_derived_within_diag_budget(
            u64::from(mi.derived_links),
            mi.base_npartitions,
            mi.base_total_rows,
            mi.granule_rows.max(1),
            ep_pages,
        );
        let mut synced = lr.header.synced_base_manifest_version;
        if state == SIFT_DERIVED_READY
            && synced > 0
            && lr.resume.src_gen == 0
            && mi.obs_synced_ver > synced
            && mi.obs_synced_ver <= mi.base_manifest_ver
        {
            synced = mi.obs_synced_ver;
        }
        dirty.base_behind = mi.base_manifest_ver > synced;
        dirty.version_lag = mi.base_manifest_ver.saturating_sub(synced);
        dirty.resume_pending = lr.resume.src_gen != 0;
        let mut lplanner_buf = [0u8; 320];
        let mut spec: *const c_void = ptr::null();
        let kind = sift_host_derived_inspect_check_dirty(
            heap,
            index,
            binding,
            ledger,
            scope_root,
            state,
            &mut dirty,
            lplanner_buf.as_mut_ptr().cast(),
            &mut spec,
        );
        if state == SIFT_DERIVED_READY && sift_derived_dirty_quiet(&dirty) {
            dirty.col_delta_present = mi.has_base_col_delta;
            if !dirty.col_delta_present {
                sift_host_derived_inspect_close_lplanner(lplanner_buf.as_mut_ptr().cast());
                dirty.dirty_known = true;
                dirty.dirty_granules = 0;
                return dirty;
            }
        }
        let _ = (
            kind,
            SIFT_AM_PREAGG,
            SIFT_AM_SCOPE,
            SiftDerivedResumeCursor::default,
        );
        if !exact_budget {
            sift_host_derived_inspect_close_lplanner(lplanner_buf.as_mut_ptr().cast());
            if sift_derived_cached_diag_applies(
                state == SIFT_DERIVED_READY,
                &dirty,
                synced,
                mi.base_manifest_ver,
            ) && lr.has_diag
                && (lr.diag_flags & SIFT_DERIVED_DIAG_HAS_DIRTY) != 0
            {
                dirty.dirty_known = true;
                dirty.dirty_granules = i64::from(lr.diag_dirty_granules);
            }
            return dirty;
        }
        let mut full = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(index, meta, &mut full, false);
        sift_host_derived_inspect_dirty_exact(
            heap,
            index,
            binding,
            &full,
            state,
            spec,
            lplanner_buf.as_mut_ptr().cast(),
            &mut dirty,
            plan_is_inc_cb,
        );
        if !full.records.is_null() {
            sift_host_free(full.records.cast());
            sift_host_free(full.blocks.cast());
        }
        if !full.epochs.is_null() {
            sift_host_free(full.epochs.cast());
        }
        sift_host_derived_inspect_close_lplanner(lplanner_buf.as_mut_ptr().cast());
        dirty
    }
}

unsafe extern "C" fn status_read_cb(
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    meta: *const c_void,
    check_lag: bool,
    out: *mut CDerivedStatusReadOut,
) {
    // SAFETY: runs inside PG subxact trampoline with zero live `Drop` locals.
    unsafe {
        let guarded = sift_horizon_read_guard(index);
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        let mut scope_root = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut binding_buf = [0u8; 64];
        sift_host_derived_bound(heap, index, base, binding_buf.as_mut_ptr().cast());
        sift_derived_ledger_read(index, meta, &mut ledger, true);
        let mut mi = CInspectMetaInfo::default();
        sift_host_derived_inspect_meta_info(
            index,
            meta,
            binding_buf.as_ptr().cast(),
            &ledger,
            0,
            &mut mi,
        );
        let has_scope_root = if mi.is_scope {
            sift_derived_ledger_first(index, meta, &raw mut ledger.header, &mut scope_root)
        } else {
            false
        };
        let state = compute_derived_state(index, binding_buf.as_ptr().cast(), &ledger.header);
        let sroot_ptr = if has_scope_root {
            &raw const scope_root
        } else {
            ptr::null()
        };
        let dirty = derived_dirty_summary(
            heap,
            index,
            meta,
            binding_buf.as_ptr().cast(),
            &ledger,
            sroot_ptr,
            state,
        );
        (*out).state = state;
        (*out).dirty = dirty;
        if state == SIFT_DERIVED_READY {
            let needs = sift_derived_lag_asks_refresh(&dirty, mi.is_scope)
                && sift_derived_needs_refresh(heap, index);
            let pairs = sift_derived_lag_asks_pairs(&dirty, mi.is_scope, needs)
                && has_scope_root
                && scope_root.link.derived_gen != 0
                && sift_host_derived_scope_pairs_changed(index, &scope_root);
            let mut text = [0; 384];
            let has_lag = sift_derived_lag_text(
                &dirty,
                mi.is_scope,
                needs,
                pairs,
                sift_lookup_impact_label(dirty.lookup_kinds),
                text.as_mut_ptr(),
                text.len(),
            );
            (*out).lagging = has_lag;
            if has_lag && check_lag {
                (*out).derived_lag = sift_host_derived_pstrdup(text.as_ptr());
            }
        }
        if ledger.has_diag {
            (*out).has_slack = true;
            (*out).slack_bytes = ledger.total_slack_bytes as i64;
        } else if mi.derived_links == 0 {
            (*out).has_slack = true;
            (*out).slack_bytes = 0;
        } else if mi.is_scope && mi.derived_links == 1 && has_scope_root {
            (*out).has_slack = true;
            (*out).slack_bytes = sift_derived_slack_bytes(&scope_root, 1) as i64;
        } else if mi.is_scope
            && !ledger.v3
            && sift_derived_within_diag_budget(u64::from(mi.derived_links), 0, 0, 1, 0)
        {
            let mut full = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
            sift_derived_ledger_read(index, meta, &mut full, false);
            (*out).has_slack = true;
            (*out).slack_bytes = sift_derived_slack_bytes(full.records, full.n) as i64;
            if !full.records.is_null() {
                sift_host_free(full.records.cast());
                sift_host_free(full.blocks.cast());
            }
            if !full.epochs.is_null() {
                sift_host_free(full.epochs.cast());
            }
        }
        (*out).live_rows = ledger.header.total_linked_rows as i64;
        (*out).data_bytes = ledger.header.total_derived_bytes as i64;
        sift_horizon_read_unguard(index, guarded);
    }
}

unsafe extern "C" fn status_due_cb(
    state: u8,
    lagging: bool,
    is_scope: bool,
    reusable_blocks: i64,
    high_water: i64,
    rel_blocks: i64,
    tail_blocks: i64,
    dirty: *const SiftDerivedDirty,
) -> *const c_char {
    // SAFETY: delegates directly to `sift_derived_maint_due`.
    unsafe {
        sift_derived_maint_due(
            state,
            lagging,
            is_scope,
            reusable_blocks as u64,
            high_water,
            rel_blocks,
            tail_blocks,
            dirty,
        )
    }
}

/// Populates `sift.health()` / `sift.status()` row for a derived index (`sift_derived_status`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_status(
    row: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
) {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_DER_STATUS);
    // SAFETY: delegates PG subxact + `StatusRow` formatting to thin PG shim.
    unsafe {
        sift_host_derived_status_run_pg(row, heap, base, index, status_read_cb, status_due_cb);
    }
}
