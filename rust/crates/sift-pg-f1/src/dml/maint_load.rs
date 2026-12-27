use crate::consts::{LOAD_SBS, SIFT_MERGE_FANIN};
use crate::dml::leaf::LOAD_MAX_GROUPS;
use crate::dml::mvcc::sift_tbl_xid_aborted;
use crate::store::types::CSiftSegEntry;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicI32};
use sift_abi::pg::FIRST_NORMAL_XID;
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyRun {
    pub lo: u64,
    pub hi: u64,
}
use crate::dml::leaf::{
    t1_xid_did_commit as sift_t1_xid_did_commit, t1_xid_is_current as sift_t1_xid_is_current,
    t1_xid_precedes as sift_t1_xid_precedes,
};
pub(crate) unsafe fn sift_rs_f1_freeze_pick_smallest(
    cand: *mut CSiftSegEntry,
    n: i32,
    sel: *mut CSiftSegEntry,
) -> i32 {
    unsafe {
        if n < 2 || cand.is_null() || sel.is_null() {
            return 0;
        }
        let sl = slice::from_raw_parts_mut(cand, n as usize);
        sl.sort_by_key(|e| (e.bytes, e.generation));
        let take = sl.len().min(SIFT_MERGE_FANIN as usize);
        let out = slice::from_raw_parts_mut(sel, take);
        out.copy_from_slice(&sl[..take]);
        take as i32
    }
}
pub(crate) fn sift_rs_f1_freeze_dead_better(
    dead: u64,
    ndocs: u64,
    pct: i32,
    best_dead: u64,
    best_docs: u64,
) -> bool {
    let pct_u = pct.max(0) as u128;
    let (d, n) = (dead as u128, ndocs as u128);
    d * 100 > n * pct_u && d * (best_docs as u128) > (best_dead as u128) * n
}
pub(crate) unsafe fn sift_rs_f1_freeze_pick_adjacent(
    all: *mut CSiftSegEntry,
    na: i32,
    small: u64,
    sel: *mut CSiftSegEntry,
    n: i32,
) -> i32 {
    unsafe {
        if na <= 0 || all.is_null() || sel.is_null() {
            return n;
        }
        let sl = slice::from_raw_parts_mut(all, na as usize);
        sl.sort_by_key(|e| e.sb_lo);
        let target_gen = if n == 1 { (*sel).generation } else { 0 };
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
            && r - l + 1 < SIFT_MERGE_FANIN as usize
            && sl[r + 1].bytes < small
            && sl[r + 1].bytes <= room
        {
            r += 1;
            room -= sl[r].bytes;
        }
        while l > 0
            && r - l + 1 < SIFT_MERGE_FANIN as usize
            && sl[l - 1].bytes < small
            && sl[l - 1].bytes <= room
        {
            l -= 1;
            room -= sl[l].bytes;
        }
        if r > l {
            let count = r - l + 1;
            let out = slice::from_raw_parts_mut(sel, count);
            out.copy_from_slice(&sl[l..=r]);
            count as i32
        } else {
            n
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_group_final_unit(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
    oldest: u32,
) -> bool {
    unsafe {
        let n = nrows as usize;
        if n == 0 {
            return true;
        }
        let xms = slice::from_raw_parts(xm, n);
        let bm = slice::from_raw_parts(live, n.div_ceil(64));
        let (mut memo_xid, mut memo_final) = (0u32, false);
        for i in 0..n {
            if xms[i] != 0 && ((bm[i / 64] >> (i % 64)) & 1) != 0 {
                if xms[i] != memo_xid || memo_xid == 0 {
                    memo_xid = xms[i];
                    memo_final =
                        sift_t1_xid_precedes(memo_xid, oldest) && sift_t1_xid_did_commit(memo_xid);
                }
                if !memo_final {
                    return false;
                }
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_unit_has_aborted(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
) -> bool {
    unsafe {
        let n = nrows as usize;
        if n == 0 {
            return false;
        }
        let xms = slice::from_raw_parts(xm, n);
        let bm = slice::from_raw_parts(live, n.div_ceil(64));
        let (mut memo_xid, mut memo_aborted) = (0u32, false);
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
}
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
    let (xms, bm, ks, out) = unsafe {
        (
            slice::from_raw_parts(xm, n),
            slice::from_raw_parts(live, n.div_ceil(64)),
            slice::from_raw_parts(keys, n),
            slice::from_raw_parts_mut(out_runs, max_runs),
        )
    };
    let (mut memo_xid, mut memo_aborted, mut open, mut lo) = (0u32, false, false, 0u64);
    let (mut hi, mut count) = (0u64, 0usize);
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
pub(crate) unsafe fn sift_rs_f1_vac_unfrozen_live_unit(
    xm: *const u32,
    live: *const u64,
    nrows: u32,
    has_vers: bool,
) -> u64 {
    unsafe {
        let n = nrows as usize;
        if n == 0 {
            return 0;
        }
        let bm = slice::from_raw_parts(live, n.div_ceil(64));
        let xms = if has_vers {
            slice::from_raw_parts(xm, n)
        } else {
            &[]
        };
        let (mut memo_xid, mut memo_counts, mut total) = (0u32, true, 0u64);
        for i in 0..n {
            if ((bm[i / 64] >> (i % 64)) & 1) == 0 {
                continue;
            }
            if has_vers {
                let x = xms[i];
                if x != memo_xid {
                    memo_xid = x;
                    memo_counts = x < FIRST_NORMAL_XID
                        || sift_t1_xid_is_current(x)
                        || sift_t1_xid_did_commit(x);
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
}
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
    (1 + max_workers)
        .min(LOAD_MAX_GROUPS as i32)
        .min(by_mem)
        .max(1)
}
pub(crate) fn sift_rs_f1_load_share_units(
    units: i32,
    bytes: usize,
    parallel_bytes: usize,
    participants: i32,
    per_out: &mut i32,
) -> i32 {
    let mut per = LOAD_SBS;
    if participants > 1 && bytes >= parallel_bytes {
        let g1 = (units + LOAD_SBS - 1) / LOAD_SBS;
        let g2 = participants.min(units / LOAD_MIN_UNITS);
        let groups = g1.max(g2).max(1);
        per = (units + groups - 1) / groups;
    }
    let per = per.max(1);
    *per_out = per;
    (units + per - 1) / per
}
pub(crate) fn sift_rs_f1_load_ring_nslots(
    nworkers: i32,
    maint_mem_bytes: u64,
    slot_cap: usize,
) -> i32 {
    let by_mem = (maint_mem_bytes / (slot_cap.max(1) as u64)).min(i32::MAX as u64) as i32;
    (nworkers + 1).min(RING_SLOTS_MAX).min(by_mem).max(2)
}
