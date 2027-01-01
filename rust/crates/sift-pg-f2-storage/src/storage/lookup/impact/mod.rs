use crate::f2::storage::abi::mcxt_delete_raw as MemoryContextDelete;
use crate::f2::storage::abi::mcxt_reset_raw as MemoryContextReset;
use crate::f2::storage::abi::{SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS};
use crate::f2::storage::common::part_open_desc;
use crate::f2::storage::lookup::budget::PlanBudget;
use crate::f2::storage::lookup::raw_map::CDerivedListHdr;
use crate::f2::storage::lookup::route::{
    CDerivedListBuildView, SiftLookupRouteView, lookup_route_affected, lookup_route_close, lookup_route_open,
    lookup_route_payload_clean,
};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{
    DerivedPayloadRange, SiftConnStamp, SiftDerivedLedger, SiftDerivedListPart, SiftDerivedRecord,
    SiftDerivedSourcePart, SiftLookupDirtyView,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_UNUSED};
use sift_f2_derived::record::{SIFT_DERIVED_PART_ID, apply_conn_stamp_cert, is_synthetic_gen};
use sift_f2_part::lookup::cache::PlanPayloadCache;
use sift_f2_part::lookup::decl::lookup_impact_label;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
/// C-ABI mirror of `SiftLookupPartImpact` (`src/col/f2/journal.h`, 20 bytes).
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
/// C-ABI mirror of `SiftLookupPlanCtx` (`src/col/f2/journal.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLookupPlanCtx {
    pub route: *mut SiftLookupRouteView,
    pub budget: *const PlanBudget,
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
/// Marks granules in a bitmap that has a bit for each of them.
#[inline]
pub fn mark_granules(bits: &mut [u64], granules: Range<u32>) {
    for g in granules {
        bits[(g / 64) as usize] |= 1u64 << (g % 64);
    }
}
/// What a changed lookup table means for one base part.
#[derive(Debug)]
pub struct LookupDamage<'a> {
    pub impact: &'a mut CLookupPartImpact,
    pub dirty: &'a mut [u64],
}
impl LookupDamage<'_> {
    fn mark(&mut self, granules: Range<u32>, kinds: u32) {
        self.impact.dirty_granules += granules.len() as u32;
        self.impact.kinds |= kinds;
        mark_granules(self.dirty, granules);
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
    let es = stamp_to_bytes(&dh.entity_stamp);
    let ls = stamp_to_bytes(&dh.lookup_stamp);
    (es, ls)
}
fn bytes_to_stamp(b: &[u8; 16]) -> SiftConnStamp {
    let lineage = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let xmin = u32::from_ne_bytes([b[8], b[9], b[10], b[11]]);
    let reserved = u32::from_ne_bytes([b[12], b[13], b[14], b[15]]);
    SiftConnStamp { lineage, xmin, reserved }
}
#[inline]
fn apply_one_cert(cert: &SiftConnStamp, dst: &mut SiftConnStamp, full: bool) {
    let wc =
        sift_f2_wire::epoch_wire::SiftConnStamp { lineage: cert.lineage, xmin: cert.xmin, reserved: cert.reserved };
    let mut wd =
        sift_f2_wire::epoch_wire::SiftConnStamp { lineage: dst.lineage, xmin: dst.xmin, reserved: dst.reserved };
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
    unsafe {
        let mut apply_pair = |stamps: &[SiftConnStamp; 2], full: bool| {
            apply_one_cert(&stamps[0], es, full);
            apply_one_cert(&stamps[1], ls, full);
        };
        let mut certified = false;
        if let Some(lr) = ledger.as_ref()
            && lr.lookup_certified
        {
            certified = true;
            apply_pair(&lr.certified_lookup, lr.header.synced_base_manifest_version != 0);
        }
        if let Some(rr) = record.as_ref()
            && (rr.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0
        {
            apply_pair(&rr.lookup_stamp, !certified);
        }
    }
}
unsafe fn verify_first_payload_identity(
    index: &sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    view: *const CDerivedListBuildView,
    budget: Option<&PlanBudget>,
) -> bool {
    unsafe {
        for i in 0..(*ledger).len() {
            let r = pg_global::result_out(SiftDerivedRecord::default(), |r| {
                *r = (*ledger).record(i)?;
                Ok(())
            });
            if is_synthetic_gen(r.link.src_gen) || r.link.derived_gen == 0 {
                continue;
            }
            let cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
                (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
                c"sift lookup cert check".as_ptr(),
            );
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let part = part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID);
            let dlp = (crate::host::bindings().preagg.sift_derived_list_open_plan)(index.as_ptr(), part);
            charge(budget, BLCKSZ as u64);
            let ok = if !dlp.is_null() {
                let dh = &(*dlp).hdr;
                let vh = &(*view).header;
                (crate::host::bindings().preagg.sift_derived_list_matches_view)(dlp, view)
                    && dh.entity_rel_loc == vh.entity_rel_loc
                    && dh.entity_jrnl_loc == vh.entity_jrnl_loc
                    && dh.lookup_rel_loc == vh.lookup_rel_loc
                    && dh.lookup_jrnl_loc == vh.lookup_jrnl_loc
            } else {
                false
            };
            drop(_mcxt);
            MemoryContextDelete(cx.cast());
            return ok;
        }
    }
    false
}
#[derive(Debug)]
pub struct SiftLookupPlanCtxInitArgs<'a> {
    pub lctx: &'a mut CLookupPlanCtx,
    pub index: *mut sift_abi::HostRel,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub ledger: *const SiftDerivedLedger,
    pub view: *mut CDerivedListBuildView,
    pub verdict: *mut c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub budget: Option<&'a PlanBudget>,
}
pub unsafe fn sift_lookup_plan_ctx_init(
    SiftLookupPlanCtxInitArgs { lctx, index, spec, ledger, view, verdict, cx, budget }: SiftLookupPlanCtxInitArgs<'_>,
) {
    unsafe {
        *lctx = Default::default();
        lctx.budget = budget.map_or(ptr::null(), ptr::from_ref);
        let (Some(lr), Some(vr)) = (ledger.as_ref(), view.as_ref()) else {
            return;
        };
        if vr.snapshot.is_null() {
            return;
        }
        if !lr.lookup_certified {
            lctx.route = lookup_route_open(&*index, ledger, view, McxtRef::from_raw(cx));
            return;
        }
        let synth = SiftDerivedListPart::stamped(index, &vr.header, vr.where_str, Some(&lr.certified_lookup));
        if !verdict.is_null()
            && (crate::host::bindings().preagg.sift_derived_list_stamps_current)(verdict.cast(), &synth, vr.snapshot)
            && verify_first_payload_identity(&*index, ledger, view, budget)
        {
            lctx.cert_all_clean = true;
            return;
        }
        lctx.route = lookup_route_open(&*index, ledger, view, McxtRef::from_raw(cx));
        if !spec.is_null() {
            let mut fk: c_int = -1;
            let dirty_ptr = (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.cast(),
                view,
                &synth.hdr,
                &mut fk,
                cx,
            );
            if let Some(dirty) = dirty_ptr.as_ref() {
                lctx.cert_dirty = dirty_ptr;
                lctx.cert_fk = fk;
                lctx.cert_any_moved = !dirty.entity_unchanged || !dirty.lookup_unchanged;
                if !lctx.route.is_null() {
                    lctx.cert_affected_bm =
                        lookup_route_affected(lctx.route, dirty_ptr, &raw mut lctx.cert_route_exact);
                }
                lctx.cert_dirty_ready = true;
            }
        }
    }
}
pub unsafe fn sift_lookup_plan_ctx_end(lctx_ptr: *mut CLookupPlanCtx) {
    if let Some(lctx) = unsafe { lctx_ptr.as_mut() } {
        unsafe { lookup_route_close(lctx.route) };
        *lctx = Default::default();
    }
}

