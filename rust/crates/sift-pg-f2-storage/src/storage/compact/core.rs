use crate::f2::storage::abi::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_TTL_EXPIRED, SIFT_TTL_PARTIAL, SiftColDeltaAnchor, SiftPartDesc,
    SiftPartitionEntry,
};
use crate::f2::storage::compact::runner::f2cv_op;
use crate::f2::storage::meta::ttl::{sift_ttl_classify, sift_ttl_plan};
use core::cmp::Reverse;
use core::ffi::c_int;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_f2_compact::drop::drop_cutoff_units;
use sift_f2_compact::tiered::{
    SIFT_COMPACT_FANOUT, SIFT_COMPACT_L0_BYTES, SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX, SIFT_COMPACT_L0_SHARE,
    SIFT_COMPACT_L1_MAX, SIFT_COMPACT_SMALL_MIN, dead_due,
};
use sift_f2_fsm::FsmStats;
use sift_f2_manifest::wire::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_HOT_ACTIVE, SIFT_PARTENTRY_L1_HIGH_MASK, SIFT_PARTENTRY_L1_SUMMARY,
    SIFT_PARTENTRY_SMALL_L1_MASK, SIFT_PARTENTRY_SMALL_L1_SHIFT,
};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;
/// C-ABI mirror of `SiftDropResult` in `src/col/f2/ffi.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDropResult {
    pub parts_dropped: i32,
    pub rows_dropped: i64,
    pub bytes_reclaimed: i64,
    pub parts_partial: i32,
    pub parts_unsettled: i32,
}
sift_pg_base::from_zeros!(SiftDropResult);
const _: () = assert!(core::mem::size_of::<SiftDropResult>() == 32);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTtlPlan {
    pub drop_gens: *mut u64,
    pub ndrop: c_int,
    pub mark_gens: *mut u64,
    pub nmark: c_int,
    pub unmark_gens: *mut u64,
    pub nunmark: c_int,
    pub npartial: c_int,
    pub nkeep: c_int,
}
const _: () = assert!(core::mem::size_of::<SiftTtlPlan>() == 56);
pub fn sift_drop_cutoff_units(clock_us: i64, unit: i64) -> i64 {
    let _ = core::mem::size_of::<FsmStats>();
    drop_cutoff_units(clock_us, unit)
}
pub unsafe fn sift_drop_partition_skippable(
    e: *const SiftPartitionEntry,
    has_col_delta: bool,
    slot: c_int,
    cutoff: i64,
) -> bool {
    let Some(er) = (unsafe { e.as_ref() }) else {
        return false;
    };
    let s = slot as usize;
    s < er.time_min.len() && !has_col_delta && er.time_min[s] >= cutoff
}
pub unsafe fn sift_drop_time_dirty(anchor: *const SiftColDeltaAnchor, slot: c_int) -> bool {
    let Some(ar) = (unsafe { anchor.as_ref() }) else {
        return false;
    };
    let mask = if slot == 0 { SIFT_CDLA_DIRTY_TIME0 } else { SIFT_CDLA_DIRTY_TIME1 };
    (ar.flags & mask) != 0
}
pub(crate) unsafe fn sift_drop_plan(
    parts: *const SiftPartDesc,
    np: c_int,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
    time_dirty: bool,
    tally: &mut SiftDropResult,
) -> *mut SiftTtlPlan {
    unsafe {
        let plan = sift_ttl_plan(parts.cast(), np, slot, if time_dirty { i64::MIN } else { cutoff }, horizon)
            .cast::<SiftTtlPlan>();
        if plan.is_null() || np <= 0 || parts.is_null() {
            return plan;
        }
        let (plan_r, tally_r, parts_s) =
            (&*plan, &mut *tally, sift_pg_base::guard::opt_slice(parts, np.max(0) as usize));
        let drop_gens = if plan_r.ndrop > 0 && !plan_r.drop_gens.is_null() {
            sift_pg_base::guard::opt_slice(plan_r.drop_gens, plan_r.ndrop.max(0) as usize)
        } else {
            &[]
        };
        let mut next = 0usize;
        for d in parts_s {
            let v = sift_ttl_classify((d as *const SiftPartDesc).cast(), slot, cutoff);
            tally_r.parts_partial += i32::from(v == SIFT_TTL_PARTIAL);
            if next < drop_gens.len() && drop_gens[next] == d.part_gen {
                next += 1;
                tally_r.parts_dropped += 1;
                tally_r.rows_dropped += (d.nrows - d.ndead) as i64;
                tally_r.bytes_reclaimed += d.nbytes as i64;
            } else {
                tally_r.parts_unsettled += i32::from(v == SIFT_TTL_EXPIRED);
            }
        }
        plan
    }
}
pub use sift_f2_compact::compact_core_wire_types::{SiftCompactCut, SiftCompactL0Pressure};
/// C-ABI mirror of `SiftCompactGroup` in `src/col/f2/f2.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCompactGroup {
    pub gens: *mut u64,
    pub nbytes: u64,
    pub n: c_int,
    pub join: bool,
    pub drain_l1: bool,
}
const _: () = assert!(core::mem::size_of::<SiftCompactGroup>() == 24);
#[inline]
fn eff_limit(limit: unsafe extern "C" fn() -> i64, fallback: u64) -> u64 {
    let v = unsafe { limit() };
    if v >= 0 { v as u64 } else { fallback }
}
#[inline]
const fn part_is_cold(p: &SiftPartDesc) -> bool {
    ((p.flags as u32) & SIFT_PART_FLAG_TIME_COLD) != 0
}
#[inline]
const fn plannable(p: &SiftPartDesc, level: u8, cold: bool) -> bool {
    p.level == level && (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0 && part_is_cold(p) == cold
}
pub fn sift_compact_l1_threshold() -> u32 {
    let fanout = eff_limit(f2cv_op::sift_f2c_fanout, SIFT_COMPACT_FANOUT as u64) as u32;
    let l1_max = eff_limit(f2cv_op::sift_f2c_l1_max, SIFT_COMPACT_L1_MAX as u64) as u32;
    fanout.min(l1_max)
}
pub fn sift_compact_l1_due(count: u32) -> bool {
    count >= sift_compact_l1_threshold()
}
pub unsafe fn sift_compact_dead_l0(part: *const SiftPartDesc, scale: f64) -> bool {
    let Some(p) = (unsafe { part.as_ref() }) else {
        return false;
    };
    plannable(p, 0, part_is_cold(p)) && dead_due(p.ndead, p.nrows, scale)
}
pub unsafe fn sift_compact_group_l0(
    parts: *const SiftPartDesc,
    nparts: c_int,
    group: *const SiftCompactGroup,
    dead_only: bool,
    scale: f64,
) -> bool {
    unsafe {
        let Some(gr) = group.as_ref() else {
            return false;
        };
        if gr.join {
            return false;
        }
        let gn = gr.n.max(0) as usize;
        let pn = nparts.max(0) as usize;
        if gn == 0 || pn == 0 || gr.gens.is_null() || parts.is_null() {
            return true;
        }
        let (gens, parts_s) = (sift_pg_base::guard::opt_slice(gr.gens, gn), sift_pg_base::guard::opt_slice(parts, pn));
        for &g in gens {
            for p in parts_s {
                if p.part_gen == g
                    && (p.level != 0
                        || (dead_only && !(plannable(p, 0, part_is_cold(p)) && dead_due(p.ndead, p.nrows, scale))))
                {
                    return false;
                }
            }
        }
        true
    }
}
pub unsafe fn sift_compact_drains_l0(
    parts: *const SiftPartDesc,
    nparts: c_int,
    group: *const SiftCompactGroup,
    l0_count: c_int,
    keep_dead: bool,
    scale: f64,
) -> bool {
    let dead_only = l0_count < (SIFT_COMPACT_L0_FANOUT as i32);
    if dead_only && (l0_count != 1 || keep_dead) {
        return false;
    }
    unsafe { sift_compact_group_l0(parts, nparts, group, dead_only, scale) }
}
pub fn sift_compact_l0_due(count: c_int, bytes: u64, settled: u64, crowded: bool, threshold: c_int) -> bool {
    if threshold > 0 && count >= threshold {
        return true;
    }
    let l0_max = eff_limit(f2cv_op::sift_f2c_l0_max, SIFT_COMPACT_L0_MAX as u64) as i32;
    let l0_fanout = eff_limit(f2cv_op::sift_f2c_l0_fanout, SIFT_COMPACT_L0_FANOUT as u64) as i32;
    count >= l0_max
        || bytes >= SIFT_COMPACT_L0_BYTES
        || (threshold <= 0 && count >= l0_fanout && bytes.saturating_mul(SIFT_COMPACT_L0_SHARE) >= settled)
        || (crowded && count >= 2)
}
pub unsafe fn sift_compact_light_maybe(
    e: *const SiftPartitionEntry,
    cut: *const SiftCompactCut,
    keep_dead: bool,
) -> bool {
    unsafe {
        let (Some(er), Some(cr)) = (e.as_ref(), cut.as_ref()) else {
            return false;
        };
        let summarized = (er.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0;
        let l1 = if summarized {
            (er.flags & SIFT_PARTENTRY_L1_HIGH_MASK) | u32::from(er.l1_count_low)
        } else {
            er.nparts.saturating_sub(u32::from(er.l0_count))
        };
        let small =
            if summarized { (er.flags & SIFT_PARTENTRY_SMALL_L1_MASK) >> SIFT_PARTENTRY_SMALL_L1_SHIFT } else { l1 };
        if er.l0_count == 0 && l1 == 0 {
            return false;
        }
        (er.l0_count > 0 && sift_compact_l0_due(c_int::from(er.l0_count), er.total_bytes, 0, true, 0))
            || sift_compact_l1_due(l1)
            || small >= (SIFT_COMPACT_SMALL_MIN as u32)
            || (!keep_dead && er.total_dead > 0)
            || (er.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
            || (cr.tier && cr.at != i64::MIN && (er.flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0)
            || (l1 > 0 && cr.epoch_kind != 0)
    }
}
pub(crate) fn sift_compact_l0_crowded_count(l0: u64, n: u32) -> bool {
    let l0_max = eff_limit(f2cv_op::sift_f2c_l0_max, SIFT_COMPACT_L0_MAX as u64);
    l0 >= (2u64 * u64::from(n)).max(l0_max)
}
pub unsafe fn sift_compact_l0_pressure(entries: *const SiftPartitionEntry, n: c_int) -> SiftCompactL0Pressure {
    let cnt = n.max(0) as usize;
    let mut p = SiftCompactL0Pressure { npartitions: cnt as u32, ..SiftCompactL0Pressure::default() };
    let part_thresh = eff_limit(f2cv_op::sift_f2c_l0_fanout, SIFT_COMPACT_L0_FANOUT as u64) as u32;
    let slice_e =
        if cnt == 0 || entries.is_null() { &[][..] } else { unsafe { sift_pg_base::guard::opt_slice(entries, cnt) } };
    let mut best: Option<&SiftPartitionEntry> = None;
    for e in slice_e {
        let l0 = u32::from(e.l0_count);
        p.total_l0 += u64::from(l0);
        p.max_part_l0 = p.max_part_l0.max(l0);
        if l0 >= 2 {
            p.partitions_with_pair += 1;
            let key = (e.l0_count, Reverse(e.total_bytes), e.nparts);
            if best.is_none_or(|b| key > (b.l0_count, Reverse(b.total_bytes), b.nparts)) {
                best = Some(e);
            }
        }
    }
    p.partition_pressured = p.max_part_l0 >= part_thresh;
    p.aggregate_crowded = sift_compact_l0_crowded_count(p.total_l0, p.npartitions);
    p.target_part_id = if p.aggregate_crowded { best.map_or(0, |b| b.part_id) } else { 0 };
    p
}
pub(crate) unsafe fn sift_compact_pressure_target(entries: *const SiftPartitionEntry, n: c_int) -> u64 {
    unsafe { sift_compact_l0_pressure(entries, n) }.target_part_id
}
