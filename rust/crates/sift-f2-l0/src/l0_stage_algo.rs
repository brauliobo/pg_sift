use crate::wire::SIFT_BOUND_BYTES;

/// Fibonacci 64-bit hash multiplier matching `SIFT_FIB64`.
pub use sift_abi::hash::SIFT_FIB64;

/// Minimum delete hash table capacity (`DEL_HTAB_MIN`).
pub(crate) const DEL_HTAB_MIN: u32 = 64;

/// Computes the initial bucket slot in a power-of-two delete hash table.
#[inline]
pub(crate) const fn del_slot(cap: u32, tid: u64) -> usize {
    (((tid.wrapping_mul(SIFT_FIB64)) >> 32) as u32 & (cap - 1)) as usize
}

/// Computes power-of-two delete hash table capacity for `ndels` entries.
#[inline]
pub fn del_htab_cap(ndels: u32) -> u32 {
    (ndels.saturating_mul(2)).max(DEL_HTAB_MIN).next_power_of_two()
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

/// Binary searches sorted staged deletes by `key` for the first entry with `key >= key_lo`.
pub fn stage_dels_lower_bound(
    n: usize,
    key_lo: &[u8; SIFT_BOUND_BYTES],
    key_at: impl Fn(usize) -> [u8; SIFT_BOUND_BYTES],
) -> usize {
    sift_host::sort::partition_point_usize(0, n, |m| key_at(m).as_slice() < key_lo.as_slice())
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
    for cur in from..n {
        let (k, is_upd) = entry_at(cur);
        if k.as_slice() < key_lo.as_slice() || (!hi_inf && k.as_slice() >= key_hi.as_slice()) {
            break;
        }
        if is_upd {
            nupdates += 1;
        }
        to = cur + 1;
    }
    (to, nupdates)
}

/// Groups contiguous equal `subxid` runs in `subxids`, returning `(subxid, count)` pairs
/// for `sift_derived_queue_change`.
pub fn stage_subxid_runs(subxids: &[u32]) -> Vec<(u32, usize)> {
    subxids.chunk_by(|a, b| a == b).map(|grp| (grp[0], grp.len())).collect()
}
