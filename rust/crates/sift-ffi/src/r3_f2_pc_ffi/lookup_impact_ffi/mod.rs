//! Direct Rust orchestration replacing `src/col/f2/lookup/impact.c`,
//! backed by `#![forbid(unsafe_code)]` `sift-f2-part::lookup_cache::PlanPayloadCache`.
//!
//! Eliminates all 7 `sift_rs_plan_payload_*` micro-FFI exports.

use crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_host_lookup_corrupt;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
unsafe fn sift_derived_list_stamps_current(
    verdict: *mut c_void,
    lookup: *const SiftDerivedListPart,
    snap: *mut c_void,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_derived_list_stamps_current(
            verdict.cast(),
            lookup,
            snap,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
pub(super) use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_dirty_view, sift_host_lookup_cache_reset_scratch,
};
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_host_lookup_base_part_pruned, sift_host_lookup_spec_cache,
    sift_host_lookup_spec_dirty_view,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_UNUSED};
use sift_f2_derived::record::{SIFT_DERIVED_PART_ID, apply_conn_stamp_cert, is_synthetic_gen};
use sift_f2_part::lookup_cache::PlanPayloadCache;
use sift_f2_part::lookup_decl::lookup_impact_label;

use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftConnStamp, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    sift_derived_get, sift_derived_lower, sift_derived_next_record,
};
use crate::f2c_preagg_derived_ffi::lookup_deps::{SiftDerivedListPart, SiftLookupDirtyView};
use crate::f2c_preagg_derived_ffi::lookup_read_api::{
    sift_derived_list_matches_view, sift_derived_list_open_plan,
};
use crate::f2c_preagg_derived_ffi::lookup_route::{SiftPlanBudget, sift_plan_budget_charge};
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;

use super::lookup_raw_map::CDerivedListHdr;
use super::lookup_route_ffi::{
    CDerivedListBuildView, SiftLookupRouteView, lookup_route_affected, lookup_route_close,
    lookup_route_open, lookup_route_payload_clean,
};

const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1u32 << 4;
const SIFT_DERIVED_LOOKUP_STAMPS: u32 = 1u32 << 9;
const SIFT_DERIVED_PAYLOAD_SLICE: u32 = 1u32 << 13;

#[inline]
fn record_payload_range(rec: &SiftDerivedRecord) -> CDerivedPayloadRange {
    let is_slice = (rec.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0;
    let phys = if is_slice {
        rec.payload_slice & 0xFFFF
    } else {
        0
    };
    let len = if (rec.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        1
    } else if is_slice {
        rec.payload_slice >> 16
    } else {
        rec.part.ngranules
    };
    CDerivedPayloadRange {
        source_gen: rec.link.src_gen,
        payload_id: rec.link.derived_gen,
        logical_start: rec.granule,
        physical_start: phys,
        len,
        _pad0: 0,
    }
}

/// C-ABI mirror of `SiftLookupPartImpact` (`src/col/f2/lookup/impact.h`, 20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLookupPartImpact {
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub route_only_granules: u32,
    pub kinds: u32,
    pub stamps_current: bool,
    pub base_pruned: bool,
    pub reusable: bool,
    pub _pad: u8,
}

const _: () = assert!(size_of::<CLookupPartImpact>() == 20);

/// C-ABI mirror of `SiftLookupPlanCtx` (`src/col/f2/lookup/impact.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLookupPlanCtx {
    pub route: *mut SiftLookupRouteView,
    pub budget: *mut SiftPlanBudget,
    pub cert_dirty: *const SiftLookupDirtyView,
    pub cert_fk: c_int,
    pub cert_all_clean: bool,
    pub cert_dirty_ready: bool,
    pub cert_route_exact: bool,
    pub _pad0: u8,
    pub cert_affected_bm: *const u8,
    pub cert_any_moved: bool,
    pub _pad1: [u8; 7],
}

const _: () = assert!(size_of::<CLookupPlanCtx>() == 48);

/// C-ABI mirror of PostgreSQL `MemoryContextCallback` (24 bytes).
#[repr(C)]
struct PgMcxtCallback {
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    next: *mut c_void,
}

/// C-ABI mirror of `SiftDerivedPayloadRange` (`src/col/f2/derived/derived.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CDerivedPayloadRange {
    pub source_gen: u64,
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
    pub _pad0: u32,
}

