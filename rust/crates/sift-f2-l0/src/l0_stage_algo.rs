//! Safe staged-write hash tables and subtransaction compaction algorithms
//! (`r3_f2_gp_ffi/l0_ffi/{stage,stage_del,stage_part}.rs`).

use crate::wire::{SIFT_BOUND_BYTES, fmix64};

/// Fibonacci 64-bit hash multiplier matching `SIFT_FIB64`.
pub use sift_abi::hash::SIFT_FIB64;

/// Minimum delete hash table capacity (`DEL_HTAB_MIN`).
pub const DEL_HTAB_MIN: u32 = 64;

/// Sentinel `part_idx` values for the stage TID hash table.
pub const STAGE_TID_TOMB: u32 = 0xFFFF_FFFE;
pub const STAGE_TID_EMPTY: u32 = 0xFFFF_FFFF;

/// Computes the initial bucket slot in a power-of-two delete hash table.
#[inline]
pub const fn del_slot(cap: u32, tid: u64) -> usize {
    (((tid.wrapping_mul(SIFT_FIB64)) >> 32) as u32 & (cap - 1)) as usize
}

/// Computes power-of-two delete hash table capacity for `ndels` entries.
#[inline]
pub fn del_htab_cap(ndels: u32) -> u32 {
    (ndels.saturating_mul(2))
        .max(DEL_HTAB_MIN)
        .next_power_of_two()
}

/// Inserts delete index `i` (`0`-based) with key `tid` into `htab`.
#[inline]
pub fn del_htab_insert(htab: &mut [u32], i: usize, tid: u64) {
    if htab.is_empty() {
        return;
    }
    let cap = htab.len() as u32;
    let mask = htab.len() - 1;
    let mut p = del_slot(cap, tid);
    while htab[p] != 0 {
        p = (p + 1) & mask;
    }
    htab[p] = (i as u32) + 1;
}

/// Clears and rebuilds `htab` for `ndels` delete entries.
pub fn del_htab_rebuild(htab: &mut [u32], ndels: usize, tid_at: impl Fn(usize) -> u64) {
    htab.fill(0);
    for i in 0..ndels {
        del_htab_insert(htab, i, tid_at(i));
    }
}

/// Looks up `tid` in `htab`, returning the `0`-based delete index or `-1`.
pub fn del_htab_find(htab: &[u32], tid: u64, tid_at: impl Fn(usize) -> u64) -> i32 {
    if htab.is_empty() {
        return -1;
    }
    let cap = htab.len() as u32;
    let mask = htab.len() - 1;
    let mut p = del_slot(cap, tid);
    while htab[p] != 0 {
        let idx = (htab[p] - 1) as usize;
        if tid_at(idx) == tid {
            return idx as i32;
        }
        p = (p + 1) & mask;
    }
    -1
}

/// Removes delete index `row` (`0`-based) from `htab` using backward-shift
/// deletion to preserve linear-probing invariants. Returns `false` if not found.
pub fn del_htab_remove(htab: &mut [u32], row: usize, tid_at: impl Fn(usize) -> u64) -> bool {
    if htab.is_empty() {
        return false;
    }
    let cap = htab.len() as u32;
    let mask = cap - 1;
    let target = (row as u32) + 1;
    let mut at = del_slot(cap, tid_at(row)) as u32;
    while htab[at as usize] != target {
        if htab[at as usize] == 0 {
            return false;
        }
        at = (at + 1) & mask;
    }
    let mut next = (at + 1) & mask;
    while htab[next as usize] != 0 {
        let idx = (htab[next as usize] - 1) as usize;
        let home = del_slot(cap, tid_at(idx)) as u32;
        if (next.wrapping_sub(home) & mask) >= (next.wrapping_sub(at) & mask) {
            htab[at as usize] = htab[next as usize];
            at = next;
        }
        next = (next + 1) & mask;
    }
    htab[at as usize] = 0;
    true
}

/// Computes power-of-two capacity for the stage TID hash table.
#[inline]
pub fn stage_tid_htab_cap(live: u32) -> u32 {
    (live.saturating_mul(2)).max(64).next_power_of_two()
}

/// Inserts `(tid, part_idx, row_idx)` into a linear-probing stage TID slot table.
/// Returns `(slot_index, consumed_empty_slot)`.
pub fn stage_tid_htab_find_insert(
    len: usize,
    tid: u64,
    part_idx_at: impl Fn(usize) -> u32,
) -> (usize, bool) {
    let mask = len - 1;
    let mut h = (fmix64(tid) as u32 as usize) & mask;
    loop {
        let pidx = part_idx_at(h);
        if pidx >= STAGE_TID_TOMB {
            return (h, pidx == STAGE_TID_EMPTY);
        }
        h = (h + 1) & mask;
    }
}

/// Searches a stage TID hash table for an exact `(tid, part_idx, row_idx)` slot.
pub fn stage_tid_htab_find_exact(
    len: usize,
    tid: u64,
    part_idx: u32,
    row_idx: u32,
    slot_at: impl Fn(usize) -> (u64, u32, u32),
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let mask = len - 1;
    let mut h = (fmix64(tid) as u32 as usize) & mask;
    loop {
        let (s_tid, s_pidx, s_ridx) = slot_at(h);
        if s_pidx == STAGE_TID_EMPTY {
            return None;
        }
        if s_tid == tid && s_pidx == part_idx && s_ridx == row_idx {
            return Some(h);
        }
        h = (h + 1) & mask;
    }
}

