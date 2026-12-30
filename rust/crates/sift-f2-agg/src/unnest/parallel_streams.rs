//! Pure safe Rust execution kernels for `src/col/f2/agg/unnest/{par*,two_stream*,arms,dict_map,run,where}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `mul_add`, zero host callbacks.

use sift_f2_agg_helpers::fmix64;

/// Re-export helper module internally without extra crates.
mod sift_f2_agg_helpers {
    pub use sift_abi::hash::SIFT_FIB64;

    #[inline]
    pub const fn fmix64(mut x: u64) -> u64 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    pub use sift_abi::hash::hash_combine64 as fold64;
}

pub use sift_f2_agg_helpers::{SIFT_FIB64, fold64};

/// SplitMix64 step matching `sift_two_stream_mix64` (`two_stream_par.h`).
#[inline]
pub const fn two_stream_mix64(x: u64) -> u64 {
    fmix64(x.wrapping_add(SIFT_FIB64))
}

/// Tests bit `i` in `mask` (returns `true` if `mask` is empty/None-represented).
#[inline]
pub(crate) fn bit_at(mask: Option<&[u64]>, i: usize) -> bool {
    match mask {
        None => true,
        Some(m) => ((m[i >> 6] >> (i & 63)) & 1) != 0,
    }
}

/// Copies `n` bits starting at bit offset `from` in `src` into bit offset 0 of `dst`,
/// masking any trailing bits past `n` and zeroing `dst[words]` (`copy_bits` in `unnest/par.c`).
pub fn copy_bits_shifted(dst: &mut [u64], src: &[u64], from: usize, n: usize) {
    if n == 0 {
        if !dst.is_empty() {
            dst[0] = 0;
        }
        return;
    }
    let words = n.div_ceil(64);
    let shift = from & 63;
    let src_base = from >> 6;
    let last = ((from + n - 1) >> 6) - src_base;
    for w in 0..words {
        let lo = src[src_base + w] >> shift;
        let hi = if shift != 0 && w < last {
            src[src_base + w + 1] << (64 - shift)
        } else {
            0
        };
        dst[w] = lo | hi;
    }
    if (n & 63) != 0 {
        dst[words - 1] &= (1u64 << (n & 63)) - 1;
    }
    if words < dst.len() {
        dst[words] = 0;
    }
}

/// Fills `dst` with `n` validity bits from `src` (or all-ones when `all_valid` or `src` is `None`).
pub fn copy_valid_bits(
    dst: &mut [u64],
    src: Option<&[u64]>,
    all_valid: bool,
    from: usize,
    n: usize,
) {
    if n == 0 {
        if !dst.is_empty() {
            dst[0] = 0;
        }
        return;
    }
    if all_valid || src.is_none() {
        let words = n.div_ceil(64);
        for slot in dst.iter_mut().take(words) {
            *slot = u64::MAX;
        }
        if (n & 63) != 0 {
            dst[n >> 6] = (1u64 << (n & 63)) - 1;
        }
        if words < dst.len() {
            dst[words] = 0;
        }
    } else if let Some(s) = src {
        copy_bits_shifted(dst, s, from, n);
    }
}

#[derive(Debug)]
pub struct ParThreadsFitArgs<'a0, 'a1> {
    pub nthreads: i32,
    pub work_mem_kb: u64,
    pub nk: i32,
    pub nsum: i32,
    pub strs_mask: u64,
    pub col_widths: &'a0 [usize],
    pub elem_widths: &'a1 [usize],
    pub eused: u32,
    pub un_par_slot_size: usize,
}
/// Computes thread count and per-thread state/sink byte budgets (`threads_fit` in `unnest/par.c`).
pub fn par_threads_fit(
    ParThreadsFitArgs {
        nthreads,
        work_mem_kb,
        nk,
        nsum,
        strs_mask,
        col_widths,
        elem_widths,
        eused,
        un_par_slot_size,
    }: ParThreadsFitArgs<'_, '_>,
) -> Option<(i32, usize, usize)> {
    const SCRATCH_BYTES: u64 = 64 << 10;
    const STATE_BYTES: u64 = 4 << 20;
    const WORK_BYTES: u64 = 1 << 20;
    const SINK_BYTES: u64 = 1 << 20;
    const CHUNK_STR_BYTES: u64 = 1 << 20;
    const VEC_LEN: u64 = 2048;
    const VEC_PAD: u64 = 64;
    const UN_CHUNK_ELEMS: u64 = 16384;
    const UN_PAIRS_MAX: u64 = 16384;

    let words = UN_PAIRS_MAX * 8 * (nk.max(0) as u64 + nsum.max(0) as u64)
        + u64::from(strs_mask.count_ones()) * UN_PAIRS_MAX * 28;
    let mut slot = un_par_slot_size as u64 + CHUNK_STR_BYTES + UN_CHUNK_ELEMS / 8;
    for &w in col_widths {
        slot += VEC_LEN * (w as u64) + VEC_LEN / 8 + VEC_PAD;
    }
    for (i, &w) in elem_widths.iter().enumerate() {
        if ((eused >> i) & 1) != 0 {
            slot += UN_CHUNK_ELEMS * (w as u64) + UN_CHUNK_ELEMS / 8 + VEC_PAD;
        }
    }
    let fixed = SCRATCH_BYTES + WORK_BYTES + words + 2 * slot;
    let budget = work_mem_kb * 1024 * 3 / 4;
    let fit = (nthreads.max(0) as u64).min(budget / (fixed + STATE_BYTES + SINK_BYTES)) as i32;
    if fit < 2 {
        return None;
    }
    let share = budget / (fit as u64) - fixed;
    Some((fit, (share * 5 / 6) as usize, (share / 6) as usize))
}

