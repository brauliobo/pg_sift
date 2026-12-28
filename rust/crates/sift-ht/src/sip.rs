//! Safe Sideways Information Passing (SIP) filter kernels and adaptive probing state machine.
//!
//! Backs `agg_exec_f2_ffi::sip` (`src/agg/planning.h`) with zero `unsafe`, operating directly on
//! `&[u32]` / `&mut [u32]` SBBF block slices and `&mut [u64]` row selection bitmaps.

use sift_sketches::sbbf::{SBBF_BLOCK_BYTES, bit_mask, block_of, blocks_for};

use crate::hash::hash1;

pub(crate) const SIFT_SIP_MIN_BLOCKS: u32 = 32;
pub(crate) const SIFT_SIP_MAX_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const SIFT_SIP_BITS_PER_KEY: u32 = 12;
pub(crate) const SIP_MAX_FPR: f64 = 0.30;
pub(crate) const SIP_BLOOM_RANGE_MAX: u64 = 256;
pub(crate) const SIFT_SIP_EWMA_ALPHA: f64 = 0.25;

pub const SIP_FLAG_READY: u32 = 1 << 0;
pub const SIP_FLAG_EMPTY: u32 = 1 << 1;
pub const SIP_FLAG_HAS_RANGE: u32 = 1 << 2;
pub const SIP_FLAG_HAS_EXACT: u32 = 1 << 3;
pub const SIP_FLAG_HAS_BLOOM: u32 = 1 << 4;
pub(crate) const SIFT_SIP_FLAG_BLOOM_OFF: u32 = 1 << 5;

#[inline]
const fn prev_pow2_u32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

#[inline]
const fn next_pow2_u32(x: u32) -> u32 {
    if x <= 1 {
        1
    } else if x > (1u32 << 31) {
        1u32 << 31
    } else {
        x.next_power_of_two()
    }
}

/// Computes the SIP byte budget for a given `work_mem` in KiB.
#[inline]
pub const fn sip_budget_for_kb(work_mem_kb: u64) -> u64 {
    let eighth = work_mem_kb.saturating_mul(1024) / 8;
    let min_bytes = (SIFT_SIP_MIN_BLOCKS as u64) * (SBBF_BLOCK_BYTES as u64);
    let capped = if eighth > SIFT_SIP_MAX_BYTES {
        SIFT_SIP_MAX_BYTES
    } else {
        eighth
    };
    if capped < min_bytes {
        min_bytes
    } else {
        capped
    }
}

/// Computes the power-of-two SBBF block count for `est_ndv` within `max_bytes`.
#[inline]
pub fn sip_blocks_for(est_ndv: u64, max_bytes: u64) -> u32 {
    let cap_blocks = (max_bytes / SBBF_BLOCK_BYTES as u64)
        .min(1u64 << 31)
        .max(u64::from(SIFT_SIP_MIN_BLOCKS)) as u32;
    let max_blocks = prev_pow2_u32(cap_blocks);
    let want = blocks_for(est_ndv, SIFT_SIP_BITS_PER_KEY);
    let pow2 = if want > (1u32 << 31) {
        1u32 << 31
    } else {
        next_pow2_u32(want)
    };
    pow2.max(SIFT_SIP_MIN_BLOCKS).min(max_blocks)
}

/// Inserts `hash` into an aligned slice of `n_blocks * 8` SBBF `u32` words.
#[inline]
pub fn sbbf_insert_words(blocks: &mut [u32], n_blocks: u32, hash: u64) {
    let base = (block_of(hash, n_blocks) as usize) * 8;
    if base + 8 <= blocks.len() {
        for j in 0..8usize {
            blocks[base + j] |= bit_mask(hash, j);
        }
    }
}

/// Probes `hash` against an aligned slice of `n_blocks * 8` SBBF `u32` words.
#[inline]
pub fn sbbf_probe_words(blocks: &[u32], n_blocks: u32, hash: u64) -> bool {
    let base = (block_of(hash, n_blocks) as usize) * 8;
    if base + 8 > blocks.len() {
        return false;
    }
    for j in 0..8usize {
        if (blocks[base + j] & bit_mask(hash, j)) == 0 {
            return false;
        }
    }
    true
}

/// Measures empirical false-positive rate across `n_blocks` 256-bit SBBF blocks.
pub fn sbbf_measure_fpr(blocks: &[u32], n_blocks: u32) -> f64 {
    if n_blocks == 0 {
        return 1.0;
    }
    let nb = (n_blocks as usize).min(blocks.len() / 8);
    if nb == 0 {
        return 1.0;
    }
    let mut fpr = 0.0f64;
    for chunk in blocks[..nb * 8].chunks_exact(8) {
        let mut p = 1.0f64;
        for &w in chunk {
            p *= f64::from(w.count_ones()) / 32.0;
        }
        fpr += p;
    }
    fpr / (nb as f64)
}