/// Returns `true` if `tid` is present as a live slot in the stage TID hash table.
pub fn stage_tid_htab_has(len: usize, tid: u64, slot_at: impl Fn(usize) -> (u64, u32)) -> bool {
    if len == 0 {
        return false;
    }
    let mask = len - 1;
    let mut h = (fmix64(tid) as u32 as usize) & mask;
    loop {
        let (s_tid, s_pidx) = slot_at(h);
        if s_pidx == STAGE_TID_EMPTY {
            return false;
        }
        if s_tid == tid && s_pidx < STAGE_TID_TOMB {
            return true;
        }
        h = (h + 1) & mask;
    }
}

/// Finds the canonical last staged row `(part_idx, row_idx)` for `tid`
/// (smallest `part_idx`, largest `row_idx` within that partition).
pub fn stage_tid_htab_last_row(
    len: usize,
    tid: u64,
    slot_at: impl Fn(usize) -> (u64, u32, u32),
) -> Option<(u32, u32)> {
    if len == 0 {
        return None;
    }
    let mask = len - 1;
    let mut best: Option<(u32, u32)> = None;
    let mut h = (fmix64(tid) as u32 as usize) & mask;
    loop {
        let (s_tid, s_pidx, s_ridx) = slot_at(h);
        if s_pidx == STAGE_TID_EMPTY {
            return best;
        }
        if s_tid == tid && s_pidx < STAGE_TID_TOMB {
            let take = match best {
                None => true,
                Some((bp, br)) => s_pidx < bp || (s_pidx == bp && s_ridx > br),
            };
            if take {
                best = Some((s_pidx, s_ridx));
            }
        }
        h = (h + 1) & mask;
    }
}

/// Computes power-of-two capacity for the staged partition hash table.
#[inline]
pub fn stage_part_htab_cap(nparts: usize) -> u32 {
    ((nparts as u32).saturating_mul(4))
        .max(16)
        .next_power_of_two()
}

/// Populates open-addressing partition hash table (`1`-based indices) from `part_id_at`.
pub fn stage_part_htab_fill(ht: &mut [u32], nparts: usize, part_id_at: impl Fn(usize) -> u64) {
    if ht.is_empty() {
        return;
    }
    let mask = (ht.len() - 1) as u32;
    ht.fill(0);
    for i in 0..nparts {
        let mut h = ((fmix64(part_id_at(i)) as u32) & mask) as usize;
        while ht[h] != 0 {
            h = (h + 1) & (mask as usize);
        }
        ht[h] = (i as u32) + 1;
    }
}

/// Probes the staged partition hash table for `(part_id, key_lo, key_hi)`.
pub fn stage_part_htab_find<'a>(
    ht: &[u32],
    part_id: u64,
    key_lo: &[u8; SIFT_BOUND_BYTES],
    key_hi: &[u8; SIFT_BOUND_BYTES],
    part_at: impl Fn(usize) -> (u64, &'a [u8; SIFT_BOUND_BYTES], &'a [u8; SIFT_BOUND_BYTES]),
) -> Option<usize> {
    if ht.is_empty() {
        return None;
    }
    let mask = (ht.len() - 1) as u32;
    let mut h = ((fmix64(part_id) as u32) & mask) as usize;
    while ht[h] != 0 {
        let idx = (ht[h] - 1) as usize;
        let (pid, plo, phi) = part_at(idx);
        if pid == part_id && plo == key_lo && phi == key_hi {
            return Some(idx);
        }
        h = (h + 1) & (mask as usize);
    }
    None
}

/// Binary searches sorted staged deletes by `key` for the first entry with `key >= key_lo`.
pub fn stage_dels_lower_bound(
    n: usize,
    key_lo: &[u8; SIFT_BOUND_BYTES],
    key_at: impl Fn(usize) -> [u8; SIFT_BOUND_BYTES],
) -> usize {
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let m = lo + ((hi - lo) >> 1);
        if key_at(m).as_slice() < key_lo.as_slice() {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    lo
}

/// Returns `(to, nupdates)` for the contiguous run of staged deletes starting at `from`
/// whose keys fall inside `[key_lo, key_hi)`.
pub fn stage_del_run_extent(
    n: usize,
    from: usize,
    key_lo: &[u8; SIFT_BOUND_BYTES],
    key_hi: &[u8; SIFT_BOUND_BYTES],
    entry_at: impl Fn(usize) -> ([u8; SIFT_BOUND_BYTES], bool),
) -> (usize, usize) {
    let hi_inf = key_hi.iter().all(|&b| b == 0);
    let mut to = from;
    let mut nupdates = 0usize;
    while to < n {
        let (k, is_upd) = entry_at(to);
        if k.as_slice() < key_lo.as_slice() || (!hi_inf && k.as_slice() >= key_hi.as_slice()) {
            break;
        }
        if is_upd {
            nupdates += 1;
        }
        to += 1;
    }
    (to, nupdates)
}

/// Groups contiguous equal `subxid` runs in `subxids`, returning `(subxid, count)` pairs
/// for `sift_derived_queue_change`.
pub fn stage_subxid_runs(subxids: &[u32]) -> Vec<(u32, usize)> {
    let mut runs = Vec::new();
    let mut r = 0usize;
    while r < subxids.len() {
        let sub = subxids[r];
        let mut end = r + 1;
        while end < subxids.len() && subxids[end] == sub {
            end += 1;
        }
        runs.push((sub, end - r));
        r = end;
    }
    runs
}
