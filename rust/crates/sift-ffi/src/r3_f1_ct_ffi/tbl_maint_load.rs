//! Live C-ABI cutover for `src/table/f1/{seg,freeze,load/*,vacuum/*}.c` (9 files deleted),
//! backed by `sift-table-f1`.

use core::slice;
use core::sync::atomic::{AtomicBool, AtomicI32};
use sift_abi::pg::FIRST_NORMAL_XID;

use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::tbl_mvcc::sift_tbl_xid_aborted;

const SIFT_MERGE_FANIN: usize = 8;
const LOAD_SBS: i32 = 8;
const LOAD_MAX_GROUPS: i32 = 4;
const LOAD_MIN_UNITS: i32 = 2;
const RING_SLOTS_MAX: i32 = 8;
const PASS_READS: f64 = 38.0;

/* ---- Global GUCs exported to C (originally in freeze.c, load.c, vacuum.c, maint.c) ---- */
#[unsafe(no_mangle)]
pub static sift_tbl_dead_rewrite_pct: AtomicI32 = AtomicI32::new(30);
#[unsafe(no_mangle)]
pub static sift_tbl_coalesce: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_tbl_bulk_groups: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_load_from_copy: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag_free_pct: AtomicI32 = AtomicI32::new(25);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag_budget: AtomicI32 = AtomicI32::new(128);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag_max_active: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag_coalesce: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_auto_defrag_indexes: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_async_promote: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_load_publish: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_load_reap_late: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_load_unit_bytes: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_load_segment_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_vacuum_batch_bytes: AtomicI32 = AtomicI32::new(0);

/// C-ABI `SiftKey[2]` run pair `[lo, hi]`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyRun {
    pub lo: u64,
    pub hi: u64,
}

use crate::f1_tbl_dml_ffi::f1_leaf::{
    t1_xid_did_commit as sift_t1_xid_did_commit, t1_xid_is_current as sift_t1_xid_is_current,
    t1_xid_precedes as sift_t1_xid_precedes,
};

/// Picks up to `SIFT_MERGE_FANIN` smallest segments (`merge_smallest` in `freeze.c`).
///
/// # Safety
/// `cand` has `n` entries; `sel` has room for at least `SIFT_MERGE_FANIN` entries.
pub(crate) unsafe fn sift_rs_f1_freeze_pick_smallest(
    cand: *mut CSiftSegEntry,
    n: i32,
    sel: *mut CSiftSegEntry,
) -> i32 {
    if n < 2 || cand.is_null() || sel.is_null() {
        return 0;
    }
    // SAFETY: `cand` holds `n` entries and `sel` has room for `take`.
    let sl = unsafe { slice::from_raw_parts_mut(cand, n as usize) };
    sl.sort_by_key(|e| (e.bytes, e.generation));
    let take = sl.len().min(SIFT_MERGE_FANIN);
    // SAFETY: `sel` is valid and writable for the slice length.
    let out = unsafe { slice::from_raw_parts_mut(sel, take) };
    out.copy_from_slice(&sl[..take]);
    take as i32
}

/// Compares candidate dead-row ratio against threshold and current best (`merge_most_dead`).
pub(crate) fn sift_rs_f1_freeze_dead_better(
    dead: u64,
    ndocs: u64,
    pct: i32,
    best_dead: u64,
    best_docs: u64,
) -> bool {
    let pct_u = pct.max(0) as u128;
    let d = dead as u128;
    let n = ndocs as u128;
    d * 100 > n * pct_u && d * (best_docs as u128) > (best_dead as u128) * n
}

/// Expands adjacent small segments around `sel[0]` (when `n == 1`) or finds a small adjacent run (`n == 0`).
///
/// # Safety
/// `all` has `na` entries; `sel` has room for `na.max(1)` entries.
pub(crate) unsafe fn sift_rs_f1_freeze_pick_adjacent(
    all: *mut CSiftSegEntry,
    na: i32,
    small: u64,
    sel: *mut CSiftSegEntry,
    n: i32,
) -> i32 {
    if na <= 0 || all.is_null() || sel.is_null() {
        return n;
    }
    // SAFETY: `all` holds `na` valid entries.
    let sl = unsafe { slice::from_raw_parts_mut(all, na as usize) };
    sl.sort_by_key(|e| e.sb_lo);
    let target_gen = if n == 1 {
        // SAFETY: `sel[0]` is valid when `n == 1`.
        unsafe { (*sel).generation }
    } else {
        0
    };
    let mut lo: Option<usize> = None;
    for i in 0..sl.len() {
        let hit = if n == 1 {
            sl[i].generation == target_gen
        } else {
            sl[i].bytes < small && i + 1 < sl.len() && sl[i + 1].bytes < small
        };
        if hit {
            lo = Some(i);
            break;
        }
    }
    let Some(mut l) = lo else {
        return n;
    };
    let mut r = l;
    let mut room = small.saturating_mul(2);
    if n == 0 {
        room = room.saturating_sub(sl[l].bytes);
    }
    while r + 1 < sl.len()
        && r - l + 1 < SIFT_MERGE_FANIN
        && sl[r + 1].bytes < small
        && sl[r + 1].bytes <= room
    {
        r += 1;
        room -= sl[r].bytes;
    }
    while l > 0
        && r - l + 1 < SIFT_MERGE_FANIN
        && sl[l - 1].bytes < small
        && sl[l - 1].bytes <= room
    {
        l -= 1;
        room -= sl[l].bytes;
    }
    if r > l {
        let count = r - l + 1;
        // SAFETY: `sel` has room for `count` entries.
        let out = unsafe { slice::from_raw_parts_mut(sel, count) };
        out.copy_from_slice(&sl[l..=r]);
        count as i32
    } else {
        n
    }
}

