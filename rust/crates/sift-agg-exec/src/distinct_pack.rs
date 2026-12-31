//! Pure-Rust exact-distinct key zero-compression, partition planning, and
//! stats types (`#![forbid(unsafe_code)]`).

pub const DIST_NO_PART: u32 = u32::MAX;
pub const DIST_MIN_CAP: usize = 256;
pub const DIST_MIN_BUDGET: u64 = 32 * 1024;
pub const DIST_RESET_CAP: usize = 4096;
pub const DIST_PACK_MAX: usize = 254;
pub const DIST_SORT_EXTRA: u64 = 4 + 8 + 4;
pub const SIFT_DISTINCT_MAX_LEVEL: u32 = 6;
pub const DIST_ARENA_LIMIT: usize = u32::MAX as usize;

/// Checked `(offset, len1)` for appending `key_len` bytes to a distinct arena of `arena_len` bytes
/// with cap `limit` (at most [`DIST_ARENA_LIMIT`]). Returns `None` if the offset or end would overflow.
#[inline]
pub fn dist_arena_place(arena_len: usize, key_len: usize, limit: usize) -> Option<(u32, core::num::NonZeroU32)> {
    let cap = limit.min(DIST_ARENA_LIMIT);
    let end = arena_len.checked_add(key_len)?;
    if end > cap {
        return None;
    }
    let off = u32::try_from(arena_len).ok()?;
    let len1 = u32::try_from(key_len).ok()?.checked_add(1).and_then(core::num::NonZeroU32::new)?;
    Some((off, len1))
}

/// Pure mirror of `SiftDistinctStats` (`src/agg/accumulator.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DistinctFullStats {
    pub adds: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub max_level: u32,
    pub peak_bytes: u64,
}

#[inline]
pub const fn spill_part_of(h: u64, nparts: u32) -> u32 {
    ((h >> 32) as u32) & (nparts - 1)
}

#[inline]
pub fn dist_group_bytes(key: &[u8]) -> usize {
    if key.len() < 4 {
        return 0;
    }
    4 + u32::from_ne_bytes([key[0], key[1], key[2], key[3]]) as usize
}

/// Bitmask-compresses non-zero bytes of `input` into `out`.
pub fn dist_pack(out: &mut Vec<u8>, input: &[u8]) {
    let n = input.len();
    out.clear();
    if n > DIST_PACK_MAX {
        out.push(u8::MAX);
        out.extend_from_slice(input);
        return;
    }
    out.resize(1 + n.div_ceil(8), 0);
    out[0] = n as u8;
    for (i, &b) in input.iter().enumerate() {
        if b != 0 {
            out[1 + i / 8] |= 1u8 << (i % 8);
            out.push(b);
        }
    }
}

/// Unpacks a zero-compressed key produced by [`dist_pack`].
pub fn dist_unpack<'a>(input: &'a [u8], scratch: &'a mut [u8; DIST_PACK_MAX]) -> &'a [u8] {
    if input[0] == u8::MAX {
        return &input[1..];
    }
    let n = usize::from(input[0]);
    let mut o = 1 + n.div_ceil(8);
    scratch[..n].fill(0);
    for i in 0..n {
        if (input[1 + i / 8] & (1u8 << (i % 8))) != 0 {
            scratch[i] = input[o];
            o += 1;
        }
    }
    &scratch[..n]
}

/// Plans power-of-two spill fanout within `budget` and `max_parts`.
pub fn plan_distinct_nparts(budget: u64, max_parts: u32) -> u32 {
    if max_parts < 2 {
        return max_parts;
    }
    let mut n = if budget <= 64 * 1024 || max_parts < 4 { 2 } else { 4 };
    let usable = budget - budget.div_ceil(4);
    while n <= max_parts / 2 {
        let next = u64::from(n) * 2;
        if next * 2 * 8192 > budget || next * 8192 + 4 * 8200 > usable {
            break;
        }
        n *= 2;
    }
    n
}

#[inline]
pub fn slot_is_valued_bits(value_slots: &[u64], slot: u32) -> bool {
    let w = (slot >> 6) as usize;
    w < value_slots.len() && ((value_slots[w] >> (slot & 63)) & 1) != 0
}