/// Inserts `key` into sorted exact-key buffer `exact_keys[..*n_exact]`.
/// Returns `false` if the exact set overflowed and should be closed.
pub fn exact_keys_insert(exact_keys: &mut [i64], n_exact: &mut u16, key: i64) -> bool {
    let n = usize::from(*n_exact);
    match exact_keys[..n].binary_search(&key) {
        Ok(_) => true,
        Err(pos) => {
            if n == exact_keys.len() {
                return false;
            }
            exact_keys.copy_within(pos..n, pos + 1);
            exact_keys[pos] = key;
            *n_exact += 1;
            true
        }
    }
}

/// Computes finalized `state_flags` for a SIP filter.
#[inline]
pub fn sip_finalize_flags(n_inserted: u64, hash_only: bool, exact_open: bool, fpr: f64) -> u32 {
    let mut flags = SIP_FLAG_READY;
    if n_inserted == 0 {
        flags |= SIP_FLAG_EMPTY;
    } else {
        if !hash_only {
            flags |= SIP_FLAG_HAS_RANGE;
            if exact_open {
                flags |= SIP_FLAG_HAS_EXACT;
            }
        }
        flags |= if fpr <= SIP_MAX_FPR {
            SIP_FLAG_HAS_BLOOM
        } else {
            SIFT_SIP_FLAG_BLOOM_OFF
        };
    }
    flags
}

#[derive(Debug)]
pub struct SipProbeGranuleEvalArgs<'a0, 'a1> {
    pub flags: u32,
    pub hash_only: bool,
    pub min_key: i64,
    pub max_key: i64,
    pub exact_keys: &'a0 [i64],
    pub blocks: &'a1 [u32],
    pub n_blocks: u32,
    pub zmin: i64,
    pub zmax: i64,
}
/// Evaluates whether a granule with zone `[zmin, zmax]` survives a finalized SIP filter.
/// Returns `None` if the filter is not yet ready; `Some(keep)` otherwise.
pub fn sip_probe_granule_eval(
    SipProbeGranuleEvalArgs {
        flags,
        hash_only,
        min_key,
        max_key,
        exact_keys,
        blocks,
        n_blocks,
        zmin,
        zmax,
    }: SipProbeGranuleEvalArgs<'_, '_>,
) -> Option<bool> {
    if (flags & SIP_FLAG_READY) == 0 {
        return None;
    }
    if (flags & SIP_FLAG_EMPTY) != 0 {
        return Some(false);
    }
    if hash_only {
        return Some(true);
    }
    if (flags & SIP_FLAG_HAS_RANGE) != 0 && (zmax < min_key || zmin > max_key) {
        return Some(false);
    }
    if (flags & SIP_FLAG_HAS_EXACT) != 0 {
        let pos = exact_keys.partition_point(|&k| k < zmin);
        let keep = pos < exact_keys.len() && exact_keys[pos] <= zmax;
        return Some(keep);
    }
    let span = (zmax as u64).wrapping_sub(zmin as u64);
    if (flags & SIP_FLAG_HAS_BLOOM) != 0 && span <= SIP_BLOOM_RANGE_MAX {
        for off in 0..=span {
            let k = zmin.wrapping_add(off as i64);
            if sbbf_probe_words(blocks, n_blocks, hash1(k as u64)) {
                return Some(true);
            }
        }
        return Some(false);
    }
    Some(true)
}

/// Counts set bits across `mask`.
#[inline]
pub fn sip_mask_popcount(mask: &[u64]) -> u16 {
    let mut pc = 0u32;
    for &w in mask {
        pc += w.count_ones();
    }
    pc as u16
}

/// Intersects `mask` with `valid` in place and returns the surviving bit count.
#[inline]
pub fn sip_mask_and_valid(mask: &mut [u64], valid: &[u64]) -> u16 {
    let mut pc = 0u32;
    for (mw, &vw) in mask.iter_mut().zip(valid.iter()) {
        *mw &= vw;
        pc += mw.count_ones();
    }
    pc as u16
}

/// Filters active bits in `mask` for rows `0..n` using `keep_row`; returns surviving count.
pub fn sip_filter_bits(mask: &mut [u64], n: usize, mut keep_row: impl FnMut(usize) -> bool) -> u16 {
    let mut left = 0u16;
    for (w, word) in mask.iter_mut().enumerate() {
        let mut bits = *word;
        let mut keep = 0u64;
        while bits != 0 {
            let bit_idx = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit_idx;
            if r < n && keep_row(r) {
                keep |= 1u64 << bit_idx;
                left += 1;
            }
        }
        *word = keep;
    }
    left
}

