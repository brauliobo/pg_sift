//! Safe slice-based table and radix-bucket kernels for 64-arm fused `COUNT(DISTINCT)`.
//!
//! Backs `agg_exec_f2_ffi::ht_fused` (`src/agg/accumulator.h`) with zero `unsafe`.

fn dedup_hash_table<T: Copy>(
    entries: &mut [T],
    slots: &mut [u32],
    mut hash_of: impl FnMut(&T) -> u32,
    mut same_merge: impl FnMut(&mut T, &T) -> bool,
) -> (usize, u64) {
    slots.fill(0);
    let mask = slots.len() - 1;
    let mut out = 0usize;
    let mut probes = 0u64;
    for i in 0..entries.len() {
        let e = entries[i];
        let mut pos = (hash_of(&e) as usize) & mask;
        loop {
            probes += 1;
            let s = slots[pos];
            if s == 0 {
                entries[out] = e;
                out += 1;
                slots[pos] = out as u32;
                break;
            }
            let prev = &mut entries[(s - 1) as usize];
            if same_merge(prev, &e) {
                break;
            }
            pos = (pos + 1) & mask;
        }
    }
    (out, probes)
}
use crate::hash::du64_pair_hash;

pub const FUSED_FIRST_CAP: usize = 64;
pub(crate) const FUSED_BUCKET_BITS: u32 = 6;
pub const FUSED_BUCKETS: usize = 1usize << FUSED_BUCKET_BITS;
pub const FUSED_BUCKET_FIRST_CAP: usize = 256;

/// One fused `(gid, val, mask)` slot stored in flat tables and radix buckets.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FusedSlot {
    pub val: u64,
    pub mask: u64,
    pub gid1: u32,
    pub h32: u32,
}

#[inline]
pub const fn du_pack_h32(h: u64) -> u32 {
    (((h >> (64 - FUSED_BUCKET_BITS)) as u32) << (32 - FUSED_BUCKET_BITS))
        | ((h as u32) & ((1u32 << (32 - FUSED_BUCKET_BITS)) - 1))
}

#[inline]
pub const fn fused_bucket_of(h: u64) -> usize {
    (h >> (64 - FUSED_BUCKET_BITS)) as usize
}

#[inline]
pub const fn fused_bucket_of_h32(h32: u32) -> usize {
    (h32 >> (32 - FUSED_BUCKET_BITS)) as usize
}

/// Sorts `entries` by `(gid1, val)` and merges duplicate masks in place.
/// Returns `(deduped_len, comparisons, sort_bound)`.
pub fn fused_bucket_sort_dedup(entries: &mut [FusedSlot]) -> (usize, u64, u64) {
    let n = entries.len();
    if n <= 1 {
        return (n, 0, 0);
    }
    let bits = u64::from(u32::BITS - (n as u32).leading_zeros());
    let sort_bound = 4 * (n as u64) * bits;
    let mut cmps = 0u64;
    sift_host::sort::sort_unstable_by(&mut entries[..], &mut |a, b| {
        cmps += 1;
        a.gid1.cmp(&b.gid1).then_with(|| a.val.cmp(&b.val))
    });
    let mut out = 1usize;
    for i in 1..n {
        if entries[i].gid1 == entries[out - 1].gid1 && entries[i].val == entries[out - 1].val {
            entries[out - 1].mask |= entries[i].mask;
        } else {
            entries[out] = entries[i];
            out += 1;
        }
    }
    (out, cmps, sort_bound)
}

/// Deduplicates `entries` using open-addressed scratch hash table `slots`.
/// Returns `(deduped_len, probes)`.
pub fn fused_bucket_hash_dedup(entries: &mut [FusedSlot], slots: &mut [u32]) -> (usize, u64) {
    dedup_hash_table(
        entries,
        slots,
        |e| e.h32,
        |prev, e| {
            if prev.gid1 == e.gid1 && prev.val == e.val {
                prev.mask |= e.mask;
                true
            } else {
                false
            }
        },
    )
}

/// Rehashes occupied entries from `src` into zeroed power-of-two `dst`.
pub fn fused_flat_rehash(src: &[FusedSlot], dst: &mut [FusedSlot]) {
    let dmask = dst.len() - 1;
    for &e in src {
        if e.gid1 == 0 {
            continue;
        }
        let mut j = (du64_pair_hash(e.val, e.gid1 - 1) as usize) & dmask;
        while dst[j].gid1 != 0 {
            j = (j + 1) & dmask;
        }
        dst[j] = e;
    }
}

/// Inserts a new unique entry into a freshly grown flat table `slots`.
#[inline]
pub fn fused_flat_insert_fresh(slots: &mut [FusedSlot], gid: u32, val: u64, mask: u64, h: u64) {
    let mask_cap = slots.len() - 1;
    let mut pos = (h as usize) & mask_cap;
    while slots[pos].gid1 != 0 {
        pos = (pos + 1) & mask_cap;
    }
    slots[pos] = FusedSlot {
        val,
        mask,
        gid1: gid.wrapping_add(1),
        h32: du_pack_h32(h),
    };
}

/// Computes per-bucket capacities and total bucket byte cost when converting a flat table.
pub fn fused_plan_bucket_caps(
    old_slots: &[FusedSlot],
    dir_bytes: u64,
    entry_bytes: u64,
) -> ([usize; FUSED_BUCKETS], u64) {
    let mut counts = [0usize; FUSED_BUCKETS];
    for e in old_slots {
        if e.gid1 != 0 {
            counts[fused_bucket_of_h32(e.h32)] += 1;
        }
    }
    let mut caps = [0usize; FUSED_BUCKETS];
    let mut total_bytes = dir_bytes;
    for i in 0..FUSED_BUCKETS {
        if counts[i] > 0 {
            caps[i] = counts[i].max(FUSED_BUCKET_FIRST_CAP).next_power_of_two();
            total_bytes = total_bytes.saturating_add((caps[i] as u64) * entry_bytes);
        }
    }
    (caps, total_bytes)
}
