use crate::wire::fmix64;

/// Number of 8-bit HyperLogLog registers (`P1_HLL_REGS`, stored in `[u64; 64]`).
pub(crate) const P1_HLL_REGS: usize = 512;

/// Number of fast MRU/direct-mapped string slots (`P1_FAST_SLOTS`).
pub const P1_FAST_SLOTS: usize = 512;

/// Fast xorshift64 PRNG matching `xorshift64` in `p1_summary.c`.
#[inline]
pub fn xorshift64(s: &mut u64) -> u64 {
    let mut x = *s;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15u64;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

/// Inserts a 64-bit hash into a 512-register packed `[u64; 64]` HyperLogLog sketch
/// (little-endian byte order matching C's `(uint8 *) hll`).
#[inline]
pub fn hll_add(hll: &mut [u64; 64], h: u64) {
    let idx = (h >> 55) as usize;
    let v = (h << 9) | (1u64 << 8);
    let rank = (v.leading_zeros() + 1) as u8;
    let word = idx >> 3;
    let shift = (idx & 7) << 3;
    let cur = ((hll[word] >> shift) & 0xFF) as u8;
    if rank > cur {
        hll[word] = (hll[word] & !(0xFFu64 << shift)) | ((rank as u64) << shift);
    }
}

/// Estimates distinct count from a 512-register packed `[u64; 64]` HLL sketch.
pub fn hll_estimate(hll: &[u64; 64]) -> u64 {
    let m = P1_HLL_REGS as f64;
    let mut sum = 0.0f64;
    let mut zeros = 0i32;
    for &w in hll {
        for byte_idx in 0..8 {
            let r = ((w >> (byte_idx * 8)) & 0xFF) as u8;
            sum += (-(r as f64)).exp2();
            if r == 0 {
                zeros += 1;
            }
        }
    }
    let mut e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
    if e <= 2.5 * m && zeros > 0 {
        e = m * (m / (zeros as f64)).ln();
    }
    (e + 0.5) as u64
}

/// Computes the 9-bit fast string cache slot index (`p1_fast_str_slot`).
#[inline]
pub fn fast_str_slot(s: &[u8]) -> usize {
    let len = s.len() as u32;
    let mut h = len.wrapping_mul(2_654_435_761);
    if s.len() >= 4 {
        let a = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
        let tail = s.len() - 4;
        let b = u32::from_ne_bytes([s[tail], s[tail + 1], s[tail + 2], s[tail + 3]]);
        h ^= a.wrapping_mul(2_246_822_519) ^ b.wrapping_mul(3_266_489_917);
    } else if !s.is_empty() {
        let b0 = s[0] as u32;
        let bm = s[s.len() >> 1] as u32;
        let bl = s[s.len() - 1] as u32;
        h ^= (b0 << 16) | (bm << 8) | bl;
    }
    ((h ^ (h >> 16)) as usize) & (P1_FAST_SLOTS - 1)
}

/// Returns `true` if any tag byte in `tags` is non-zero.
#[inline]
pub fn tags_have_exc(tags: &[u8]) -> bool {
    tags.iter().any(|&t| t != 0)
}

/// Scans `nv` rows to update `any_present` / `any_absent` key-presence flags.
pub fn scan_key_presence(
    isnull: Option<&[bool]>,
    tags: Option<&[u8]>,
    nv: usize,
    any_present: &mut bool,
    any_absent: &mut bool,
) {
    if *any_present && *any_absent {
        return;
    }
    for i in 0..nv {
        let is_n = isnull.is_some_and(|nu| nu[i]);
        let t = tags.map_or(0, |tg| tg[i]);
        let kp = sift_granule::key_row_present(is_n, t);
        *any_present |= kp;
        *any_absent |= !kp;
        if *any_present && *any_absent {
            break;
        }
    }
}

/// Observes a slice of integer column values, updating min/max, non-null count,
/// HLL sketch, and optional exact-cardinality set via `on_seen`.
pub fn observe_int_col(
    vals: &[i64],
    isnull: Option<&[bool]>,
    nv: usize,
    non_null_count: &mut u64,
    has_int_range: &mut bool,
    int_min: &mut i64,
    int_max: &mut i64,
    hll: &mut [u64; 64],
    mut on_seen: impl FnMut(i64),
) {
    let step = if nv > 2048 { (nv / 256) as u32 } else { 1 };
    let mut hll_cd = 0u32;
    for (i, &v) in vals.iter().take(nv).enumerate() {
        if isnull.is_some_and(|nu| nu[i]) {
            continue;
        }
        *non_null_count += 1;
        if !*has_int_range {
            *int_min = v;
            *int_max = v;
            *has_int_range = true;
        } else {
            if v < *int_min {
                *int_min = v;
            }
            if v > *int_max {
                *int_max = v;
            }
        }
        on_seen(v);
        if hll_cd == 0 {
            hll_add(hll, fmix64(v as u64));
            hll_cd = step;
        }
        hll_cd -= 1;
    }
}

#[derive(Debug)]
pub struct ObserveF8ReservoirArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub vals: &'a0 [f64],
    pub isnull: Option<&'a1 [bool]>,
    pub nv: usize,
    pub samp: &'a2 mut [f64],
    pub nsamples: &'a3 mut u32,
    pub sample_cap: u32,
    pub seen: &'a4 mut u64,
    pub non_null_count: &'a5 mut u64,
    pub prng: &'a6 mut u64,
}
/// Observes a slice of float8 values into a reservoir sample buffer.
pub fn observe_f8_reservoir(
    ObserveF8ReservoirArgs {
        vals,
        isnull,
        nv,
        samp,
        nsamples,
        sample_cap,
        seen,
        non_null_count,
        prng,
    }: ObserveF8ReservoirArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    let step = (nv / 64).max(1);
    let mut i = 0usize;
    while i < nv {
        if !isnull.is_some_and(|nu| nu[i]) {
            let v = vals[i];
            *non_null_count += step as u64;
            *seen += 1;
            if *nsamples < sample_cap {
                let pos = *nsamples as usize;
                *nsamples += 1;
                if pos < samp.len() {
                    samp[pos] = v;
                }
            } else if *nsamples > 0 {
                let j = xorshift64(prng) % *seen;
                if j < *nsamples as u64 && (j as usize) < samp.len() {
                    samp[j as usize] = v;
                }
            }
        }
        i += step;
    }
}

/// Linear-probing lookup in a `-1`-terminated `i32` dictionary hash table.
pub fn dict_hash_lookup(
    slots: &[i32],
    mask: u32,
    hash: u32,
    mut matches_id: impl FnMut(usize) -> bool,
) -> Option<u32> {
    if slots.is_empty() {
        return None;
    }
    let mut at = hash & mask;
    while slots[at as usize] >= 0 {
        let id = slots[at as usize] as usize;
        if matches_id(id) {
            return Some(id as u32);
        }
        at = (at + 1) & mask;
    }
    None
}