/// Probes integer values from `val_at` against a finalized SIP filter, updating `mask`.
pub fn sip_probe_ints_mask(
    flags: u32,
    min_key: i64,
    max_key: i64,
    exact_keys: &[i64],
    blocks: &[u32],
    n_blocks: u32,
    mask: &mut [u64],
    n: usize,
    val_at: impl Fn(usize) -> i64,
) -> u16 {
    let has_exact = (flags & SIP_FLAG_HAS_EXACT) != 0;
    let has_bloom = (flags & SIP_FLAG_HAS_BLOOM) != 0;
    sip_filter_bits(mask, n, |r| {
        let val = val_at(r);
        if has_exact {
            exact_keys.binary_search(&val).is_ok()
        } else if val < min_key || val > max_key {
            false
        } else if has_bloom {
            sbbf_probe_words(blocks, n_blocks, hash1(val as u64))
        } else {
            true
        }
    })
}

#[derive(Debug)]
pub struct SipAdaptUpdateBatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub rows_in: u16,
    pub left: u16,
    pub ewma_hit_rate: &'a0 mut f64,
    pub batches_probed: &'a1 mut u32,
    pub reprobing: bool,
    pub reprobe_in: &'a2 mut u32,
    pub reprobe_out: &'a3 mut u32,
    pub vec_disabled: &'a4 mut bool,
    pub granules_skipped_probe: &'a5 mut u32,
    pub auto_disables: &'a6 mut u32,
    pub warmup_batches: u32,
    pub disable_hit_rate: f64,
}
/// Updates EWMA hit rate and returns `true` if adaptive probing just auto-disabled.
pub fn sip_adapt_update_batch(
    SipAdaptUpdateBatchArgs {
        rows_in,
        left,
        ewma_hit_rate,
        batches_probed,
        reprobing,
        reprobe_in,
        reprobe_out,
        vec_disabled,
        granules_skipped_probe,
        auto_disables,
        warmup_batches,
        disable_hit_rate,
    }: SipAdaptUpdateBatchArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let hit = if rows_in > 0 {
        f64::from(left) / f64::from(rows_in)
    } else {
        1.0
    };
    *ewma_hit_rate = if *batches_probed == 0 {
        hit
    } else {
        *ewma_hit_rate + SIFT_SIP_EWMA_ALPHA * (hit - *ewma_hit_rate)
    };
    *batches_probed += 1;
    if reprobing {
        *reprobe_in += u32::from(rows_in);
        *reprobe_out += u32::from(left);
        false
    } else if *batches_probed >= warmup_batches && *ewma_hit_rate > disable_hit_rate {
        *vec_disabled = true;
        *granules_skipped_probe = 0;
        *auto_disables += 1;
        true
    } else {
        false
    }
}

#[derive(Debug)]
pub struct SipAdaptFinishGranuleArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub reprobing: &'a0 mut bool,
    pub reprobe_in: &'a1 mut u32,
    pub reprobe_out: &'a2 mut u32,
    pub vec_disabled: &'a3 mut bool,
    pub ewma_hit_rate: &'a4 mut f64,
    pub auto_reenables: &'a5 mut u32,
    pub granules_skipped_probe: &'a6 mut u32,
    pub reenable_hit_rate: f64,
    pub reprobe_granules: u32,
}
/// Updates adaptive SIP state at granule end; returns `true` if probing just auto-reenabled.
pub fn sip_adapt_finish_granule(
    SipAdaptFinishGranuleArgs {
        reprobing,
        reprobe_in,
        reprobe_out,
        vec_disabled,
        ewma_hit_rate,
        auto_reenables,
        granules_skipped_probe,
        reenable_hit_rate,
        reprobe_granules,
    }: SipAdaptFinishGranuleArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if *reprobing {
        let hit = if *reprobe_in > 0 {
            f64::from(*reprobe_out) / f64::from(*reprobe_in)
        } else {
            1.0
        };
        *reprobing = false;
        *reprobe_in = 0;
        *reprobe_out = 0;
        if hit < reenable_hit_rate {
            *vec_disabled = false;
            *ewma_hit_rate = hit;
            *auto_reenables += 1;
            return true;
        }
        *granules_skipped_probe = 0;
    } else if *vec_disabled {
        *granules_skipped_probe += 1;
        if *granules_skipped_probe >= reprobe_granules {
            *reprobing = true;
        }
    }
    false
}
