//! C-ABI FFI exports backed by `sift-f2-compact`, `sift-f2-manifest`, and `sift-f2-fsm`,
//! replacing:
//! - `src/col/f2/drop/plan.c`
//! - `src/col/f2/compact/hybrid_class.c`
//! - `src/col/f2/compact/merge.c`
//! - `src/col/f2/compact/plan_due.c`
//! - `src/col/f2/compact/tiered.c`

use crate::f2_storage::ttl::sift_ttl_classify;
use crate::f2_storage::ttl::sift_ttl_plan;
use core::cmp::Reverse;
use core::ffi::c_int;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_PART_EXT_REMOTE;

use sift_f2_compact::drop::drop_cutoff_units;
use sift_f2_compact::hybrid::{HybClassItem, hyb_class_close};
use sift_f2_compact::tiered::{
    SIFT_COMPACT_FANOUT, SIFT_COMPACT_L0_BYTES, SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX,
    SIFT_COMPACT_L0_SHARE, SIFT_COMPACT_L1_MAX, SIFT_COMPACT_SMALL_MIN, dead_due,
};
use sift_f2_fsm::FsmStats;
use sift_f2_manifest::wire::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_HOT_ACTIVE, SIFT_PARTENTRY_L1_HIGH_MASK,
    SIFT_PARTENTRY_L1_SUMMARY, SIFT_PARTENTRY_SMALL_L1_MASK, SIFT_PARTENTRY_SMALL_L1_SHIFT,
};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;

const SIFT_CDLA_DIRTY_TIME0: u16 = 1 << 0;
const SIFT_CDLA_DIRTY_TIME1: u16 = 1 << 1;

use super::{
    SIFT_BOUND_BYTES, SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry, host_alloc_bytes,
};

const SIFT_TTL_PARTIAL: u32 = 1;
const SIFT_TTL_EXPIRED: u32 = 2;

use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_compact_limit_eff;

// ============================================================================
// 1. drop/plan.c (`sift_drop_*`)
// ============================================================================

/// C-ABI mirror of `SiftDropResult` in `src/col/f2/drop/parts.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDropResult {
    pub parts_dropped: i32,
    pub rows_dropped: i64,
    pub bytes_reclaimed: i64,
    pub parts_partial: i32,
    pub parts_unsettled: i32,
}

const _: () = assert!(core::mem::size_of::<SiftDropResult>() == 32);

/// C-ABI mirror of `SiftTtlPlan` in `src/col/f2/ttl.h` (56 bytes).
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_drop_cutoff_units(clock_us: i64, unit: i64) -> i64 {
    let _ = core::mem::size_of::<FsmStats>();
    drop_cutoff_units(clock_us, unit)
}

/// # Safety
/// `e` must point to a valid `SiftPartitionEntry`; `slot` must be `0` or `1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_partition_skippable(
    e: *const SiftPartitionEntry,
    has_col_delta: bool,
    slot: c_int,
    cutoff: i64,
) -> bool {
    // SAFETY: caller passes a valid `SiftPartitionEntry`.
    let Some(er) = (unsafe { e.as_ref() }) else {
        return false;
    };
    let s = slot as usize;
    s < er.time_min.len() && !has_col_delta && er.time_min[s] >= cutoff
}

/// # Safety
/// `anchor` must point to a valid `SiftColDeltaAnchor`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_time_dirty(
    anchor: *const SiftColDeltaAnchor,
    slot: c_int,
) -> bool {
    // SAFETY: caller passes a valid `SiftColDeltaAnchor`.
    let Some(ar) = (unsafe { anchor.as_ref() }) else {
        return false;
    };
    let mask = if slot == 0 {
        SIFT_CDLA_DIRTY_TIME0
    } else {
        SIFT_CDLA_DIRTY_TIME1
    };
    (ar.flags & mask) != 0
}

