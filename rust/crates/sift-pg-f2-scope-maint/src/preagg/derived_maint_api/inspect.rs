use super::step::sift_derived_needs_refresh;
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_STALE;
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::{
    SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED, SIFT_DERIVED_DIAG_HAS_DIRTY, SIFT_DERIVED_READY, host_alloc_array,
};
use crate::f2::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::f2::preagg::derived::demand::sift_derived_same_base;
use crate::f2::preagg::derived::epochs::sift_derived_epoch_pages;
use crate::f2::preagg::derived::ledger::{payload_reps, slack_bytes};
use crate::f2::preagg::derived::maintenance::sift_host_derived_inspect_meta_info;
use crate::f2::preagg::derived_host_plan::{
    sift_host_derived_inspect_check_dirty, sift_host_derived_inspect_dirty_exact, sift_host_derived_scope_pairs_changed,
};
use crate::f2::preagg::derived_ledger_api::dir::{sift_derived_ledger_first, sift_derived_ledger_read};
use crate::f2::preagg::derived_run::{
    sift_host_derived_base_has_rel, sift_host_derived_identity, sift_host_derived_pstrdup,
};
use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl::derived_bind::sift_derived_bound;
use crate::f2::preagg::pdl::derived_run::{
    sift_host_derived_check_interrupts, sift_host_derived_note_unusable_pg, sift_host_derived_status_run_pg,
};
use crate::host::sift_horizon_read_unguard;
use crate::preagg::api::abi::{CColMetaPageData, CDerivedBase};
use crate::preagg::lookup::orch::{CLookupPlannerFull, sift_lookup_planner_close};
use crate::shared::SiftPartDesc;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftColMetaPageData, SiftDerivedBase};
use sift_f2_derived::status::{DiagSizes, SiftDerivedDirty, cached_diag_applies, within_diag_budget};
use sift_pg_base::guard::opt_slice_mut;
type DerivedPartFn = unsafe extern "C" fn(*mut sift_abi::HostRel, u64, *const SiftPartDesc, *mut c_void);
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
use crate::host::sift_mem_allocset_create;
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
        let records = &ledger.records[..];
        let reps = host_alloc_array::<c_int>(records.len(), false);
        let n = payload_reps(records, false, opt_slice_mut(reps, records.len()));
        if let Some(cb) = visit {
            let reps_s = sift_pg_base::guard::opt_slice(reps, (n) as usize);
            for i in 0..n {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
                sift_host_derived_check_interrupts();
                let idx = reps_s[i as usize];
                cb(index, u64::from(part_id), &records[idx as usize].part, arg);
                drop(_mcxt);
                MemoryContextReset(scratch.cast());
            }
        }
        sift_host_free(reps);
        if !scratch.is_null() {
            MemoryContextDelete(scratch.cast());
        }
        ledger.records.free();
        ledger.blocks.free();
        n
    }
}
fn compute_derived_state(index: &sift_abi::HostRel, base: Option<&CDerivedBase>, header: &SiftDerivedLinkHeader) -> u8 {
    let Some(base) = base else {
        return SIFT_DERIVED_DETACHED;
    };
    if !sift_host_derived_base_has_rel(Some(base)) || header.derived_state == SIFT_DERIVED_DETACHED {
        return SIFT_DERIVED_DETACHED;
    }
    if header.derived_state == 0 {
        return SIFT_DERIVED_BUILDING;
    }
    let mut identity = SiftDerivedLinkHeader::default();
    sift_host_derived_identity(base, Some(index), &mut identity);
    if !unsafe { sift_derived_same_base(header, &identity) } {
        return SIFT_DERIVED_STALE;
    }
    header.derived_state
}
pub unsafe extern "C" fn sift_derived_note_unusable(
    index: *mut sift_abi::HostRel,
    base: *const SiftDerivedBase,
    header: *const SiftDerivedLinkHeader,
    arm: *const c_char,
) {
    unsafe {
        let st = compute_derived_state(&*index, base.cast::<CDerivedBase>().as_ref(), &*header);
        let arm = (!arm.is_null()).then(|| core::ffi::CStr::from_ptr(arm));
        sift_host_derived_note_unusable_pg(&*index, st, arm);
    }
}
const LAG_TEXT_CAP: usize = 384;
fn lag_buffer(text: &str) -> [u8; LAG_TEXT_CAP] {
    let mut buffer = [0; LAG_TEXT_CAP];
    let n = text.len().min(LAG_TEXT_CAP - 1);
    buffer[..n].copy_from_slice(&text.as_bytes()[..n]);
    buffer
}
fn derived_dirty_summary(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    meta: &CColMetaPageData,
    binding: &CDerivedBase,
    ledger: &SiftDerivedLedger,
    scope_root: Option<&SiftDerivedRecord>,
    state: u8,
) -> SiftDerivedDirty {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_DIRTY_SUMMARY);
    unsafe {
        let mut dirty = SiftDerivedDirty::default();
        if binding.rel.is_null() || state == SIFT_DERIVED_DETACHED {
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
        let exact_budget = within_diag_budget(DiagSizes {
            links: u64::from(mi.derived_links),
            base_partitions: mi.base_npartitions,
            base_rows: mi.base_total_rows,
            granule_rows: mi.granule_rows,
            epoch_pages: ep_pages,
        });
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
        let mut planner = <CLookupPlannerFull as sift_pg_base::zero::FromZeros>::new_zeroed();
        let mut spec = ptr::null();
        sift_host_derived_inspect_check_dirty(
            heap,
            index,
            ptr::from_ref(binding).cast(),
            ledger,
            scope_root,
            state,
            &mut dirty,
            &mut planner,
            &mut spec,
        );
        if state == SIFT_DERIVED_READY && dirty.quiet() {
            dirty.col_delta_present = mi.has_base_col_delta;
            if !dirty.col_delta_present {
                sift_lookup_planner_close(&mut planner);
                dirty.dirty_known = true;
                dirty.dirty_granules = 0;
                return dirty;
            }
        }
        if !exact_budget {
            sift_lookup_planner_close(&mut planner);
            if cached_diag_applies(state == SIFT_DERIVED_READY, &dirty, synced, mi.base_manifest_ver)
                && lr.has_diag
                && (lr.diag_flags & SIFT_DERIVED_DIAG_HAS_DIRTY) != 0
            {
                dirty.dirty_known = true;
                dirty.dirty_granules = i64::from(lr.diag_dirty_granules);
            }
            return dirty;
        }
        let mut full = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_derived_ledger_read(index.as_ptr(), ptr::from_ref(meta).cast(), &mut full, false);
        sift_host_derived_inspect_dirty_exact(
            heap,
            index,
            binding,
            &full,
            state,
            spec.cast::<crate::preagg::api::abi::CPreaggIndexSpec>().as_ref(),
            &mut planner,
            &mut dirty,
        );
        full.records.free();
        full.blocks.free();
        full.epochs.free();
        sift_lookup_planner_close(&mut planner);
        dirty
    }
}
pub(crate) fn status_read(
    heap: &sift_abi::HostRel,
    base: Option<&sift_abi::HostRel>,
    index: &sift_abi::HostRel,
    meta: &CColMetaPageData,
    check_lag: bool,
    out: &mut CDerivedStatusReadOut,
) {
    unsafe {
        let guarded = sift_horizon_read_guard(index.as_ptr());
        let mut ledger = SiftDerivedLedger::default();
        let mut scope_root = SiftDerivedRecord::default();
        let rel = base.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr);
        let binding = sift_derived_bound(heap.as_ptr(), index.as_ptr(), rel);
        sift_derived_ledger_read(index.as_ptr(), ptr::from_ref(meta).cast(), &mut ledger, true);
        let mut mi = CInspectMetaInfo::default();
        sift_host_derived_inspect_meta_info(index, meta, &binding, &ledger, 0, &mut mi);
        let has_scope_root = if mi.is_scope {
            sift_derived_ledger_first(Some(index), ptr::from_ref(meta).cast(), &raw mut ledger.header, &mut scope_root)
        } else {
            false
        };
        let state = compute_derived_state(index, Some(&binding), &ledger.header);
        let dirty =
            derived_dirty_summary(heap, index, meta, &binding, &ledger, has_scope_root.then_some(&scope_root), state);
        out.state = state;
        out.dirty = dirty;
        if state == SIFT_DERIVED_READY {
            let needs = dirty.lag_asks_refresh(mi.is_scope) && sift_derived_needs_refresh(heap, index);
            let pairs = dirty.lag_asks_pairs(mi.is_scope, needs)
                && has_scope_root
                && scope_root.link.derived_gen != 0
                && sift_host_derived_scope_pairs_changed(index, &scope_root);
            let label = sift_f2_part::lookup::decl::lookup_impact_label(dirty.lookup_kinds);
            let lag = dirty.lag_text(mi.is_scope, needs, pairs, label).map(|text| lag_buffer(&text));
            out.lagging = lag.is_some();
            if let Some(text) = lag.filter(|_| check_lag) {
                out.derived_lag = sift_host_derived_pstrdup(text.as_ptr().cast());
            }
        }
        if ledger.has_diag {
            out.has_slack = true;
            out.slack_bytes = ledger.total_slack_bytes as i64;
        } else if mi.derived_links == 0 {
            out.has_slack = true;
            out.slack_bytes = 0;
        } else if mi.is_scope && mi.derived_links == 1 && has_scope_root {
            out.has_slack = true;
            out.slack_bytes = slack_bytes(core::slice::from_ref(&scope_root)) as i64;
        } else if mi.is_scope
            && !ledger.v3
            && within_diag_budget(DiagSizes {
                links: u64::from(mi.derived_links),
                base_partitions: 0,
                base_rows: 0,
                granule_rows: 1,
                epoch_pages: 0,
            })
        {
            let mut full = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
            sift_derived_ledger_read(index.as_ptr(), ptr::from_ref(meta).cast(), &mut full, false);
            out.has_slack = true;
            out.slack_bytes = slack_bytes(&full.records) as i64;
            full.records.free();
            full.blocks.free();
            full.epochs.free();
        }
        out.live_rows = ledger.header.total_linked_rows as i64;
        out.data_bytes = ledger.header.total_derived_bytes as i64;
        sift_horizon_read_unguard(index.as_ptr(), guarded);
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
        sift_host_derived_status_run_pg(row.cast(), &*heap, base.as_ref(), &*index);
    }
}

sift_pg_base::from_zeros!(CInspectMetaInfo, CDerivedStatusReadOut);
