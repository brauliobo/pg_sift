//! Safe tier-1 row-lock escalation cap calculation, touched-row spill record
//! ordering/deduplication, and k-way merge logic (`src/table/f2/lock/spill.c`).

use core::cmp::Ordering;

use sift_shm::RelFileLocator;

use crate::lock::{RowLockKey, SIFT_ESC_PART_ALL, SIFT_ROWLOCK_ESCALATE_AT};

pub const SIFT_ROWLOCK_SPILL_CAP: u32 = 524_288;
pub const SIFT_SPILL_MAX_RUNS: usize = 64;
pub const SIFT_SPILL_READ_BUF: usize = 64;
pub const SIFT_SPILL_BATCH: usize = 4096;
pub const LOCK_TUPLE_EXCLUSIVE_RAW: i32 = 3;

/// Safe touched-row record matching `SiftTouched` (`src/table/f2/ffi.h`, 40 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TouchedSpillRec {
    pub key: RowLockKey,
    pub part_id: u64,
    pub xid: u32,
    pub subxid: u32,
}

#[inline]
pub const fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
pub fn spill_rec_cmp(a: &TouchedSpillRec, b: &TouchedSpillRec) -> Ordering {
    a.key
        .locator
        .spc_oid
        .cmp(&b.key.locator.spc_oid)
        .then_with(|| a.key.locator.db_oid.cmp(&b.key.locator.db_oid))
        .then_with(|| a.key.locator.rel_number.cmp(&b.key.locator.rel_number))
        .then_with(|| a.key.tid.cmp(&b.key.tid))
        .then_with(|| a.xid.cmp(&b.xid))
        .then_with(|| a.subxid.cmp(&b.subxid))
}

#[inline]
pub const fn spill_same_key(a: &TouchedSpillRec, b: &TouchedSpillRec) -> bool {
    a.xid == b.xid && a.key.tid == b.key.tid && loc_eq(a.key.locator, b.key.locator)
}

#[inline]
pub const fn spill_rec_matches(
    rec: &TouchedSpillRec,
    loc: Option<RelFileLocator>,
    part_id: u64,
    subxid: u32,
) -> bool {
    match loc {
        None => true,
        Some(l) => {
            loc_eq(rec.key.locator, l)
                && (part_id == SIFT_ESC_PART_ALL || rec.part_id == part_id)
                && rec.subxid == subxid
        }
    }
}

/// Computes effective `(part_cap, rel_cap)` for tier-1 row-lock escalation.
pub const fn esc_eff_caps(
    lim: u32,
    base_rel_cap: u32,
    mode: i32,
    backend_cache_kb: i32,
    temp_file_limit: i32,
) -> (u32, u32) {
    if lim < SIFT_ROWLOCK_ESCALATE_AT as u32 || backend_cache_kb < 4096 || temp_file_limit >= 0 {
        (lim, base_rel_cap)
    } else if mode >= LOCK_TUPLE_EXCLUSIVE_RAW {
        let rc = if base_rel_cap > SIFT_ROWLOCK_ESCALATE_AT as u32 {
            base_rel_cap
        } else {
            SIFT_ROWLOCK_ESCALATE_AT as u32
        };
        (SIFT_ROWLOCK_ESCALATE_AT as u32, rc)
    } else {
        (SIFT_ROWLOCK_SPILL_CAP, SIFT_ROWLOCK_SPILL_CAP)
    }
}

/// Decides whether single-partition escalation may promote to whole-relation lock.
pub const fn esc_allow_rel_whole(lim: u32, nparts: u32, stripe_full: bool, pglm: bool) -> bool {
    if stripe_full || pglm {
        return true;
    }
    if lim < SIFT_ROWLOCK_ESCALATE_AT as u32 {
        return nparts <= 1;
    }
    false
}

/// Sorts and deduplicates `recs` in place by `(locator, tid, xid)`, returning unique count.
pub fn sort_dedup_spill_recs(recs: &mut [TouchedSpillRec]) -> usize {
    if recs.len() > 1 {
        sift_host::sort::sort_unstable_by(&mut recs[..], &mut |a, b| spill_rec_cmp(a, b));
    }
    let mut uniq = 0usize;
    for i in 0..recs.len() {
        if uniq == 0 || !spill_same_key(&recs[i], &recs[uniq - 1]) {
            recs[uniq] = recs[i];
            uniq += 1;
        }
    }
    uniq
}

/// Picks the cursor index holding the lexicographically smallest current head record.
pub fn pick_min_spill_cursor<T>(
    cursors: &[T],
    is_eof: impl Fn(&T) -> bool,
    head_rec: impl Fn(&T) -> &TouchedSpillRec,
) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, c) in cursors.iter().enumerate() {
        if !is_eof(c) {
            let take = match best {
                None => true,
                Some(b) => spill_rec_cmp(head_rec(c), head_rec(&cursors[b])) == Ordering::Less,
            };
            if take {
                best = Some(i);
            }
        }
    }
    best
}