unsafe fn base_part_pruned(
    base: *const u8,
    spec: *const sift_abi::handles::SiftAggSpec,
    source: &SiftDerivedSourcePart,
    ledger: &SiftDerivedLedger,
    view_ptr: *const CDerivedListBuildView,
    lctx: &CLookupPlanCtx,
    budget: Option<&PlanBudget>,
    any_journal_moved: &mut bool,
) -> bool {
    *any_journal_moved = false;
    unsafe {
        let Some(view) = view_ptr.as_ref() else {
            return false;
        };
        if base.is_null() || !ledger.lookup_certified || view.snapshot.is_null() || view.cache_failed {
            return false;
        }
        let pcx = (crate::host::bindings().crt.sift_mem_allocset_create)(
            (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            c"sift lookup impact base prune".as_ptr(),
        );
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx.cast());
        let mut fk: c_int = -1;
        let dirty_ptr = if !lctx.cert_dirty.is_null() && lctx.cert_fk >= 0 {
            fk = lctx.cert_fk;
            lctx.cert_dirty
        } else {
            let mut hdr = view.header;
            hdr.entity_stamp = ledger.certified_lookup[0];
            hdr.lookup_stamp = ledger.certified_lookup[1];
            (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.cast(),
                view_ptr,
                &hdr,
                &mut fk,
                pcx.cast(),
            )
        };
        let mut pruned = false;
        if let Some(dirty) = dirty_ptr.as_ref() {
            *any_journal_moved = !dirty.entity_unchanged || !dirty.lookup_unchanged;
            if dirty.lookup_unchanged && dirty.entity_exact && !dirty.entity_unkeyed_add {
                if dirty.entity_ids.n == 0 {
                    pruned = true;
                } else {
                    charge(budget, BLCKSZ as u64);
                    pruned = (crate::host::bindings().preagg.sift_host_lookup_base_part_pruned)(
                        base.cast(),
                        &source.part,
                        source.part_id,
                        fk,
                        dirty_ptr,
                    );
                }
            }
        }
        drop(_mcxt);
        MemoryContextDelete(pcx.cast());
        pruned
    }
}
fn charge(budget: Option<&PlanBudget>, bytes: u64) {
    if let Some(budget) = budget {
        budget.charge(bytes);
    }
}
mod range;
use range::plan_payload_range;