/// # Safety
/// `parts` must hold `np` readable `SiftPartDesc` entries; `tally` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_plan(
    parts: *const SiftPartDesc,
    np: c_int,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
    time_dirty: bool,
    tally: *mut SiftDropResult,
) -> *mut SiftTtlPlan {
    // SAFETY: `sift_ttl_plan` is a pure descriptor planner in `col/f2/ttl.c`.
    let plan = unsafe {
        sift_ttl_plan(
            parts.cast(),
            np,
            slot,
            if time_dirty { i64::MIN } else { cutoff },
            horizon,
        )
        .cast::<SiftTtlPlan>()
    };
    if plan.is_null() || tally.is_null() || np <= 0 || parts.is_null() {
        return plan;
    }
    // SAFETY: `plan`, `tally`, and `parts[..np]` are valid.
    let (plan_r, tally_r, parts_s) = unsafe {
        (
            &*plan,
            &mut *tally,
            slice::from_raw_parts(parts, np as usize),
        )
    };
    let drop_gens = if plan_r.ndrop > 0 && !plan_r.drop_gens.is_null() {
        // SAFETY: `plan_r.drop_gens` holds `plan_r.ndrop` entries.
        unsafe { slice::from_raw_parts(plan_r.drop_gens, plan_r.ndrop as usize) }
    } else {
        &[]
    };
    let mut next = 0usize;
    for d in parts_s {
        // SAFETY: `sift_ttl_classify` is pure over `d`.
        let v =
            unsafe { sift_ttl_classify((d as *const SiftPartDesc).cast(), slot, cutoff) } as u32;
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

// ============================================================================
// 2. compact/hybrid_class.c (`sift_hyb_class_close`)
// ============================================================================

/// C-ABI mirror of `SiftHybClassItem` in `src/col/f2/compact/hybrid.h` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHybClassItem {
    pub p: u16,
    pub g: u32,
    pub rewrite: bool,
    pub epoch_ok: bool,
    pub small: bool,
    pub has_lineage: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub epoch_id: i64,
    pub col_diff_bloom: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(core::mem::size_of::<SiftHybClassItem>() == 120);
const _: () = assert!(core::mem::offset_of!(SiftHybClassItem, epoch_id) == 24);
const _: () = assert!(core::mem::offset_of!(SiftHybClassItem, lo) == 40);
const _: () = assert!(core::mem::offset_of!(SiftHybClassItem, hi) == 80);

/// # Safety
/// `items` must hold `n` valid `SiftHybClassItem` entries when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hyb_class_close(items: *mut SiftHybClassItem, n: u32, kb: u8) {
    let n = n as usize;
    if n == 0 || items.is_null() {
        return;
    }
    let kb_len = usize::from(kb).min(SIFT_BOUND_BYTES);
    // SAFETY: caller guarantees `items` holds `n` mutable entries.
    let c_items = unsafe { slice::from_raw_parts_mut(items, n) };
    let mut r_items: Vec<HybClassItem> = c_items
        .iter()
        .map(|it| HybClassItem {
            part_idx: it.p,
            granule: it.g,
            rewrite: it.rewrite,
            epoch_ok: it.epoch_ok,
            small: it.small,
            live_rows: 0,
            src_nrows: 0,
            rows_in_epoch: false,
            epoch_id: it.epoch_id,
            src_col_digests: None,
            lo: it.lo,
            hi: it.hi,
        })
        .collect();
    hyb_class_close(&mut r_items, kb_len);
    for (c_it, r_it) in c_items.iter_mut().zip(r_items.iter()) {
        c_it.rewrite = r_it.rewrite;
    }
}

// ============================================================================
// 3. compact/merge.c (`sift_compact_merge_*`, `sift_compact_key_order`)
// ============================================================================

/// C-ABI mirror of `SiftCompactMerge` in `src/col/f2/compact/merge.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCompactMerge {
    pub n: c_int,
    pub bound: *mut [u8; SIFT_BOUND_BYTES],
    pub done: *mut bool,
    pub sequential: bool,
}

const _: () = assert!(core::mem::size_of::<SiftCompactMerge>() == 32);

