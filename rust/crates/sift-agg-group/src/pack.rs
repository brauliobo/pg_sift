//! Fixed-width inline key packing (`PackSpec`, up to 12 bytes into `InlineKey16`)
//! and canonical wide-key encoding/decoding for arbitrary multi-column keys.
//!
//! Mirrors `src/agg/group/ffi.h` and `src/agg/group/fast.c`.

/// Maximum total packed byte width fitting in `InlineKey16` alongside null bits (`SIFT_PACK_MAX_BYTES`).
pub(crate) const PACK_MAX_BYTES: usize = 12;
/// Maximum number of keys in a single `PackSpec` (`SIFT_PACK_MAX_KEYS`).
pub const PACK_MAX_KEYS: usize = 12;

/// Plans fixed-width inline key packing (`sift_pack_plan`), writing `shift[i]` offsets.
/// Returns `true` when all `nk` keys (`2..=PACK_MAX_KEYS`) fit in `<= PACK_MAX_BYTES`.
#[must_use]
pub fn inline_pack_plan(widths: &[u8], shifts_out: &mut [u8]) -> bool {
    let nk = widths.len();
    if !(2..=PACK_MAX_KEYS).contains(&nk) {
        return false;
    }
    let mut at = 0usize;
    for (i, &w) in widths.iter().enumerate() {
        if !matches!(w, 1 | 2 | 4 | 8) {
            return false;
        }
        shifts_out[i] = (at * 8) as u8;
        at += usize::from(w);
    }
    at <= PACK_MAX_BYTES
}

/// Packs one tuple of integer keys into a 16-byte inline key (`[u64; 2]`) and returns `(u64s, hash)`.
#[must_use]
pub fn inline_pack_key(widths: &[u8], shifts: &[u8], vals: &[i64], nulls: u64) -> ([u64; 2], u64) {
    let mut v = 0u128;
    for i in 0..vals.len() {
        if ((nulls >> i) & 1) == 0 {
            let w = widths[i];
            let m = if w == 8 {
                u64::MAX
            } else {
                (1u64 << (u32::from(w) * 8)) - 1
            };
            v |= u128::from((vals[i] as u64) & m) << u32::from(shifts[i]);
        }
    }
    let u64s = [v as u64, u64::from((v >> 64) as u32) | (nulls << 32)];
    let h = sift_ht::hash::hash1(u64s[0] ^ sift_ht::hash::hash1(u64s[1]));
    (u64s, h)
}

/// Extracts key `idx` from a packed 16-byte inline key; returns `None` if NULL.
#[inline]
#[must_use]
pub const fn inline_pack_get(
    width: u8,
    shift: u8,
    signed: bool,
    u64s: [u64; 2],
    idx: usize,
) -> Option<i64> {
    if ((u64s[1] >> (32 + idx)) & 1) != 0 {
        return None;
    }
    let v = ((u64s[1] as u32 as u128) << 64) | (u64s[0] as u128);
    let bits = (width as u32) * 8;
    let mut u = (v >> (shift as u32)) as u64;
    if bits < 64 {
        let mask = (1u64 << bits) - 1;
        u &= mask;
        if signed && ((u >> (bits - 1)) & 1) != 0 {
            u |= !mask;
        }
    }
    Some(u as i64)
}