const _: () = assert!(size_of::<CDerivedPayloadRange>() == 32);

unsafe extern "C" {

    fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextReset(cx: *mut c_void);
    fn MemoryContextDelete(cx: *mut c_void);
    fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut PgMcxtCallback);
    fn sift_part_open_desc(
        rel: *mut c_void,
        desc: *const SiftPartDesc,
        part_id: u32,
    ) -> *mut CSiftPart;

}

#[inline]
pub(super) unsafe fn mark_bit(bits: *mut u64, g: u32) {
    if !bits.is_null() {
        // SAFETY: `bits` covers `g / 64`.
        unsafe { *bits.add((g / 64) as usize) |= 1u64 << (g % 64) };
    }
}

#[inline]
pub(super) unsafe fn mark_range(bits: *mut u64, start: u32, count: u32) {
    if bits.is_null() || count == 0 {
        return;
    }
    for i in 0..count {
        // SAFETY: `bits` covers `start + count` bits.
        unsafe { mark_bit(bits, start + i) };
    }
}

#[inline]
fn stamp_to_bytes(s: &SiftConnStamp) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&s.lineage.to_ne_bytes());
    b[8..12].copy_from_slice(&s.xmin.to_ne_bytes());
    b[12..16].copy_from_slice(&s.reserved.to_ne_bytes());
    b
}

#[inline]
pub(super) fn hdr_stamp_bytes(dh: &CDerivedListHdr) -> ([u8; 16], [u8; 16]) {
    let es = stamp_to_bytes(&SiftConnStamp {
        lineage: dh.entity_stamp_lineage,
        xmin: dh.entity_stamp_xmin,
        reserved: dh.entity_stamp_reserved,
    });
    let ls = stamp_to_bytes(&SiftConnStamp {
        lineage: dh.lookup_stamp_lineage,
        xmin: dh.lookup_stamp_xmin,
        reserved: dh.lookup_stamp_reserved,
    });
    (es, ls)
}

fn bytes_to_stamp(b: &[u8; 16]) -> SiftConnStamp {
    let lineage = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let xmin = u32::from_ne_bytes([b[8], b[9], b[10], b[11]]);
    let reserved = u32::from_ne_bytes([b[12], b[13], b[14], b[15]]);
    SiftConnStamp {
        lineage,
        xmin,
        reserved,
    }
}

#[inline]
fn apply_one_cert(cert: &SiftConnStamp, dst: &mut SiftConnStamp, full: bool) {
    let wc = sift_f2_wire::epoch_wire::SiftConnStamp {
        lineage: cert.lineage,
        xmin: cert.xmin,
        reserved: cert.reserved,
    };
    let mut wd = sift_f2_wire::epoch_wire::SiftConnStamp {
        lineage: dst.lineage,
        xmin: dst.xmin,
        reserved: dst.reserved,
    };
    apply_conn_stamp_cert(&wc, &mut wd, full);
    dst.lineage = wd.lineage;
    dst.xmin = wd.xmin;
    dst.reserved = wd.reserved;
}

unsafe fn apply_lookup_cert(
    ledger: *const SiftDerivedLedger,
    record: *const SiftDerivedRecord,
    es: &mut SiftConnStamp,
    ls: &mut SiftConnStamp,
) {
    if !ledger.is_null() {
        // SAFETY: `ledger` is valid.
        let lr = unsafe { &*ledger };
        if lr.lookup_certified {
            let full = lr.header.synced_base_manifest_version != 0;
            apply_one_cert(&lr.certified_lookup[0], es, full);
            apply_one_cert(&lr.certified_lookup[1], ls, full);
        }
    }
    if !record.is_null() {
        // SAFETY: `record` is valid.
        let rr = unsafe { &*record };
        if (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0 {
            // SAFETY: `ledger` is null or valid.
            let full = ledger.is_null() || !unsafe { (*ledger).lookup_certified };
            apply_one_cert(&rr.lookup_stamp[0], es, full);
            apply_one_cert(&rr.lookup_stamp[1], ls, full);
        }
    }
}

unsafe fn make_stamp_part(
    hdr: &CDerivedListHdr,
    source: *mut c_void,
    where_str: *mut c_char,
    es: &SiftConnStamp,
    ls: &SiftConnStamp,
) -> SiftDerivedListPart {
    // SAFETY: zero-initializing POD C mirror struct.
    let mut dlp: SiftDerivedListPart = unsafe { MaybeUninit::zeroed().assume_init() };
    dlp.source = source;
    let mut h = *hdr;
    if !where_str.is_null() {
        // SAFETY: `where_str` is NUL-terminated.
        h.where_str_len = unsafe { core::ffi::CStr::from_ptr(where_str) }
            .to_bytes()
            .len() as u32;
    }
    h.entity_stamp_lineage = es.lineage;
    h.entity_stamp_xmin = es.xmin;
    h.entity_stamp_reserved = es.reserved;
    h.lookup_stamp_lineage = ls.lineage;
    h.lookup_stamp_xmin = ls.xmin;
    h.lookup_stamp_reserved = ls.reserved;
    // SAFETY: `CDerivedListHdr` and `SiftDerivedListHdr` are both 168-byte C-ABI mirrors of the same C struct.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const h).cast::<u8>(),
            (&raw mut dlp.hdr).cast::<u8>(),
            size_of::<CDerivedListHdr>(),
        );
    }
    dlp.where_str = where_str;
    dlp
}