/// Checks whether every unfrozen live row in a unit was committed before `oldest` (`group_final`).
///
/// # Safety
/// `xm` holds `nrows` `u32` values; `live` holds `(nrows + 63) / 64` `u64` words.
pub(crate) unsafe fn sift_rs_f1_vac_group_final_unit(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
    oldest: u32,
) -> bool {
    let n = nrows as usize;
    if n == 0 {
        return true;
    }
    // SAFETY: `xm` and `live` cover `nrows` rows.
    let xms = unsafe { slice::from_raw_parts(xm, n) };
    // SAFETY: `live` is valid and readable for the slice length.
    let bm = unsafe { slice::from_raw_parts(live, n.div_ceil(64)) };
    let mut memo_xid = 0u32;
    let mut memo_final = false;
    for i in 0..n {
        if xms[i] != 0 && ((bm[i / 64] >> (i % 64)) & 1) != 0 {
            if xms[i] != memo_xid || memo_xid == 0 {
                memo_xid = xms[i];
                // SAFETY: queries PG commit/order status for xid.
                memo_final = unsafe {
                    sift_t1_xid_precedes(memo_xid, oldest) && sift_t1_xid_did_commit(memo_xid)
                };
            }
            if !memo_final {
                return false;
            }
        }
    }
    true
}

/// Tests whether a unit has any live row whose inserting xid aborted (`unit_aborted_runs` phase 1).
///
/// # Safety
/// `xm` holds `nrows` values; `live` holds `(nrows + 63) / 64` words.
pub(crate) unsafe fn sift_rs_f1_vac_unit_has_aborted(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
) -> bool {
    let n = nrows as usize;
    if n == 0 {
        return false;
    }
    // SAFETY: `xm` and `live` cover `nrows` rows.
    let xms = unsafe { slice::from_raw_parts(xm, n) };
    // SAFETY: `live` is valid and readable for the slice length.
    let bm = unsafe { slice::from_raw_parts(live, n.div_ceil(64)) };
    let mut memo_xid = 0u32;
    let mut memo_aborted = false;
    for i in 0..n {
        if ((bm[i / 64] >> (i % 64)) & 1) == 0 {
            continue;
        }
        if xms[i] != memo_xid {
            memo_xid = xms[i];
            memo_aborted = memo_xid >= FIRST_NORMAL_XID && sift_tbl_xid_aborted(memo_xid);
        }
        if memo_aborted {
            return true;
        }
    }
    false
}

/// Coalesces live aborted-xid rows of a unit into consecutive `[lo, hi]` key runs (`unit_aborted_runs`).
/// Calls `emit(ctx, lo, hi)` for each run.
///
/// # Safety
/// `xm`, `live`, `keys` cover `nrows` rows; `emit` is a valid non-throwing C callback (or PG alloc).
pub(crate) unsafe fn sift_rs_f1_vac_unit_collect_aborted(
    xm: *const u32,
    live: *const u64,
    keys: *const u64,
    nrows: u32,
    out_runs: *mut CKeyRun,
    max_runs: usize,
) -> usize {
    let n = nrows as usize;
    if n == 0 || max_runs == 0 {
        return 0;
    }
    // SAFETY: input arrays cover `nrows`, `out_runs` has `max_runs` slots.
    let xms = unsafe { slice::from_raw_parts(xm, n) };
    // SAFETY: `live` is valid and readable for the slice length.
    let bm = unsafe { slice::from_raw_parts(live, n.div_ceil(64)) };
    // SAFETY: `keys` is valid and readable for the slice length.
    let ks = unsafe { slice::from_raw_parts(keys, n) };
    // SAFETY: `out_runs` is valid and writable for the slice length.
    let out = unsafe { slice::from_raw_parts_mut(out_runs, max_runs) };
    let mut memo_xid = 0u32;
    let mut memo_aborted = false;
    let mut open = false;
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut count = 0usize;
    for i in 0..n {
        if ((bm[i / 64] >> (i % 64)) & 1) == 0 {
            continue;
        }
        if xms[i] != memo_xid {
            memo_xid = xms[i];
            memo_aborted = memo_xid >= FIRST_NORMAL_XID && sift_tbl_xid_aborted(memo_xid);
        }
        if memo_aborted {
            if !open {
                lo = ks[i];
            }
            hi = ks[i];
            open = true;
        } else if open {
            if count < out.len() {
                out[count] = CKeyRun { lo, hi };
            }
            count += 1;
            open = false;
        }
    }
    if open {
        if count < out.len() {
            out[count] = CKeyRun { lo, hi };
        }
        count += 1;
    }
    count
}