/// Minimal prefix of `SiftRowBuf` exposing `n` (offset 16) and `keys` (offset 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowBufKeysView {
    pub _pad0: [u8; 16],
    pub n: c_int,
    pub _pad1: [u8; 36],
    pub keys: *const [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(core::mem::offset_of!(SiftRowBufKeysView, n) == 16);
const _: () = assert!(core::mem::offset_of!(SiftRowBufKeysView, keys) == 56);

/// # Safety
/// `at` must hold `n` valid pointers to `SiftPartDesc` when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_begin(
    at: *const *const SiftPartDesc,
    n: c_int,
    sequential: bool,
) -> *mut SiftCompactMerge {
    let cnt = n.max(0) as usize;
    let alloc_n = cnt.max(1);
    // SAFETY: host allocations match C `palloc`/`palloc0`.
    let m = unsafe { host_alloc_bytes(core::mem::size_of::<SiftCompactMerge>(), false) }
        .cast::<SiftCompactMerge>();
    // SAFETY: host allocation for `bound`.
    let bound = unsafe { host_alloc_bytes(alloc_n * SIFT_BOUND_BYTES, false) }
        .cast::<[u8; SIFT_BOUND_BYTES]>();
    // SAFETY: host zeroed allocation for `done`.
    let done = unsafe { host_alloc_bytes(alloc_n, true) }.cast::<bool>();
    if m.is_null() || bound.is_null() || done.is_null() {
        return ptr::null_mut();
    }
    if cnt > 0 && !at.is_null() {
        // SAFETY: `at` holds `cnt` valid pointers; `bound` holds `alloc_n >= cnt` entries.
        let at_s = unsafe { slice::from_raw_parts(at, cnt) };
        // SAFETY: `bound` is valid for `cnt` writable entries.
        let bound_s = unsafe { slice::from_raw_parts_mut(bound, cnt) };
        for i in 0..cnt {
            // SAFETY: caller guarantees `at[i]` points to a valid `SiftPartDesc`.
            bound_s[i] = unsafe { (*at_s[i]).key_lo };
        }
    }
    // SAFETY: `m` was just allocated.
    unsafe {
        *m = SiftCompactMerge {
            n,
            bound,
            done,
            sequential,
        };
    }
    m
}

/// # Safety
/// `m` must point to a valid `SiftCompactMerge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_next(m: *const SiftCompactMerge) -> c_int {
    // SAFETY: caller passes a valid `SiftCompactMerge`.
    let Some(mr) = (unsafe { m.as_ref() }) else {
        return -1;
    };
    let cnt = mr.n.max(0) as usize;
    if cnt == 0 || mr.done.is_null() || mr.bound.is_null() {
        return -1;
    }
    // SAFETY: `done` and `bound` hold `cnt` elements.
    let done = unsafe { slice::from_raw_parts(mr.done, cnt) };
    // SAFETY: `bound` holds `cnt` elements.
    let bound = unsafe { slice::from_raw_parts(mr.bound, cnt) };
    let mut least: Option<usize> = None;
    for i in 0..cnt {
        if done[i] {
            continue;
        }
        if mr.sequential {
            return i as c_int;
        }
        if least.is_none_or(|l| bound[i] < bound[l]) {
            least = Some(i);
        }
    }
    least.map_or(-1, |l| l as c_int)
}

/// # Safety
/// `m` and `rb` must be valid; `0 <= i < m.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_read(
    m: *mut SiftCompactMerge,
    i: c_int,
    rb: *const SiftRowBufKeysView,
) {
    // SAFETY: caller passes valid pointers.
    let (Some(mr), Some(rbr)) = (unsafe { m.as_mut() }, unsafe { rb.as_ref() }) else {
        return;
    };
    if mr.sequential || i < 0 || i >= mr.n || rbr.n <= 0 || rbr.keys.is_null() || mr.bound.is_null()
    {
        return;
    }
    // SAFETY: `i < mr.n` and `rbr.keys` holds `rbr.n` keys.
    let b = unsafe { &mut *mr.bound.add(i as usize) };
    // SAFETY: `rbr.keys` holds `rbr.n` readable keys.
    let keys = unsafe { slice::from_raw_parts(rbr.keys, rbr.n as usize) };
    for k in keys {
        if *k > *b {
            *b = *k;
        }
    }
}

/// # Safety
/// `m` and `rb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_under(
    m: *const SiftCompactMerge,
    rb: *const SiftRowBufKeysView,
) -> bool {
    // SAFETY: `m` is valid.
    let next = unsafe { sift_compact_merge_next(m) };
    if next < 0 {
        return false;
    }
    // SAFETY: `m` and `rb` are valid.
    let (Some(mr), Some(rbr)) = (unsafe { m.as_ref() }, unsafe { rb.as_ref() }) else {
        return false;
    };
    if rbr.n <= 0 || rbr.keys.is_null() || mr.bound.is_null() {
        return false;
    }
    // SAFETY: `0 <= next < mr.n`.
    let b = unsafe { &*mr.bound.add(next as usize) };
    // SAFETY: `rbr.keys` holds `rbr.n` keys.
    let keys = unsafe { slice::from_raw_parts(rbr.keys, rbr.n as usize) };
    keys.iter().any(|k| *k > *b)
}