#[inline]
pub(super) unsafe fn hdr_of_part(dlp: *const SiftDerivedListPart) -> *const CDerivedListHdr {
    // SAFETY: `dlp.hdr` has identical 168-byte layout to `CDerivedListHdr`.
    unsafe { (&raw const (*dlp).hdr).cast::<CDerivedListHdr>() }
}

#[inline]
unsafe fn hdr_of_part_mut(dlp: *mut SiftDerivedListPart) -> *mut CDerivedListHdr {
    // SAFETY: `dlp.hdr` has identical 168-byte layout to `CDerivedListHdr`.
    unsafe { (&raw mut (*dlp).hdr).cast::<CDerivedListHdr>() }
}

unsafe fn verify_first_payload_identity(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    view: *const CDerivedListBuildView,
    budget: *mut SiftPlanBudget,
) -> bool {
    let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
    // SAFETY: zero live `Drop` locals; reads ledger records and opens first non-synthetic payload.
    unsafe {
        let total = (*ledger).n;
        for i in 0..total {
            let r = &*sift_derived_get(ledger, i, item.as_mut_ptr());
            if is_synthetic_gen(r.link.src_gen) || r.link.derived_gen == 0 {
                continue;
            }
            let cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift lookup cert check".as_ptr(),
            );
            let saved = MemoryContextSwitchTo(cx);
            let part = sift_part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID);
            let dlp = sift_derived_list_open_plan(index, part);
            let _ = sift_plan_budget_charge(budget, BLCKSZ as u64);
            let ok = if !dlp.is_null() {
                let dh = &*hdr_of_part(dlp);
                let vh = &(*view).header;
                sift_derived_list_matches_view(dlp, view)
                    && dh.entity_rel_loc == vh.entity_rel_loc
                    && dh.entity_jrnl_loc == vh.entity_jrnl_loc
                    && dh.lookup_rel_loc == vh.lookup_rel_loc
                    && dh.lookup_jrnl_loc == vh.lookup_jrnl_loc
            } else {
                false
            };
            MemoryContextSwitchTo(saved);
            MemoryContextDelete(cx);
            return ok;
        }
    }
    false
}

/// Initializes refresh-wide lookup plan context (`sift_lookup_plan_ctx_init`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_plan_ctx_init(
    lctx: *mut CLookupPlanCtx,
    index: *mut c_void,
    spec: *const c_void,
    ledger: *const SiftDerivedLedger,
    view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    cx: *mut c_void,
    budget: *mut SiftPlanBudget,
) {
    // SAFETY: zero live `Drop` locals; initializes `lctx`.
    unsafe {
        ptr::write_bytes(lctx, 0, 1);
        (*lctx).budget = budget;
        if ledger.is_null() || view.is_null() || (*view).snapshot.is_null() {
            return;
        }
        if !(*ledger).lookup_certified {
            (*lctx).route = lookup_route_open(index, ledger, view, cx);
            return;
        }
        let synth = make_stamp_part(
            &(*view).header,
            index,
            (*view).where_str,
            &(*ledger).certified_lookup[0],
            &(*ledger).certified_lookup[1],
        );
        if !verdict.is_null()
            && sift_derived_list_stamps_current(verdict, &synth, (*view).snapshot)
            && verify_first_payload_identity(index, ledger, view, budget)
        {
            (*lctx).cert_all_clean = true;
            return;
        }
        (*lctx).route = lookup_route_open(index, ledger, view, cx);
        if !spec.is_null() {
            let mut fk: c_int = -1;
            let dirty =
                sift_host_lookup_spec_dirty_view(spec, view, hdr_of_part(&synth), &mut fk, cx);
            if !dirty.is_null() {
                (*lctx).cert_dirty = dirty;
                (*lctx).cert_fk = fk;
                (*lctx).cert_any_moved = !(*dirty).entity_unchanged || !(*dirty).lookup_unchanged;
                if !(*lctx).route.is_null() {
                    (*lctx).cert_affected_bm = lookup_route_affected(
                        (*lctx).route,
                        dirty,
                        &raw mut (*lctx).cert_route_exact,
                    );
                }
                (*lctx).cert_dirty_ready = true;
            }
        }
    }
}

