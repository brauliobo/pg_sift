use crate::consts::{LOAD_SBS, SIFT_MERGE_FANIN};
use crate::dml::leaf::LOAD_MAX_GROUPS;
use crate::store::types::CSiftSegEntry;
use crate::xact;
use core::sync::atomic::{AtomicBool, AtomicI32};
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_host::SiftError;
const LOAD_MIN_UNITS: i32 = 2;
const RING_SLOTS_MAX: i32 = 8;
const PASS_READS: f64 = 38.0;
/* ---- Global GUCs exported to C (originally in freeze.c, load.c, vacuum.c, maint.c) ---- */
#[unsafe(no_mangle)]
pub static sift_tbl_dead_rewrite_pct: AtomicI32 = AtomicI32::new(30);
#[unsafe(no_mangle)]
pub static sift_tbl_bulk_groups: AtomicBool = AtomicBool::new(true);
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
pub static sift_tbl_compression_spec: core::sync::atomic::AtomicPtr<core::ffi::c_char> =
    core::sync::atomic::AtomicPtr::new(c"".as_ptr().cast_mut());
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
pub(crate) fn freeze_pick_smallest(cand: &mut [CSiftSegEntry], sel: &mut [CSiftSegEntry]) -> i32 {
    if cand.len() < 2 {
        return 0;
    }
    sift_host::sort::sort_by_key(cand, |e| (e.bytes, e.generation));
    let take = cand.len().min(SIFT_MERGE_FANIN as usize);
    sel[..take].copy_from_slice(&cand[..take]);
    take as i32
}
pub(crate) fn sift_rs_f1_freeze_dead_better(dead: u64, ndocs: u64, pct: i32, best_dead: u64, best_docs: u64) -> bool {
    let pct_u = pct.max(0) as u128;
    let (d, n) = (dead as u128, ndocs as u128);
    d * 100 > n * pct_u && d * (best_docs as u128) > (best_dead as u128) * n
}
pub(crate) fn freeze_pick_adjacent(all: &mut [CSiftSegEntry], small: u64, sel: &mut [CSiftSegEntry], n: i32) -> i32 {
    sift_host::sort::sort_by_key(all, |e| e.sb_lo);
    let start = if n == 1 {
        let generation = sel[0].generation;
        all.iter().position(|e| e.generation == generation)
    } else {
        all.windows(2).position(|w| w[0].bytes < small && w[1].bytes < small)
    };
    let Some(mut l) = start else {
        return n;
    };
    let mut r = l;
    let mut room = small.saturating_mul(2);
    if n == 0 {
        room = room.saturating_sub(all[l].bytes);
    }
    let fits = |e: &CSiftSegEntry, room: u64| e.bytes < small && e.bytes <= room;
    while r + 1 < all.len() && r - l + 1 < SIFT_MERGE_FANIN as usize && fits(&all[r + 1], room) {
        r += 1;
        room -= all[r].bytes;
    }
    while l > 0 && r - l + 1 < SIFT_MERGE_FANIN as usize && fits(&all[l - 1], room) {
        l -= 1;
        room -= all[l].bytes;
    }
    if r == l {
        return n;
    }
    let count = r - l + 1;
    sel[..count].copy_from_slice(&all[l..=r]);
    count as i32
}
fn live_rows(live: &[u64], nrows: usize) -> impl Iterator<Item = usize> {
    (0..nrows).filter(|&i| (live[i / 64] >> (i % 64)) & 1 != 0)
}
/// The verdict on the transaction of the last row, for units whose rows come from few transactions.
fn memo_xid(
    verdict: impl Fn(u32) -> Result<bool, SiftError>,
    initial: bool,
) -> impl FnMut(u32) -> Result<bool, SiftError> {
    let (mut last, mut answer) = (0u32, initial);
    move |xid| {
        if xid != last {
            (answer, last) = (verdict(xid)?, xid);
        }
        Ok(answer)
    }
}
fn memo_aborted() -> impl FnMut(u32) -> Result<bool, SiftError> {
    memo_xid(|x| Ok(x >= FIRST_NORMAL_XID && xact::aborted(x)?), false)
}
pub(crate) fn unit_versions_final(xm: &[u32], live: &[u64], oldest: u32) -> Result<bool, SiftError> {
    let mut is_final = memo_xid(|x| Ok(sift_abi::xid::xid_precedes(x, oldest) && xact::did_commit(x)?), false);
    for i in live_rows(live, xm.len()) {
        if xm[i] != 0 && !is_final(xm[i])? {
            return Ok(false);
        }
    }
    Ok(true)
}
/// The key ranges of consecutive live rows whose inserting transaction aborted, by their places in the unit.
pub(crate) fn unit_aborted_runs(xm: &[u32], live: &[u64]) -> Result<Vec<[usize; 2]>, SiftError> {
    let (mut aborted, mut open, mut runs) = (memo_aborted(), false, Vec::<[usize; 2]>::new());
    for i in live_rows(live, xm.len()) {
        let hit = aborted(xm[i])?;
        match runs.last_mut() {
            Some(run) if hit && open => run[1] = i,
            _ if hit => runs.push([i; 2]),
            _ => {}
        }
        open = hit;
    }
    Ok(runs)
}
pub(crate) fn unit_live_count(xm: Option<&[u32]>, live: &[u64], nrows: usize) -> Result<u64, SiftError> {
    let mut counts = memo_xid(|x| Ok(x < FIRST_NORMAL_XID || xact::is_own(x) || xact::did_commit(x)?), true);
    let mut n = 0;
    for i in live_rows(live, nrows) {
        n += u64::from(match xm {
            Some(xm) => counts(xm[i])?,
            None => true,
        });
    }
    Ok(n)
}
pub(crate) fn sift_rs_f1_vac_dead_over(next_vblock: u64, sb_pages: u64, tombs: u64, reads: u64) -> bool {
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
    (1 + max_workers).min(LOAD_MAX_GROUPS as i32).min(by_mem).max(1)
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
pub(crate) fn sift_rs_f1_load_ring_nslots(nworkers: i32, maint_mem_bytes: u64, slot_cap: usize) -> i32 {
    let by_mem = (maint_mem_bytes / (slot_cap.max(1) as u64)).min(i32::MAX as u64) as i32;
    (nworkers + 1).min(RING_SLOTS_MAX).min(by_mem).max(2)
}
