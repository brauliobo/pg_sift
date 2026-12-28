//! Safe spill partitioning, memory accounting, and record header/order helpers.

use core::cmp::Ordering;
use sift_abi::hash::SIFT_FIB64;

use sift_abi::hash::fmix64;

pub(crate) const SPILL_PART_BITS: u32 = 8;
pub const SPILL_PARTS_MAX: usize = 1 << SPILL_PART_BITS;
pub(crate) const SIFT_SPILL_STAGE_BYTES: u64 = 32 * 1024;
pub const SPILL_DEPTH_MAX: usize = 8;
pub(crate) const SPILL_BLCKSZ: u64 = 8192;
pub(crate) const SPILL_MEM_EXACT_BLOCK: u64 = 2048;
pub(crate) const SPILL_STAGE_MIN: u64 = 2 * SPILL_BLCKSZ;
pub const SPILL_FILE_BYTES: u64 = SPILL_BLCKSZ + SPILL_MEM_EXACT_BLOCK;
const LEVEL_SHIFT: [u32; 4] = [64 - SPILL_PART_BITS, 40, 32, 24];

/// Largest power of two `<= x` (or `0` when `x == 0`).
#[inline]
pub const fn prev_power2_u32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

/// Computes root partition count for `budget` bytes.
#[inline]
pub const fn spill_root_partitions(budget: u64) -> u32 {
    let staged = (budget / 2) / SPILL_STAGE_MIN;
    let mut files = budget / SPILL_FILE_BYTES;
    if files > 32 {
        files = 32;
    }
    let choices = if staged < 64 { files } else { staged };
    let clamped = if choices > SPILL_PARTS_MAX as u64 {
        SPILL_PARTS_MAX as u64
    } else if choices < 1 {
        1
    } else {
        choices
    };
    prev_power2_u32(clamped as u32)
}

/// Computes per-partition staging buffer cap in bytes.
#[inline]
pub const fn spill_stage_cap_bytes(budget: u64, nparts: u32) -> u32 {
    let per = budget / 2 / nparts as u64;
    if per < SIFT_SPILL_STAGE_BYTES {
        per as u32
    } else {
        SIFT_SPILL_STAGE_BYTES as u32
    }
}

/// Computes recursive split fan-out for `depth`, `budget`, and `open_bytes`.
#[inline]
pub fn spill_split_partitions(depth: u32, budget: u64, open_bytes: u64) -> u32 {
    if depth == 0 {
        return 16;
    }
    let fit = budget.saturating_sub(open_bytes) / 2 / SPILL_FILE_BYTES;
    prev_power2_u32(fit.clamp(4, 16) as u32)
}

/// Maps `(hash, depth)` to a partition index in `0..nparts`.
#[inline]
pub fn spill_part_of(hash: u64, depth: u8, nparts: u32) -> usize {
    let d = depth as usize;
    let bits = if d < LEVEL_SHIFT.len() {
        hash >> LEVEL_SHIFT[d]
    } else {
        fmix64(hash.wrapping_add((depth as u64).wrapping_mul(SIFT_FIB64)))
    };
    ((bits as u32) & (nparts - 1)) as usize
}

/// Reads native-endian record length at offset 0 of a spill record header.
#[inline]
pub fn spill_rec_len(rec: &[u8]) -> u32 {
    u32::from_ne_bytes([rec[0], rec[1], rec[2], rec[3]])
}

/// Reads native-endian record hash at offset 8 of a spill record header.
#[inline]
pub fn spill_rec_hash(rec: &[u8]) -> u64 {
    u64::from_ne_bytes([
        rec[8], rec[9], rec[10], rec[11], rec[12], rec[13], rec[14], rec[15],
    ])
}

#[derive(Debug)]
pub struct SpillHtPeakBytesArgs {
    pub slot_size: u64,
    pub capacity: u32,
    pub count: u32,
    pub grow_at: u32,
    pub ext_cap: u32,
    pub ext_stride: u32,
    pub arena_cap: u64,
    pub inline_ext: bool,
}
/// Estimates peak memory bytes of a salted hash table including imminent growth.
#[inline]
pub fn spill_ht_peak_bytes(
    SpillHtPeakBytesArgs {
        slot_size,
        capacity,
        count,
        grow_at,
        ext_cap,
        ext_stride,
        arena_cap,
        inline_ext,
    }: SpillHtPeakBytesArgs,
) -> u64 {
    let slot_unit = slot_size + 1;
    let mut bytes =
        u64::from(capacity) * slot_unit + u64::from(ext_cap) * u64::from(ext_stride) + arena_cap;
    if count.saturating_add(64) > grow_at {
        bytes += 2 * u64::from(capacity) * slot_unit;
    }
    if !inline_ext && count.saturating_add(64) > ext_cap {
        bytes += 2 * u64::from(ext_cap) * u64::from(ext_stride);
    }
    bytes
}

#[derive(Debug)]
pub struct SpillOrderKeyCmpArgs<'a0, 'a1, 'a2, 'a3> {
    pub a_nulls: u64,
    pub a_key: &'a0 [u8],
    pub a_kind: u32,
    pub a_val: &'a1 [u8],
    pub b_nulls: u64,
    pub b_key: &'a2 [u8],
    pub b_kind: u32,
    pub b_val: &'a3 [u8],
}
/// Compares two distinct-spill order keys `(nulls, key, kind, value)`.
#[inline]
pub fn spill_order_key_cmp(
    SpillOrderKeyCmpArgs {
        a_nulls,
        a_key,
        a_kind,
        a_val,
        b_nulls,
        b_key,
        b_kind,
        b_val,
    }: SpillOrderKeyCmpArgs<'_, '_, '_, '_>,
) -> i32 {
    let ord = a_nulls
        .cmp(&b_nulls)
        .then_with(|| a_key.cmp(b_key))
        .then_with(|| a_kind.cmp(&b_kind))
        .then_with(|| a_val.cmp(b_val));
    match ord {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}