/// Releases refresh-wide lookup plan context (`sift_lookup_plan_ctx_end`).
///
/// # Safety
/// `lctx` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_plan_ctx_end(lctx: *mut CLookupPlanCtx) {
    if lctx.is_null() {
        return;
    }
    // SAFETY: `lctx` is valid.
    unsafe {
        lookup_route_close((*lctx).route);
        ptr::write_bytes(lctx, 0, 1);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn base_part_pruned(
    base: *const c_void,
    spec: *const c_void,
    source: *const SiftDerivedSourcePart,
    ledger: *const SiftDerivedLedger,
    view: *const CDerivedListBuildView,
    lctx: *const CLookupPlanCtx,
    budget: *mut SiftPlanBudget,
    any_journal_moved: &mut bool,
) -> bool {
    *any_journal_moved = false;
    // SAFETY: checks preconditions with zero live `Drop` locals.
    unsafe {
        if base.is_null()
            || !(*ledger).lookup_certified
            || view.is_null()
            || (*view).snapshot.is_null()
            || (*view).cache_failed
        {
            return false;
        }
        let pcx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift lookup impact base prune".as_ptr(),
        );
        let saved = MemoryContextSwitchTo(pcx);
        let mut fk: c_int = -1;
        let dirty = if !lctx.is_null() && !(*lctx).cert_dirty.is_null() && (*lctx).cert_fk >= 0 {
            fk = (*lctx).cert_fk;
            (*lctx).cert_dirty
        } else {
            let mut hdr = (*view).header;
            hdr.entity_stamp_lineage = (*ledger).certified_lookup[0].lineage;
            hdr.entity_stamp_xmin = (*ledger).certified_lookup[0].xmin;
            hdr.entity_stamp_reserved = (*ledger).certified_lookup[0].reserved;
            hdr.lookup_stamp_lineage = (*ledger).certified_lookup[1].lineage;
            hdr.lookup_stamp_xmin = (*ledger).certified_lookup[1].xmin;
            hdr.lookup_stamp_reserved = (*ledger).certified_lookup[1].reserved;
            sift_host_lookup_spec_dirty_view(spec, view, &hdr, &mut fk, pcx)
        };
        let mut pruned = false;
        if !dirty.is_null() {
            *any_journal_moved = !(*dirty).entity_unchanged || !(*dirty).lookup_unchanged;
            if (*dirty).lookup_unchanged && (*dirty).entity_exact && !(*dirty).entity_unkeyed_add {
                if (*dirty).entity_ids.n == 0 {
                    pruned = true;
                } else {
                    let _ = sift_plan_budget_charge(budget, BLCKSZ as u64);
                    pruned = sift_host_lookup_base_part_pruned(
                        base,
                        &(*source).part,
                        (*source).part_id,
                        fk,
                        dirty,
                    );
                }
            }
        }
        MemoryContextSwitchTo(saved);
        MemoryContextDelete(pcx);
        pruned
    }
}

mod range;
use range::plan_payload_range;