/// Hashes a masked word key (`hash_words_key` in `unnest/two_stream_par_fold.c`).
#[inline]
pub fn hash_words_key(key: &[i64], valid: u32, compare: u32) -> u64 {
    let mut h = two_stream_mix64(u64::from(valid));
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        h ^= two_stream_mix64((key[k] as u64).wrapping_add((k as u64).wrapping_mul(SIFT_FIB64)));
        m &= m - 1;
    }
    h
}

/// Compares two word keys on bit positions in `compare` (`sift_two_stream_words_eq`).
#[inline]
pub fn words_equal_mask(a: &[i64], b: &[i64], compare: u32) -> bool {
    let mut m = compare;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        if a[k] != b[k] {
            return false;
        }
        m &= m - 1;
    }
    true
}

/// Hashes an outer group key vector (`key_hash_words` in `unnest/two_stream_outer.c`).
#[inline]
pub fn outer_key_hash_words(nkeys: usize, vals: &[i64], valid: u32) -> u64 {
    let mut hash = 0u64;
    for (k, &v) in vals.iter().enumerate().take(nkeys) {
        let w = if ((valid >> k) & 1) != 0 {
            v as u64
        } else {
            SIFT_FIB64
        };
        hash = fold64(hash, w);
    }
    fmix64(hash)
}

/// Computes open-addressing distinct-value slot hash (`save_distinct` in `two_stream_outer.c`).
#[inline]
pub const fn outer_distinct_hash(group: usize, agg: usize, value: u64) -> u32 {
    fmix64(fold64((group * 32 + agg) as u64, value)) as u32
}

#[derive(Debug)]
pub struct ApplyTwoCovDatesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub mask: &'a0 mut [u64],
    pub words: usize,
    pub is_i32: bool,
    pub dates_i32: &'a1 [i32],
    pub dates_i64: &'a2 [i64],
    pub date_valid: Option<&'a3 [u64]>,
    pub day_lo: &'a4 [i32],
    pub day_hi: &'a5 [i32],
}
/// Filters `mask` in place by clearing rows whose date falls in any covered `[day_lo[i], day_hi[i]]`
/// (`sift_f2_unnest_apply_two_cov_mask`). Returns `true` if any active bit remains.
pub fn apply_two_cov_dates(
    ApplyTwoCovDatesArgs {
        mask,
        words,
        is_i32,
        dates_i32,
        dates_i64,
        date_valid,
        day_lo,
        day_hi,
    }: ApplyTwoCovDatesArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    let mut any = 0u64;
    for (w, slot) in mask.iter_mut().enumerate().take(words) {
        let mut bits = *slot;
        let mut m = bits;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            let r = w * 64 + bit;
            m &= m - 1;
            if !bit_at(date_valid, r) {
                continue;
            }
            let d = if is_i32 {
                i64::from(dates_i32[r])
            } else {
                dates_i64[r]
            };
            for (&lo, &hi) in day_lo.iter().zip(day_hi.iter()) {
                if d >= i64::from(lo) && d <= i64::from(hi) {
                    bits &= !(1u64 << bit);
                    break;
                }
            }
        }
        *slot = bits;
        any |= bits;
    }
    any != 0
}