/// # Safety
/// `at` must hold `n` valid pointers to `SiftPartDesc` when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_key_order(
    at: *const *const SiftPartDesc,
    n: c_int,
) -> *mut c_int {
    let cnt = n.max(0) as usize;
    let alloc_n = cnt.max(1);
    // SAFETY: host allocation for caller-owned `pfree`-able order array.
    let out =
        unsafe { host_alloc_bytes(alloc_n * core::mem::size_of::<c_int>(), false) }.cast::<c_int>();
    if out.is_null() {
        return ptr::null_mut();
    }
    if cnt > 0 && !at.is_null() {
        // SAFETY: `at` holds `cnt` valid pointers; `out` holds `alloc_n >= cnt` ints.
        let at_s = unsafe { slice::from_raw_parts(at, cnt) };
        // SAFETY: `out` is valid for `cnt` writable ints.
        let ord = unsafe { slice::from_raw_parts_mut(out, cnt) };
        for (i, slot) in ord.iter_mut().enumerate() {
            *slot = i as c_int;
        }
        ord.sort_by(|&a, &b| {
            // SAFETY: `a` and `b` are valid indices in `0..cnt`.
            let (ka, kb) = unsafe { (&(*at_s[a as usize]).key_lo, &(*at_s[b as usize]).key_lo) };
            ka.cmp(kb).then_with(|| a.cmp(&b))
        });
    }
    out
}

// ============================================================================
// 4. compact/plan_due.c & compact/tiered.c (`sift_compact_*`)
// ============================================================================

/// C-ABI mirror of `SiftCompactCut` in `src/col/f2/compact/epoch.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCompactCut {
    pub slot: c_int,
    pub at: i64,
    pub tier: bool,
    pub epoch_kind: u32,
    pub epoch_mult: u32,
    pub time_unit: i64,
}

const _: () = assert!(core::mem::size_of::<SiftCompactCut>() == 40);

/// C-ABI mirror of `SiftCompactGroup` in `src/col/f2/compact/compact.h` (24 bytes).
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

/// C-ABI mirror of `SiftCompactL0Pressure` in `src/col/f2/compact/compact.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftCompactL0Pressure {
    pub total_l0: u64,
    pub npartitions: u32,
    pub max_part_l0: u32,
    pub partitions_with_pair: u32,
    pub target_part_id: u64,
    pub aggregate_crowded: bool,
    pub partition_pressured: bool,
}

const _: () = assert!(core::mem::size_of::<SiftCompactL0Pressure>() == 40);

#[inline]
fn eff_limit(which: c_int, fallback: u64) -> u64 {
    // SAFETY: `sift_compact_limit_eff` reads a static/const limit value and never longjmps.
    let v = unsafe { sift_compact_limit_eff(which) };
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

pub extern "C" fn sift_compact_l1_threshold() -> u32 {
    let fanout = eff_limit(0, SIFT_COMPACT_FANOUT as u64) as u32;
    let l1_max = eff_limit(3, SIFT_COMPACT_L1_MAX as u64) as u32;
    fanout.min(l1_max)
}

pub extern "C" fn sift_compact_l1_due(count: u32) -> bool {
    count >= sift_compact_l1_threshold()
}

/// # Safety
/// `part` must point to a valid `SiftPartDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_dead_l0(part: *const SiftPartDesc, scale: f64) -> bool {
    // SAFETY: caller passes a valid `SiftPartDesc`.
    let Some(p) = (unsafe { part.as_ref() }) else {
        return false;
    };
    plannable(p, 0, part_is_cold(p)) && dead_due(p.ndead, p.nrows, scale)
}