#[allow(clippy::too_many_arguments)]
unsafe fn route_range_pruned(
    index: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    ledger: *const SiftDerivedLedger,
    rec: *const SiftDerivedRecord,
    range: &CDerivedPayloadRange,
    spec: *const c_void,
    view: *const CDerivedListBuildView,
    verdict: *mut c_void,
    stamps_matched: &mut bool,
) -> bool {
    *stamps_matched = false;
    // SAFETY: checks route pruning with zero live `Drop` locals.
    unsafe {
        if lctx.is_null() || (*lctx).route.is_null() {
            return false;
        }
        if (*ledger).lookup_certified {
            return (*lctx).cert_dirty_ready
                && (*lctx).cert_route_exact
                && lookup_route_payload_clean(
                    (*lctx).route,
                    (*lctx).cert_affected_bm,
                    range.payload_id,
                );
        }
        if ((*rec).link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0 {
            let synth = make_stamp_part(
                &(*view).header,
                index,
                (*view).where_str,
                &(*rec).lookup_stamp[0],
                &(*rec).lookup_stamp[1],
            );
            if !verdict.is_null()
                && sift_derived_list_stamps_current(verdict, &synth, (*view).snapshot)
            {
                *stamps_matched = true;
                return true;
            }
            let dirty = sift_host_lookup_spec_dirty_view(
                spec,
                view,
                hdr_of_part(&synth),
                ptr::null_mut(),
                sift_f2c_current_mem_ctx().cast(),
            );
            if !dirty.is_null() {
                let mut exact = false;
                let bm = lookup_route_affected((*lctx).route, dirty, &mut exact);
                if exact && lookup_route_payload_clean((*lctx).route, bm, range.payload_id) {
                    return true;
                }
            }
        }
    }
    false
}

unsafe extern "C" fn pcache_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a PG-allocated slot holding `*mut PlanPayloadCache`.
    let slot = unsafe { &mut *arg.cast::<*mut PlanPayloadCache>() };
    if !(*slot).is_null() {
        // SAFETY: `*slot` was created via `Box::into_raw`.
        unsafe { drop(Box::from_raw(*slot)) };
        *slot = ptr::null_mut();
    }
}