/// Computes the tight active element range `[lo, hi)` covered by rows in `mask & doc_valid`
/// (`active_elem_span` in `unnest/run.c`).
pub fn active_elem_span(
    n_parents: usize,
    offsets: &[u32],
    mask: &[u64],
    doc_valid: Option<&[u64]>,
) -> Option<(u32, u32)> {
    let words = n_parents.div_ceil(64);
    let mut found = false;
    let mut lo = 0u32;
    let mut hi = 0u32;
    for w in 0..words {
        let dv = doc_valid.map_or(u64::MAX, |d| d[w]);
        let bits = mask[w] & dv;
        if bits == 0 {
            continue;
        }
        if !found {
            lo = offsets[w * 64 + bits.trailing_zeros() as usize];
            found = true;
        }
        hi = offsets[w * 64 + (63 - bits.leading_zeros() as usize) + 1];
    }
    if found && lo < hi {
        Some((lo, hi))
    } else {
        None
    }
}

/// Hash set of `(part_gen, granule)` pairs served by per-arm map preagg (`ArmGranSet` in `arms.c`).
#[derive(Clone, Debug, Default)]
pub struct ArmGranSet {
    slots: Vec<(u64, u32, bool)>,
    count: usize,
}

impl ArmGranSet {
    #[inline]
    fn hash(gen_id: u64, g: u32) -> usize {
        let mut h = gen_id ^ u64::from(g).wrapping_mul(SIFT_FIB64);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h as u32 as usize
    }

    pub fn insert(&mut self, gen_id: u64, g: u32) {
        if self.count * 2 >= self.slots.len() {
            let ncap = if self.slots.is_empty() {
                64
            } else {
                self.slots.len() * 2
            };
            let mut nslots = vec![(0u64, 0u32, false); ncap];
            let nmask = ncap - 1;
            for &(og, ogr, used) in &self.slots {
                if !used {
                    continue;
                }
                let mut pos = Self::hash(og, ogr) & nmask;
                while nslots[pos].2 {
                    pos = (pos + 1) & nmask;
                }
                nslots[pos] = (og, ogr, true);
            }
            self.slots = nslots;
        }
        let mask = self.slots.len() - 1;
        let mut pos = Self::hash(gen_id, g) & mask;
        while self.slots[pos].2 {
            if self.slots[pos].0 == gen_id && self.slots[pos].1 == g {
                return;
            }
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = (gen_id, g, true);
        self.count += 1;
    }

    pub fn contains(&self, gen_id: u64, g: u32) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        let mask = self.slots.len() - 1;
        let mut pos = Self::hash(gen_id, g) & mask;
        while self.slots[pos].2 {
            if self.slots[pos].0 == gen_id && self.slots[pos].1 == g {
                return true;
            }
            pos = (pos + 1) & mask;
        }
        false
    }
}

/// Checks if `gen_id` appears in ascending sorted `gens` (`arm_gen_in_list` in `arms.c`).
#[inline]
pub fn sorted_u64_contains(gens: &[u64], gen_id: u64) -> bool {
    gens.binary_search(&gen_id).is_ok()
}

/// Intersects sorted `u64` generation slices across all non-alone arms (`arms.c`).
pub fn intersect_skip_gens(first: &[u64], others: &[&[u64]]) -> Vec<u64> {
    let out: Vec<_> = (first)
        .into_iter()
        .filter_map(|&g| (others.iter().all(|list| sorted_u64_contains(list, g))).then(|| g))
        .collect();
    out
}

/// Two-stream parallel slot/thread count budgeting (`sift_two_stream_par_new`).
pub fn two_stream_par_budget(
    available_threads: i32,
    mem_bytes: u64,
    stream_par_sz: u64,
    per_batch_base: u64,
    worker_bytes: u64,
    partial_bytes: u64,
    max_slots: i32,
) -> Option<(i32, i32, bool)> {
    if available_threads < 2 || mem_bytes < stream_par_sz + 3 * per_batch_base + 2 * worker_bytes {
        return None;
    }
    let use_partial = partial_bytes > 0
        && mem_bytes >= stream_par_sz + 3 * (per_batch_base + partial_bytes) + 2 * worker_bytes;
    let per_batch = per_batch_base + if use_partial { partial_bytes } else { 0 };
    let max_bufs = (mem_bytes - stream_par_sz - 2 * worker_bytes) / per_batch;
    if max_bufs < 2 {
        return None;
    }
    let slots = ((available_threads * 2).min(max_slots) as u64).min(max_bufs - 1) as i32;
    let threads = (available_threads.min(slots + 1) as u64)
        .min((mem_bytes - stream_par_sz - (slots as u64 + 1) * per_batch) / worker_bytes)
        as i32;
    if slots < 2 || threads < 2 {
        return None;
    }
    Some((slots, threads, use_partial))
}
