use crate::f2::storage::abi::mcxt_delete_raw as MemoryContextDelete;
use crate::f2::storage::abi::mcxt_reset_raw as MemoryContextReset;
use crate::f2::storage::abi::{SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS};
use crate::f2::storage::common::part_open_desc;
use crate::f2::storage::lookup::budget::PlanBudget;
use crate::f2::storage::lookup::raw_map::CDerivedListHdr;
use crate::f2::storage::lookup::route::{LookupRoutes, LookupView};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{
    DerivedPayloadRange, SiftConnStamp, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
    SiftLookupDirtyView,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_f2_derived::lookup::{SIFT_LOOKUP_IMPACT_FULL, SIFT_LOOKUP_IMPACT_UNUSED};
use sift_f2_derived::record::{SIFT_DERIVED_PART_ID, apply_conn_stamp_cert, is_synthetic_gen};
use sift_f2_part::lookup::cache::{PlanPayloadCache, PlanPayloadEntry};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;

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
#[derive(Debug, Default)]
pub struct LookupPlan {
    route: Option<LookupRoutes>,
    budget: *const PlanBudget,
    cert_dirty: *const SiftLookupDirtyView,
    cert_fk: c_int,
    pub cert_all_clean: bool,
    cert_route_exact: bool,
    cert_any_moved: bool,
}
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
fn apply_lookup_cert(
    ledger: &SiftDerivedLedger,
    record: &SiftDerivedRecord,
    es: &mut SiftConnStamp,
    ls: &mut SiftConnStamp,
) {
    let mut apply_pair = |stamps: &[SiftConnStamp; 2], full: bool| {
        apply_one_cert(&stamps[0], es, full);
        apply_one_cert(&stamps[1], ls, full);
    };
    if ledger.lookup_certified {
        apply_pair(&ledger.certified_lookup, ledger.header.synced_base_manifest_version != 0);
    }
    if record.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS) != 0 {
        apply_pair(&record.lookup_stamp, !ledger.lookup_certified);
    }
}
fn verify_first_payload_identity(
    index: &sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    view: LookupView<'_>,
    budget: Option<&PlanBudget>,
) -> bool {
    // SAFETY: `index` is open and `view` is a live lookup view.
    unsafe {
        for i in 0..ledger.len() {
            let r = pg_global::result_out(SiftDerivedRecord::default(), |r| {
                *r = ledger.record(i)?;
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
                let vh = view.header();
                (crate::host::bindings().preagg.sift_derived_list_matches_view)(dlp, view.handle.as_ptr())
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
    pub lctx: &'a mut LookupPlan,
    pub index: &'a sift_abi::HostRel,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub ledger: &'a SiftDerivedLedger,
    pub view: LookupView<'a>,
    pub verdict: *mut c_void,
    pub cx: &'a sift_abi::HostMemCtx,
    pub budget: Option<&'a PlanBudget>,
}
pub unsafe fn sift_lookup_plan_ctx_init(
    SiftLookupPlanCtxInitArgs { lctx, index, spec, ledger, view, verdict, cx, budget }: SiftLookupPlanCtxInitArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        *lctx = Default::default();
        lctx.budget = budget.map_or(ptr::null(), ptr::from_ref);
        if view.snapshot().is_none() {
            return Ok(());
        }
        if !ledger.lookup_certified {
            lctx.route = LookupRoutes::open(index, ledger, view, cx)?;
            return Ok(());
        }
        let synth = view.stamped(index, &ledger.certified_lookup);
        if !verdict.is_null()
            && (crate::host::bindings().preagg.sift_derived_list_stamps_current)(
                verdict.cast(),
                &synth,
                view.snapshot().as_ptr(),
            )
            && verify_first_payload_identity(index, ledger, view, budget)
        {
            lctx.cert_all_clean = true;
            return Ok(());
        }
        lctx.route = LookupRoutes::open(index, ledger, view, cx)?;
        if !spec.is_null() {
            let mut fk: c_int = -1;
            let dirty_ptr = (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.cast(),
                view.handle.as_ptr(),
                &synth.hdr,
                &mut fk,
                cx.as_ptr(),
            );
            if let Some(dirty) = dirty_ptr.as_ref() {
                lctx.cert_dirty = dirty_ptr;
                lctx.cert_fk = fk;
                lctx.cert_any_moved = !dirty.entity_unchanged || !dirty.lookup_unchanged;
                if let Some(route) = &lctx.route {
                    lctx.cert_route_exact = route.affected(dirty)?;
                }
            }
        }
        Ok(())
    }
}

fn base_part_pruned(
    base: &crate::host::CDerivedBase,
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    source: &SiftDerivedSourcePart,
    ledger: &SiftDerivedLedger,
    view: LookupView<'_>,
    lctx: &LookupPlan,
    budget: Option<&PlanBudget>,
    any_journal_moved: &mut bool,
) -> bool {
    *any_journal_moved = false;
    unsafe {
        if !ledger.lookup_certified || view.snapshot().is_none() || view.cache_failed() {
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
            let mut hdr = view.header();
            hdr.entity_stamp = ledger.certified_lookup[0];
            hdr.lookup_stamp = ledger.certified_lookup[1];
            (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.as_ptr(),
                view.handle.as_ptr(),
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
                        ptr::from_ref(base).cast(),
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

fn route_range_pruned(
    index: &sift_abi::HostRel,
    lctx: &LookupPlan,
    ledger: &SiftDerivedLedger,
    rec: &SiftDerivedRecord,
    range: &DerivedPayloadRange,
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    view: LookupView<'_>,
    verdict: Option<PgRef<'_, crate::host::SiftJournalVerdict>>,
    stamps_matched: &mut bool,
) -> bool {
    *stamps_matched = false;
    unsafe {
        let Some(route) = &lctx.route else { return false };
        if ledger.lookup_certified {
            return lctx.cert_route_exact
                && lctx.cert_dirty.as_ref().is_some_and(|dirty| route.clean(dirty, range.payload_id));
        }
        if (rec.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0 {
            let synth = view.stamped(index, &rec.lookup_stamp);
            if let Some(verdict) = verdict
                && (crate::host::bindings().preagg.sift_derived_list_stamps_current)(
                    verdict.as_ptr(),
                    &synth,
                    view.snapshot().as_ptr(),
                )
            {
                *stamps_matched = true;
                return true;
            }
            let dirty = (crate::host::bindings().preagg.sift_host_lookup_spec_dirty_view)(
                spec.as_ptr(),
                view.handle.as_ptr(),
                &synth.hdr,
                ptr::null_mut(),
                (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            );
            if let Some(dirty) = dirty.as_ref() {
                let exact = pg_global::result_out(false, |out| {
                    *out = route.affected(dirty)?;
                    Ok(())
                });
                return exact && route.clean(dirty, range.payload_id);
            }
        }
    }
    false
}
pub fn sift_lookup_route_record_pruned(
    index: &sift_abi::HostRel,
    lctx: &LookupPlan,
    ledger: &SiftDerivedLedger,
    rec: &SiftDerivedRecord,
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    view: LookupView<'_>,
    stamps_matched: &mut bool,
) -> bool {
    *stamps_matched = false;
    let range = rec.payload_range();
    // SAFETY: `ledger.verdict` is null or a live `SiftJournalVerdict`.
    let verdict = unsafe { PgRef::from_raw(ledger.verdict.cast()) };
    route_range_pruned(index, lctx, ledger, rec, &range, spec, view, verdict, stamps_matched)
}
#[derive(Debug)]
pub struct SiftLookupPlanPartArgs<'a> {
    pub index: &'a sift_abi::HostRel,
    pub base: &'a crate::host::CDerivedBase,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub source: &'a SiftDerivedSourcePart,
    pub ledger: &'a SiftDerivedLedger,
    pub view: LookupView<'a>,
    pub verdict: *mut c_void,
    pub lctx: &'a LookupPlan,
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
        let spec = PgRef::from_raw(spec);
        let verdict = PgRef::from_raw(verdict.cast::<crate::host::SiftJournalVerdict>());
        let pgen = source.part.part_gen;
        let ng_total = source.part.ngranules.max(1);
        let cert_clean = lctx.cert_all_clean;
        let exact_route = lctx.cert_route_exact;
        let budget = lctx.budget.as_ref();
        if let Some(damage) = &mut damage {
            *damage.impact = CLookupPartImpact { ngranules: ng_total, ..CLookupPartImpact::default() };
        }
        if view.snapshot().is_none() {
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
            any_moved = lctx.cert_any_moved;
            if !exact_route {
                pruned = base_part_pruned(base, spec, source, ledger, view, lctx, budget, &mut any_moved);
            }
        }
        let mut covered = 0u32;
        let mut plan_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut payload_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut pcache: Option<core::ptr::NonNull<PlanPayloadCache>> = None;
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
            if route_range_pruned(index, lctx, ledger, rec_ref, &range, spec, view, verdict, &mut stamps_matched) {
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
            let pc_ref = match pcache {
                Some(pc) => &mut *pc.as_ptr(),
                None => {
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
                    let pc = sift_pg_base::pg::mcxt::pg_own_box(plan_cx, PlanPayloadCache::new())?.0;
                    pcache = core::ptr::NonNull::new(pc);
                    &mut *pc
                }
            };
            if let Some(entry) = pc_ref.get(&range.payload_id) {
                let mut es = bytes_to_stamp(&entry.base.0);
                let mut ls = bytes_to_stamp(&entry.base.1);
                apply_lookup_cert(ledger, rec_ref, &mut es, &mut ls);
                let stamps = (stamp_to_bytes(&es), stamp_to_bytes(&ls));
                if let Some(check_len) = entry.clean_len(stamps, range.physical_start, range.len) {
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
            let part = part_open_desc(index, &rec_ref.part, SIFT_DERIVED_PART_ID);
            let dlp = (crate::host::bindings().preagg.sift_derived_list_open_plan)(index.as_ptr(), part);
            charge(budget, BLCKSZ as u64);
            let Some(list) = dlp.as_mut() else {
                (crate::host::bindings().preagg.sift_host_derived_corrupt)(
                    index.as_ptr(),
                    c"A lookup preaggregate part has no list header.".as_ptr(),
                );
            };
            let entry = pc_ref.entry(range.payload_id).or_insert_with(|| {
                let view_ok =
                    (crate::host::bindings().preagg.sift_derived_list_matches_view)(list, view.handle.as_ptr());
                PlanPayloadEntry::new((*part).hdr().ngranules, view_ok, hdr_stamp_bytes(&list.hdr))
            });
            {
                let dh = &mut list.hdr;
                let mut es = dh.entity_stamp;
                let mut ls = dh.lookup_stamp;
                apply_lookup_cert(ledger, rec_ref, &mut es, &mut ls);
                dh.entity_stamp = es;
                dh.lookup_stamp = ls;
            }
            let whole = covered..covered + span;
            if !entry.view_ok {
                all_stamps_current = false;
                damage.mark(whole, SIFT_LOOKUP_IMPACT_FULL);
            } else if verdict.is_none()
                || !(crate::host::bindings().preagg.sift_derived_list_stamps_current)(
                    verdict.as_ptr(),
                    list,
                    view.snapshot().as_ptr(),
                )
            {
                let cache =
                    (crate::host::bindings().preagg.sift_host_lookup_spec_cache)(spec.as_ptr(), view.handle.as_ptr());
                all_stamps_current = false;
                if cache.is_null() {
                    damage.mark(whole, SIFT_LOOKUP_IMPACT_FULL);
                } else {
                    plan_payload_range(entry, list, &range, span, &*cache, budget, note_stats, damage);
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