/// Evaluates snapshot-bound lookup dirty impact for one source part (`sift_lookup_plan_part`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_plan_part(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    source: *const SiftDerivedSourcePart,
    ledger: *const SiftDerivedLedger,
    view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    stop_on_first_dirty: bool,
    note_stats: bool,
    dirty_bits: *mut u64,
    impact: *mut CLookupPartImpact,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_LOOKUP_PLAN_PART,
    );
    // SAFETY: zero live `Drop` locals; `pcache` is owned by `plan_cx` reset callback.
    unsafe {
        let pgen = (*source).part.part_gen;
        let ng_total = (*source).part.ngranules.max(1);
        let cert_clean = !lctx.is_null() && (*lctx).cert_all_clean;
        let budget = if !lctx.is_null() {
            (*lctx).budget
        } else {
            ptr::null_mut()
        };
        let route_only = impact.is_null();

        if !route_only {
            impact.write(CLookupPartImpact {
                ngranules: ng_total,
                ..CLookupPartImpact::default()
            });
        }
        if ledger.is_null() || view.is_null() || (*view).snapshot.is_null() {
            if route_only {
                return false;
            }
            (*impact).dirty_granules = ng_total;
            (*impact).kinds = SIFT_LOOKUP_IMPACT_FULL;
            mark_range(dirty_bits, 0, ng_total);
            return false;
        }
        if route_only
            && !cert_clean
            && (lctx.is_null()
                || !(*ledger).lookup_certified
                || !(*lctx).cert_dirty_ready
                || !(*lctx).cert_route_exact)
        {
            return false;
        }
        let mut any_moved = false;
        let mut pruned = false;
        if !cert_clean && !route_only {
            if !lctx.is_null() && (*lctx).cert_dirty_ready {
                any_moved = (*lctx).cert_any_moved;
            }
            if lctx.is_null() || !(*lctx).cert_dirty_ready || !(*lctx).cert_route_exact {
                pruned = base_part_pruned(
                    base,
                    spec,
                    source,
                    ledger,
                    view,
                    lctx,
                    budget,
                    &mut any_moved,
                );
            }
        }

        let mut covered: u32 = 0;
        let mut plan_cx: *mut c_void = ptr::null_mut();
        let mut payload_cx: *mut c_void = ptr::null_mut();
        let mut pcache_slot: *mut *mut PlanPayloadCache = ptr::null_mut();
        let mut all_stamps_current = true;
        let mut bail = false;

        let mut pos = sift_derived_lower(ledger, pgen);
        let mut rec = MaybeUninit::<SiftDerivedRecord>::zeroed();
        while sift_derived_next_record(ledger, pgen, &mut pos, rec.as_mut_ptr()) {
            let rec_ref = rec.assume_init_ref();
            let range = record_payload_range(rec_ref);
            let span = range.len.max(1);
            if range.logical_start != covered || range.payload_id == 0 {
                if route_only {
                    return false;
                }
                (*impact).dirty_granules += ng_total - covered;
                (*impact).kinds |= SIFT_LOOKUP_IMPACT_FULL;
                mark_range(dirty_bits, covered, ng_total - covered);
                bail = true;
                break;
            }
            if cert_clean {
                covered += span;
                continue;
            }
            if pruned {
                #[cfg(feature = "testing")]
                if note_stats {
                    sift_preagg_refresh_stats.lookup_exact_matches += i64::from(span);
                }
                covered += span;
                continue;
            }
            let mut stamps_matched = false;
            if route_range_pruned(
                index,
                lctx,
                ledger,
                rec_ref,
                &range,
                spec,
                view,
                verdict,
                &mut stamps_matched,
            ) {
                if !stamps_matched {
                    all_stamps_current = false;
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += i64::from(span);
                    }
                }
                covered += span;
                continue;
            }
            if route_only {
                return false;
            }
            if !lctx.is_null() && (*lctx).cert_dirty_ready && (*lctx).cert_route_exact && !pruned {
                pruned = base_part_pruned(
                    base,
                    spec,
                    source,
                    ledger,
                    view,
                    lctx,
                    budget,
                    &mut any_moved,
                );
                if pruned {
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += i64::from(span);
                    }
                    covered += span;
                    continue;
                }
            }
            if plan_cx.is_null() {
                plan_cx = sift_mem_allocset_create(
                    sift_f2c_current_mem_ctx().cast(),
                    c"sift lookup impact plan".as_ptr(),
                );
                payload_cx =
                    sift_mem_allocset_create(plan_cx, c"sift lookup impact payload".as_ptr());
                let saved = MemoryContextSwitchTo(plan_cx);
                pcache_slot = crate::f2_derived_compact_ffi::host_alloc_bytes(
                    size_of::<*mut PlanPayloadCache>(),
                    true,
                )
                .cast::<*mut PlanPayloadCache>();
                *pcache_slot = Box::into_raw(Box::new(PlanPayloadCache::new()));
                let cb = crate::f2_derived_compact_ffi::host_alloc_bytes(
                    size_of::<PgMcxtCallback>(),
                    true,
                )
                .cast::<PgMcxtCallback>();
                cb.write(PgMcxtCallback {
                    func: Some(pcache_reset_cb),
                    arg: pcache_slot.cast(),
                    next: ptr::null_mut(),
                });
                MemoryContextRegisterResetCallback(plan_cx, cb);
                MemoryContextSwitchTo(saved);
            }
            let pcache = *pcache_slot;
            let (found, mut view_ok, rdep_ready, mut phys_ng, mut base_es, mut base_ls) =
                match (*pcache).get(range.payload_id) {
                    Some(e) => (
                        true,
                        e.view_ok,
                        e.rdep_ready,
                        e.phys_ng,
                        bytes_to_stamp(&e.base_entity_stamp),
                        bytes_to_stamp(&e.base_lookup_stamp),
                    ),
                    None => (
                        false,
                        false,
                        false,
                        0,
                        SiftConnStamp::default(),
                        SiftConnStamp::default(),
                    ),
                };
            if found && view_ok && rdep_ready {
                apply_lookup_cert(ledger, rec_ref, &mut base_es, &mut base_ls);
                let es_b = stamp_to_bytes(&base_es);
                let ls_b = stamp_to_bytes(&base_ls);
                if let Some(check_len) = (*pcache).fast_range_clean(
                    range.payload_id,
                    &es_b,
                    &ls_b,
                    range.physical_start,
                    range.len,
                ) {
                    all_stamps_current = false;
                    #[cfg(feature = "testing")]
                    if note_stats {
                        sift_preagg_refresh_stats.lookup_exact_matches += i64::from(check_len);
                    }
                    let _ = check_len;
                    covered += span;
                    continue;
                }
            }
            let saved = MemoryContextSwitchTo(payload_cx);
            let part = sift_part_open_desc(index, &rec_ref.part, SIFT_DERIVED_PART_ID);
            let dlp = sift_derived_list_open_plan(index, part);
            let _ = sift_plan_budget_charge(budget, BLCKSZ as u64);
            if dlp.is_null() {
                sift_host_lookup_corrupt(
                    index,
                    c"A lookup preaggregate part has no list header.".as_ptr(),
                );
            }
            if !found {
                phys_ng = (*part).hdr.ngranules;
                view_ok = sift_derived_list_matches_view(dlp, view);
                let dh = &*hdr_of_part(dlp);
                let (es_b, ls_b) = hdr_stamp_bytes(dh);
                let (entry, _) = (*pcache).get_or_insert(range.payload_id);
                entry.phys_ng = phys_ng;
                entry.view_ok = view_ok;
                entry.base_entity_stamp = es_b;
                entry.base_lookup_stamp = ls_b;
            }
            {
                let dh = &mut *hdr_of_part_mut(dlp);
                let mut es = SiftConnStamp {
                    lineage: dh.entity_stamp_lineage,
                    xmin: dh.entity_stamp_xmin,
                    reserved: dh.entity_stamp_reserved,
                };
                let mut ls = SiftConnStamp {
                    lineage: dh.lookup_stamp_lineage,
                    xmin: dh.lookup_stamp_xmin,
                    reserved: dh.lookup_stamp_reserved,
                };
                apply_lookup_cert(ledger, rec_ref, &mut es, &mut ls);
                dh.entity_stamp_lineage = es.lineage;
                dh.entity_stamp_xmin = es.xmin;
                dh.entity_stamp_reserved = es.reserved;
                dh.lookup_stamp_lineage = ls.lineage;
                dh.lookup_stamp_xmin = ls.xmin;
                dh.lookup_stamp_reserved = ls.reserved;
            }
            if !view_ok {
                all_stamps_current = false;
                (*impact).dirty_granules += span;
                (*impact).kinds |= SIFT_LOOKUP_IMPACT_FULL;
                mark_range(dirty_bits, covered, span);
                bail = stop_on_first_dirty;
            } else if !verdict.is_null()
                && sift_derived_list_stamps_current(verdict, dlp, (*view).snapshot)
            {
                // Stamps match: all granules in this record are clean.
            } else {
                let cache = sift_host_lookup_spec_cache(spec, view);
                all_stamps_current = false;
                if cache.is_null() {
                    (*impact).dirty_granules += span;
                    (*impact).kinds |= SIFT_LOOKUP_IMPACT_FULL;
                    mark_range(dirty_bits, covered, span);
                    bail = stop_on_first_dirty;
                } else {
                    bail = plan_payload_range(
                        pcache,
                        range.payload_id,
                        phys_ng,
                        dlp,
                        &range,
                        span,
                        cache,
                        budget,
                        stop_on_first_dirty,
                        note_stats,
                        dirty_bits,
                        &mut *impact,
                    );
                }
            }
            MemoryContextSwitchTo(saved);
            MemoryContextReset(payload_cx);
            if bail {
                break;
            }
            covered += span;
        }
        if !plan_cx.is_null() {
            MemoryContextDelete(plan_cx);
        }
        if bail {
            return false;
        }
        if route_only {
            return covered == (*source).part.ngranules;
        }
        if covered != (*source).part.ngranules {
            if covered < ng_total {
                (*impact).dirty_granules += ng_total - covered;
                mark_range(dirty_bits, covered, ng_total - covered);
            }
            (*impact).kinds |= SIFT_LOOKUP_IMPACT_FULL;
            return false;
        }
        (*impact).base_pruned = pruned;
        (*impact).stamps_current = !pruned && all_stamps_current;
        if (*impact).dirty_granules == 0 {
            if !(*impact).stamps_current && (any_moved || !pruned) {
                (*impact).kinds |= SIFT_LOOKUP_IMPACT_UNUSED;
            }
            (*impact).reusable = true;
            return true;
        }
        false
    }
}

/// Returns human-readable label for a `SiftLookupImpactKind` bitmask (`sift_lookup_impact_label`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_lookup_impact_label(kinds: u32) -> *const c_char {
    match lookup_impact_label(kinds) {
        "entity+mapping" => c"entity+mapping".as_ptr(),
        "entity" => c"entity".as_ptr(),
        "mapping" => c"mapping".as_ptr(),
        "route-only" => c"route-only".as_ptr(),
        "unused" => c"unused".as_ptr(),
        _ => c"lookup".as_ptr(),
    }
}
