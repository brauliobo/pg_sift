use crate::guard::opt_slice_mut;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedResumeCursor};
use core::ffi::c_int;
use sift_f2_derived::ledger_ops::compare_ledger_records;
use sift_f2_derived::parallel::{PartPlanFlags, ScanPart, SiftDerivedRefreshScan, part_disp};
use sift_f2_wire::caps::SiftDerivedLinkMode;
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor as WireResume;
const fn plan_flags(p: &SiftDerivedPartPlan) -> PartPlanFlags {
    PartPlanFlags {
        reuse: p.reuse,
        unsettled_carry: p.unsettled_carry,
        has_old: p.has_old,
        covered: p.covered,
        has_lineage: p.has_lineage,
        before_cursor: p.before_cursor,
        after_target: p.after_target,
        budget_deferred: p.budget_deferred,
    }
}
pub(crate) unsafe fn sift_derived_part_disp(
    pp: &SiftDerivedPartPlan,
    budget_defer: bool,
    defer_reasons: *mut u16,
) -> c_int {
    unsafe {
        let (disp, reason) = part_disp(plan_flags(pp), budget_defer);
        if let Some(out) = defer_reasons.as_mut() {
            *out |= reason;
        }
        disp as i32
    }
}
pub(crate) unsafe fn sift_derived_par_scan_part(
    scan: &mut SiftDerivedRefreshScan,
    pp: *const SiftDerivedPartPlan,
    disp: *mut u8,
    defer_reasons: &mut u16,
) -> c_int {
    let (scan, pp, disp, reasons) = unsafe { (&mut *scan, &*pp, &mut *disp, &mut *defer_reasons) };
    let part = ScanPart {
        flags: plan_flags(pp),
        part_gen: pp.source.part.part_gen,
        patched: pp.source.patched,
        admit_bytes: pp.candidate_bytes + pp.est_rewrite_bytes,
    };
    let (found, action) = scan.step(part, reasons);
    *disp = found as u8;
    action as i32
}
pub(crate) unsafe fn sift_derived_par_outcome(
    scan: &SiftDerivedRefreshScan,
    lineage: &SiftDerivedResumeCursor,
    lineage_left: bool,
    target_gen: u64,
    next: *mut SiftDerivedResumeCursor,
) -> bool {
    let (scan, at) = (&*scan, *lineage);
    let lineage = WireResume { src_gen: at.src_gen, granule: at.granule, flags: at.flags };
    let (more, cursor) = scan.outcome(lineage, lineage_left, target_gen);
    if let Some(c) = cursor {
        unsafe { *next = SiftDerivedResumeCursor { src_gen: c.src_gen, granule: c.granule, flags: c.flags } };
    }
    more
}
pub(crate) unsafe fn sift_derived_order_ledger(l: &mut SiftDerivedLedger) {
    unsafe {
        let records = opt_slice_mut(l.records, l.n.max(0) as usize);
        let mode = l.header.link_mode;
        let is_sorted = records.windows(2).all(|w| {
            compare_ledger_records(
                mode,
                w[0].link.src_gen,
                w[0].link.derived_gen,
                w[0].granule,
                w[1].link.src_gen,
                w[1].link.derived_gen,
                w[1].granule,
            ) <= 0
        });
        if !is_sorted {
            sift_host::sort::sort_unstable_by(&mut records[..], &mut |a, b| {
                compare_ledger_records(
                    mode,
                    a.link.src_gen,
                    a.link.derived_gen,
                    a.granule,
                    b.link.src_gen,
                    b.link.derived_gen,
                    b.granule,
                )
                .cmp(&0)
            });
        }
        if mode != SiftDerivedLinkMode::GranuleLinks as u8
            && records.windows(2).any(|w| w[0].link.src_gen == w[1].link.src_gen)
        {
            l.header.link_mode = SiftDerivedLinkMode::MultiGen as u8;
        }
    }
}