/// # Safety
/// `parts` must hold `nparts` valid descriptors; `group` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_group_l0(
    parts: *const SiftPartDesc,
    nparts: c_int,
    group: *const SiftCompactGroup,
    dead_only: bool,
    scale: f64,
) -> bool {
    // SAFETY: caller passes valid `group`.
    let Some(gr) = (unsafe { group.as_ref() }) else {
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
    // SAFETY: `gr.gens` holds `gn` elements and `parts` holds `pn` elements.
    let gens = unsafe { slice::from_raw_parts(gr.gens, gn) };
    // SAFETY: `parts` holds `pn` elements.
    let parts_s = unsafe { slice::from_raw_parts(parts, pn) };
    for &g in gens {
        for p in parts_s {
            if p.part_gen == g
                && (p.level != 0
                    || (dead_only
                        && !(plannable(p, 0, part_is_cold(p))
                            && dead_due(p.ndead, p.nrows, scale))))
            {
                return false;
            }
        }
    }
    true
}

/// # Safety
/// `parts` holds `nparts` valid descriptors; `group` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_drains_l0(
    parts: *const SiftPartDesc,
    nparts: c_int,
    group: *const SiftCompactGroup,
    l0_count: c_int,
    keep_dead: bool,
    scale: f64,
) -> bool {
    let dead_only = l0_count < (SIFT_COMPACT_L0_FANOUT as c_int);
    if dead_only && (l0_count != 1 || keep_dead) {
        return false;
    }
    // SAFETY: forwards validated pointers.
    unsafe { sift_compact_group_l0(parts, nparts, group, dead_only, scale) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_compact_l0_due(
    count: c_int,
    bytes: u64,
    settled: u64,
    crowded: bool,
    threshold: c_int,
) -> bool {
    if threshold > 0 && count >= threshold {
        return true;
    }
    let l0_max = eff_limit(2, SIFT_COMPACT_L0_MAX as u64) as c_int;
    let l0_fanout = eff_limit(1, SIFT_COMPACT_L0_FANOUT as u64) as c_int;
    count >= l0_max
        || bytes >= SIFT_COMPACT_L0_BYTES
        || (threshold <= 0
            && count >= l0_fanout
            && bytes.saturating_mul(SIFT_COMPACT_L0_SHARE) >= settled)
        || (crowded && count >= 2)
}

/// # Safety
/// `e` and `cut` must point to valid structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_light_maybe(
    e: *const SiftPartitionEntry,
    cut: *const SiftCompactCut,
    keep_dead: bool,
) -> bool {
    // SAFETY: caller passes valid `e` and `cut`.
    let (Some(er), Some(cr)) = (unsafe { e.as_ref() }, unsafe { cut.as_ref() }) else {
        return false;
    };
    let summarized = (er.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0;
    let l1 = if summarized {
        (er.flags & SIFT_PARTENTRY_L1_HIGH_MASK) | u32::from(er.l1_count_low)
    } else {
        er.nparts.saturating_sub(u32::from(er.l0_count))
    };
    let small = if summarized {
        (er.flags & SIFT_PARTENTRY_SMALL_L1_MASK) >> SIFT_PARTENTRY_SMALL_L1_SHIFT
    } else {
        l1
    };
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_compact_l0_crowded_count(l0: u64, n: u32) -> bool {
    let l0_max = eff_limit(2, SIFT_COMPACT_L0_MAX as u64);
    l0 >= (2u64 * u64::from(n)).max(l0_max)
}

/// # Safety
/// `entries` must hold `n` valid `SiftPartitionEntry` items when `n > 0`.
pub unsafe extern "C" fn sift_compact_l0_pressure(
    entries: *const SiftPartitionEntry,
    n: c_int,
) -> SiftCompactL0Pressure {
    let cnt = n.max(0) as usize;
    let mut p = SiftCompactL0Pressure {
        npartitions: cnt as u32,
        ..SiftCompactL0Pressure::default()
    };
    let part_thresh = eff_limit(1, SIFT_COMPACT_L0_FANOUT as u64) as u32;
    let slice_e = if cnt == 0 || entries.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `entries` holds `cnt` readable items.
        unsafe { slice::from_raw_parts(entries, cnt) }
    };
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
    p.target_part_id = if p.aggregate_crowded {
        best.map_or(0, |b| b.part_id)
    } else {
        0
    };
    p
}

/// # Safety
/// `entries` must hold `n` valid `SiftPartitionEntry` items when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_pressure_target(
    entries: *const SiftPartitionEntry,
    n: c_int,
) -> u64 {
    // SAFETY: forwards validated pointer and length.
    unsafe { sift_compact_l0_pressure(entries, n) }.target_part_id
}
