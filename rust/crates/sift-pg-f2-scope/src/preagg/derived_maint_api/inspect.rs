use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use core::mem::MaybeUninit;
use sift_abi::handles::{SiftColMetaPageData, SiftDerivedBase};
#[inline]
unsafe fn sift_host_derived_status_run_pg(
    row: *mut c_void,
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    read_cb: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *mut c_void,
        *mut sift_abi::HostRel,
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
        crate::f2::preagg::pdl::derived_run::sift_host_derived_status_run_pg(
            row, heap, base, index, read_cb, due_cb,
        )
    }
}
use super::step::sift_derived_needs_refresh;
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_STALE;
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_SCOPE, SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED,
    SIFT_DERIVED_DIAG_HAS_DIRTY, SIFT_DERIVED_READY,
};
use crate::f2::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord, SiftDerivedResumeCursor,
};
use crate::f2::preagg::derived::demand::sift_derived_same_base;
use crate::f2::preagg::derived::epochs::sift_derived_epoch_pages;
use crate::f2::preagg::derived::maintenance::sift_host_derived_inspect_meta_info;
use crate::f2::preagg::derived::status::{
    SiftDerivedMaintDueArgs, sift_derived_cached_diag_applies, sift_derived_dirty_quiet,
    sift_derived_lag_asks_pairs, sift_derived_lag_asks_refresh, sift_derived_lag_text,
    sift_derived_maint_due, sift_derived_payload_reps, sift_derived_plan_is_incremental,
    sift_derived_slack_bytes, sift_derived_within_diag_budget,
};
use crate::f2::preagg::derived_host_plan::{
    SiftHostDerivedInspectCheckDirtyArgs, SiftHostDerivedInspectDirtyExactArgs,
    sift_host_derived_inspect_check_dirty, sift_host_derived_inspect_close_lplanner,
    sift_host_derived_inspect_dirty_exact, sift_host_derived_scope_pairs_changed,
};
use crate::f2::preagg::derived_ledger_api::dir::{
    sift_derived_ledger_first, sift_derived_ledger_read,
};
use crate::f2::preagg::derived_ledger_api::sift_derived_get;
use crate::f2::preagg::derived_run::{
    sift_host_derived_base_has_rel, sift_host_derived_bound, sift_host_derived_identity,
    sift_host_derived_pstrdup,
};
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::pdl::derived_run::{
    sift_host_derived_check_interrupts, sift_host_derived_note_unusable_pg,
};
use crate::host::sift_horizon_read_unguard;
use crate::host::{host_alloc_bytes, sift_lookup_impact_label};
use crate::shared::SiftPartDesc;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::record::is_synthetic_gen;
use sift_f2_derived::status::SiftDerivedDirty;
type DerivedPartFn =
    unsafe extern "C" fn(*mut sift_abi::HostRel, u64, *const SiftPartDesc, *mut c_void);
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
use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
pub unsafe extern "C" fn sift_derived_inspect_parts(
    index: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    visit: Option<DerivedPartFn>,
    arg: *mut c_void,
) -> c_int {
    unsafe {
        let mut ledger = SiftDerivedLedger::default();
        let part_id = sift_derived_part_id(index);
        let scratch = if visit.is_some() {
            sift_mem_allocset_create(sift_f2c_current_mem_ctx(), c"sift derived part".as_ptr())
        } else {
            ptr::null_mut()
        };
        sift_derived_ledger_read(index, meta, &mut ledger, false);
        let reps = host_alloc_bytes((ledger.n.max(1) as usize) * size_of::<c_int>(), false)
            .cast::<c_int>();
        let n = sift_derived_payload_reps(ledger.records, ledger.n, false, reps);
        if let Some(cb) = visit {
            for i in 0..n {
                let old = MemoryContextSwitchTo(scratch.cast());
                sift_host_derived_check_interrupts();
                let idx = *reps.add(i as usize);
                cb(
                    index,
                    u64::from(part_id),
                    &(*ledger.records.add(idx as usize)).part,
                    arg,
                );
                MemoryContextSwitchTo(old);
                MemoryContextReset(scratch.cast());
            }
        }
        sift_host_free(reps);
        if !scratch.is_null() {
            MemoryContextDelete(scratch.cast());
        }
        if !ledger.records.is_null() {
            sift_host_free(ledger.records);
            sift_host_free(ledger.blocks);
        }
        n
    }
}
unsafe fn compute_derived_state(
    index: *mut sift_abi::HostRel,
    base: *const u8,
    header: *const SiftDerivedLinkHeader,
) -> u8 {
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
pub(crate) unsafe fn derived_ledger_gens(ledger: *const SiftDerivedLedger) -> c_int {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_LEDGER_GENS);
    unsafe {
        if (*ledger).gens_valid {
            return (*ledger).gens;
        }
        let mut n: c_int = 0;
        let mut prev = 0u64;
        let mut item = SiftDerivedRecord::default();
        for i in 0..(*ledger).n {
            let pgen = (*sift_derived_get(ledger, i, &raw mut item)).link.src_gen;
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
pub unsafe extern "C" fn sift_derived_note_unusable(
    index: *mut sift_abi::HostRel,
    base: *const SiftDerivedBase,
    header: *const SiftDerivedLinkHeader,
    arm: *const c_char,
) {
    unsafe {
        let st = compute_derived_state(index, base.cast(), header);
        sift_host_derived_note_unusable_pg(index, st, arm);
    }
}
unsafe fn plan_is_inc_cb(parts: *const c_void, nparts: c_int, dirty_parts: u64) -> bool {
    unsafe { sift_derived_plan_is_incremental(parts.cast(), nparts, dirty_parts) }
}
unsafe fn derived_dirty_summary(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    binding: *const c_void,
    ledger: &SiftDerivedLedger,
    scope_root: *const SiftDerivedRecord,
    state: u8,
) -> SiftDerivedDirty {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_DIRTY_SUMMARY);
    unsafe {
        let mut dirty = MaybeUninit::<SiftDerivedDirty>::zeroed().assume_init();
        if !sift_host_derived_base_has_rel(binding.cast()) || state == SIFT_DERIVED_DETACHED {
            dirty.dirty_known = true;
            return dirty;
        }
        let mut mi = CInspectMetaInfo::default();
        sift_host_derived_inspect_meta_info(
            index,
            meta.cast(),
            binding.cast(),
            ledger,
            state,
            &mut mi,
        );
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
        let mut lplanner_buf = [0u64; 40];
        let mut spec = ptr::null();
        let kind = sift_host_derived_inspect_check_dirty(SiftHostDerivedInspectCheckDirtyArgs {
            heap,
            index,
            base: binding.cast(),
            ledger,
            scope_root,
            state,
            dirty: &mut dirty,
            lplanner_buf: lplanner_buf.as_mut_ptr().cast(),
            spec_out: &mut spec,
        });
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
        sift_derived_ledger_read(index, meta.cast(), &mut full, false);
        sift_host_derived_inspect_dirty_exact(SiftHostDerivedInspectDirtyExactArgs {
            heap,
            index,
            binding,
            full: &full,
            state,
            spec_in: spec.cast(),
            lplanner_buf: lplanner_buf.as_mut_ptr().cast(),
            dirty: &mut dirty,
            is_inc_check: plan_is_inc_cb,
        });
        if !full.records.is_null() {
            sift_host_free(full.records);
            sift_host_free(full.blocks);
        }
        if !full.epochs.is_null() {
            sift_host_free(full.epochs);
        }
        sift_host_derived_inspect_close_lplanner(lplanner_buf.as_mut_ptr().cast());
        dirty
    }
}
unsafe extern "C" fn status_read_cb(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    check_lag: bool,
    out: *mut CDerivedStatusReadOut,
) {
    unsafe {
        let guarded = sift_horizon_read_guard(index);
        let mut ledger = SiftDerivedLedger::default();
        let mut scope_root = SiftDerivedRecord::default();
        let mut binding_buf = [0u64; 8];
        sift_host_derived_bound(heap, index, base.cast(), binding_buf.as_mut_ptr().cast());
        sift_derived_ledger_read(index, meta.cast(), &mut ledger, true);
        let mut mi = CInspectMetaInfo::default();
        sift_host_derived_inspect_meta_info(
            index,
            meta.cast(),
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
            sift_derived_ledger_read(index, meta.cast(), &mut full, false);
            (*out).has_slack = true;
            (*out).slack_bytes = sift_derived_slack_bytes(full.records, full.n) as i64;
            if !full.records.is_null() {
                sift_host_free(full.records);
                sift_host_free(full.blocks);
            }
            if !full.epochs.is_null() {
                sift_host_free(full.epochs);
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
    unsafe {
        sift_derived_maint_due(SiftDerivedMaintDueArgs {
            state,
            lagging,
            scope: is_scope,
            reusable_blocks: reusable_blocks as u64,
            high_water,
            rel_blocks,
            tail_blocks,
            dirty: &*dirty,
        })
    }
}
pub unsafe extern "C" fn sift_derived_status(
    row: *mut sift_abi::handles::StatusRow,
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_STATUS);
    unsafe {
        sift_host_derived_status_run_pg(
            row.cast(),
            heap,
            base.cast(),
            index,
            status_read_cb,
            status_due_cb,
        );
    }
}