/// Counts live rows in an unfrozen unit whose inserter committed or is current (`unfrozen_live_rows`).
///
/// # Safety
/// `live` covers `nrows` bits; `xm` (when `has_vers`) covers `nrows` xids.
pub(crate) unsafe fn sift_rs_f1_vac_unfrozen_live_unit(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
    has_vers: bool,
) -> u64 {
    let n = nrows as usize;
    if n == 0 {
        return 0;
    }
    // SAFETY: `live` covers `nrows` bits.
    let bm = unsafe { slice::from_raw_parts(live, n.div_ceil(64)) };
    let xms = if has_vers {
        // SAFETY: `xm` covers `nrows` values when `has_vers`.
        unsafe { slice::from_raw_parts(xm, n) }
    } else {
        &[]
    };
    let mut memo_xid = 0u32;
    let mut memo_counts = true;
    let mut total = 0u64;
    for i in 0..n {
        if ((bm[i / 64] >> (i % 64)) & 1) == 0 {
            continue;
        }
        if has_vers {
            let x = xms[i];
            if x != memo_xid {
                memo_xid = x;
                // SAFETY: queries PG transaction status.
                memo_counts = x < FIRST_NORMAL_XID
                    || unsafe { sift_t1_xid_is_current(x) || sift_t1_xid_did_commit(x) };
            }
            if memo_counts {
                total += 1;
            }
        } else {
            total += 1;
        }
    }
    total
}

/// Computes `dead_over` heuristic for auto-defrag (`vacuum/maint.c`).
pub(crate) fn sift_rs_f1_vac_dead_over(
    next_vblock: u64,
    sb_pages: u64,
    tombs: u64,
    reads: u64,
) -> bool {
    if tombs == 0 {
        return false;
    }
    let nsb = (next_vblock / sb_pages.max(1) + 1) as f64;
    let dirty_share = 1.0 - (-(tombs as f64) / nsb).exp();
    (reads as f64) * dirty_share >= PASS_READS
}

/// Computes `load_groups` for bulk load (`load/load.c`).
pub(crate) fn sift_rs_f1_load_groups(
    can_parallel: bool,
    max_workers: i32,
    maint_mem_bytes: u64,
    wbuf_limit_kb: i32,
) -> i32 {
    if !can_parallel {
        return 1;
    }
    let denom = (LOAD_SBS as u64).saturating_mul(wbuf_limit_kb.max(1) as u64);
    let by_mem = ((maint_mem_bytes / 1024) / denom.max(1)).min(i32::MAX as u64) as i32;
    (1 + max_workers).min(LOAD_MAX_GROUPS).min(by_mem).max(1)
}

/// Computes `per` and `ngroups` for `load_share_units` (`load/write.c`).
///
/// # Safety
/// `per_out` must be writable.
pub(crate) unsafe fn sift_rs_f1_load_share_units(
    units: i32,
    bytes: usize,
    parallel_bytes: usize,
    participants: i32,
    per_out: *mut i32,
) -> i32 {
    let mut per = LOAD_SBS;
    if participants > 1 && bytes >= parallel_bytes {
        let g1 = (units + LOAD_SBS - 1) / LOAD_SBS;
        let g2 = participants.min(units / LOAD_MIN_UNITS);
        let groups = g1.max(g2).max(1);
        per = (units + groups - 1) / groups;
    }
    let per = per.max(1);
    // SAFETY: `per_out` is writable.
    unsafe { *per_out = per };
    (units + per - 1) / per
}

/// Computes ring slot count (`nslots`) for `load_ring_start` (`load/ring.c`).
pub(crate) fn sift_rs_f1_load_ring_nslots(
    nworkers: i32,
    maint_mem_bytes: u64,
    slot_cap: usize,
) -> i32 {
    let by_mem = (maint_mem_bytes / (slot_cap.max(1) as u64)).min(i32::MAX as u64) as i32;
    (nworkers + 1).min(RING_SLOTS_MAX).min(by_mem).max(2)
}