unsafe fn route_range_pruned(
    index: &sift_abi::HostRel,
    lctx: &CLookupPlanCtx,
    ledger: &SiftDerivedLedger,
    rec: &SiftDerivedRecord,
    range: &DerivedPayloadRange,
    spec: *const sift_abi::handles::SiftAggSpec,
    view_ptr: *const CDerivedListBuildView,
    verdict: *mut c_void,
    stamps_matched: &mut bool,
) -> bool {
    *stamps_matched = false;
    unsafe {
        if lctx.route.is_null() {
            return false;
        }
        if ledger.lookup_certified {
            return lctx.cert_dirty_ready
                && lctx.cert_route_exact
                && lookup_route_payload_clean(lctx.route, lctx.cert_affected_bm, range.payload_id);
        }
        if (rec.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0 {
            let view = &*view_ptr;
            let synth =
                SiftDerivedListPart::stamped(index.as_ptr(), &view.header, view.where_str, Some(&rec.lookup_stamp));
            if !verdict.is_null()
                && (crate::host::bindings().preagg.sift_derived_list_stamps_current)(
                    verdict.cast(),
                    &synth,
                    view.snapshot,
                )
            {
                *stamps_matched = true;
                return true;
            }
            let dirty = (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.cast(),
                view_ptr,
                &synth.hdr,
                ptr::null_mut(),
                (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            );
            if !dirty.is_null() {
                let mut exact = false;
                let bm = lookup_route_affected(lctx.route, dirty, &mut exact);
                if exact && lookup_route_payload_clean(lctx.route, bm, range.payload_id) {
                    return true;
                }
            }
        }
    }
    false
}
pub unsafe fn sift_lookup_route_record_pruned(
    index: &sift_abi::HostRel,
    lctx: &CLookupPlanCtx,
    ledger: &SiftDerivedLedger,
    rec: &SiftDerivedRecord,
    spec: *const sift_abi::handles::SiftAggSpec,
    view: *const CDerivedListBuildView,
    stamps_matched: &mut bool,
) -> bool {
    *stamps_matched = false;
    if view.is_null() {
        return false;
    }
    unsafe {
        let range = rec.payload_range();
        route_range_pruned(index, lctx, ledger, rec, &range, spec, view, ledger.verdict, stamps_matched)
    }
}
#[derive(Debug)]
pub struct SiftLookupPlanPartArgs<'a> {
    pub index: *mut sift_abi::HostRel,
    pub base: *const u8,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub source: &'a SiftDerivedSourcePart,
    pub ledger: &'a SiftDerivedLedger,
    pub view: *mut CDerivedListBuildView,
    pub verdict: *mut c_void,
    pub lctx: &'a CLookupPlanCtx,
    pub note_stats: bool,
    /// Where to say what changed. Without it the answer comes from the routes alone, and a doubt is a change.
    pub damage: Option<LookupDamage<'a>>,
}
/// Whether every granule that the ledger has of a part still agrees with the lookup tables.
///
/// # Safety
/// The relation is open, and what the records point to is valid.
pub unsafe fn sift_lookup_plan_part(
    SiftLookupPlanPartArgs { index, base, spec, source, ledger, view, verdict, lctx, note_stats, mut damage }: SiftLookupPlanPartArgs<'_>,
) -> Result<bool, SiftError> {
    (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_LOOKUP_PLAN_PART);
    unsafe {
        let pgen = source.part.part_gen;
        let ng_total = source.part.ngranules.max(1);
        let cert_clean = lctx.cert_all_clean;
        let exact_route = lctx.cert_dirty_ready && lctx.cert_route_exact;
        let budget = lctx.budget.as_ref();
        if let Some(damage) = &mut damage {
            *damage.impact = CLookupPartImpact { ngranules: ng_total, ..CLookupPartImpact::default() };
        }
        let Some(vr) = view.as_ref().filter(|view| !view.snapshot.is_null()) else {
            if let Some(damage) = &mut damage {
                damage.mark(0..ng_total, SIFT_LOOKUP_IMPACT_FULL);
            }
            return Ok(false);
        };
        let route_only = damage.is_none();
        if route_only && !cert_clean && !(ledger.lookup_certified && exact_route) {
            return Ok(false);
        }
        let (mut any_moved, mut pruned) = (false, false);
        if !cert_clean && !route_only {
            any_moved = lctx.cert_dirty_ready && lctx.cert_any_moved;
            if !exact_route {
                pruned = base_part_pruned(base, spec, source, ledger, view, lctx, budget, &mut any_moved);
            }
        }
        let mut covered = 0u32;
        let mut plan_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut payload_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut pcache: *mut PlanPayloadCache = ptr::null_mut();
        let (mut all_stamps_current, mut bail) = (true, false);
        let mut at = ledger.lower(pgen)?;
        while let Some(rec) = ledger.next_of(pgen, &mut at)? {
            let rec_ref = &rec;
            let range = rec_ref.payload_range();
            let span = range.len.max(1);
            if range.logical_start != covered || range.payload_id == 0 {
                if let Some(damage) = &mut damage {
                    damage.mark(covered..ng_total, SIFT_LOOKUP_IMPACT_FULL);
                }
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
            if route_range_pruned(&*index, lctx, ledger, rec_ref, &range, spec, view, verdict, &mut stamps_matched) {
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
            let Some(damage) = &mut damage else {
                return Ok(false);
            };
            if exact_route {
                pruned = base_part_pruned(base, spec, source, ledger, view, lctx, budget, &mut any_moved);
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
                plan_cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
                    (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
                    c"sift lookup impact plan".as_ptr(),
                )
                .cast();
                payload_cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
                    plan_cx,
                    c"sift lookup impact payload".as_ptr(),
                )
                .cast();
                pcache = sift_pg_base::pg::mcxt::pg_own_box(plan_cx, PlanPayloadCache::new())?.0;
            }
            let pc_ref = &mut *pcache;
            let (found, mut view_ok, rdep_ready, mut phys_ng, mut base_es, mut base_ls) =
                match pc_ref.get(range.payload_id) {
                    Some(e) => (
                        true,
                        e.view_ok,
                        e.rdep_ready,
                        e.phys_ng,
                        bytes_to_stamp(&e.base_entity_stamp),
                        bytes_to_stamp(&e.base_lookup_stamp),
                    ),
                    None => (false, false, false, 0, SiftConnStamp::default(), SiftConnStamp::default()),
                };
            if found && view_ok && rdep_ready {
                apply_lookup_cert(ledger, rec_ref, &mut base_es, &mut base_ls);
                let es_b = stamp_to_bytes(&base_es);
                let ls_b = stamp_to_bytes(&base_ls);
                if let Some(check_len) =
                    pc_ref.fast_range_clean(range.payload_id, &es_b, &ls_b, range.physical_start, range.len)
                {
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
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(payload_cx);
            let part = part_open_desc(&*index, &rec_ref.part, SIFT_DERIVED_PART_ID);
            let dlp = (crate::host::bindings().preagg.sift_derived_list_open_plan)(index, part);
            charge(budget, BLCKSZ as u64);
            if dlp.is_null() {
                (crate::host::bindings().preagg.sift_host_derived_corrupt)(
                    index,
                    c"A lookup preaggregate part has no list header.".as_ptr(),
                );
            }
            if !found {
                phys_ng = (*part).hdr().ngranules;
                view_ok = (crate::host::bindings().preagg.sift_derived_list_matches_view)(dlp, view);
                let dh = &(*dlp).hdr;
                let (es_b, ls_b) = hdr_stamp_bytes(dh);
                let (entry, _) = pc_ref.get_or_insert(range.payload_id);
                entry.phys_ng = phys_ng;
                entry.view_ok = view_ok;
                entry.base_entity_stamp = es_b;
                entry.base_lookup_stamp = ls_b;
            }
            {
                let dh = &mut (*dlp).hdr;
                let mut es = dh.entity_stamp;
                let mut ls = dh.lookup_stamp;
                apply_lookup_cert(ledger, rec_ref, &mut es, &mut ls);
                dh.entity_stamp = es;
                dh.lookup_stamp = ls;
            }
            let whole = covered..covered + span;
            if !view_ok {
                all_stamps_current = false;
                damage.mark(whole, SIFT_LOOKUP_IMPACT_FULL);
            } else if verdict.is_null()
                || !(crate::host::bindings().preagg.sift_derived_list_stamps_current)(verdict.cast(), dlp, vr.snapshot)
            {
                let cache = (crate::host::bindings().preagg.sift_host_lookup_spec_cache)(spec.cast(), view);
                all_stamps_current = false;
                if cache.is_null() {
                    damage.mark(whole, SIFT_LOOKUP_IMPACT_FULL);
                } else {
                    plan_payload_range(pc_ref, phys_ng, dlp, &range, span, cache, budget, note_stats, damage);
                }
            }
            drop(_mcxt);
            MemoryContextReset(payload_cx);
            covered += span;
        }
        if !plan_cx.is_null() {
            MemoryContextDelete(plan_cx);
        }
        if bail {
            return Ok(false);
        }
        let ngranules = source.part.ngranules;
        let Some(mut damage) = damage else {
            return Ok(covered == ngranules);
        };
        if covered != ngranules {
            damage.mark(covered..ng_total, SIFT_LOOKUP_IMPACT_FULL);
            return Ok(false);
        }
        let im = damage.impact;
        im.base_pruned = pruned;
        im.stamps_current = !pruned && all_stamps_current;
        if im.dirty_granules == 0 {
            if !im.stamps_current && (any_moved || !pruned) {
                im.kinds |= SIFT_LOOKUP_IMPACT_UNUSED;
            }
            im.reusable = true;
            return Ok(true);
        }
        Ok(false)
    }
}
pub fn sift_lookup_impact_label(kinds: u32) -> *const c_char {
    match lookup_impact_label(kinds) {
        "entity+mapping" => c"entity+mapping".as_ptr(),
        "entity" => c"entity".as_ptr(),
        "mapping" => c"mapping".as_ptr(),
        "route-only" => c"route-only".as_ptr(),
        "unused" => c"unused".as_ptr(),
        _ => c"lookup".as_ptr(),
    }
}
