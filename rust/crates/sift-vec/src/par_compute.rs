//! Safe compute-thread sizing, bitmap slicing, comparison, and projection-bound helpers.

use core::mem::size_of;

use crate::{VEC_LEN, VEC_WORDS};

pub const PAR_CMP_LT: u32 = 2;
pub const PAR_CMP_LE: u32 = 3;
pub const PAR_CMP_GT: u32 = 4;
pub const PAR_CMP_GE: u32 = 5;

pub(crate) const SIFT_PAR_GROUP_ARENA_MAX: usize = (u32::MAX as usize - 8) & !63;
const WORK_BYTES: u64 = 4 << 20;
const STATE_MIN_PIN: u64 = 8 << 20;
const SINK_MIN_BYTES: u64 = 1 << 20;

/// Arena sizing result for parallel compute threads (`ParSizes` in `src/agg/par/ffi.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ParArenaSizes {
    pub scratch: usize,
    pub work: usize,
    pub state_min: usize,
    pub state_want: usize,
}

/// Builds a validity bitmap from `isnull[0..cnt]`, returning `true` if any row is NULL.
pub fn pack_valid_from_isnull(isnull: &[bool], valid: &mut [u64]) -> bool {
    valid.fill(0);
    let mut has_null = false;
    for (k, &is_null) in isnull.iter().enumerate() {
        valid[k >> 6] |= u64::from(!is_null) << (k & 63);
        has_null |= is_null;
    }
    has_null
}

/// Slices `active[woff..woff + words]` into `dst_mask` for `cnt` rows; returns `n_active`.
pub fn slice_active_mask(
    active: &[u64],
    at: usize,
    cnt: usize,
    dst_mask: &mut [u64; VEC_WORDS],
) -> u16 {
    let c = cnt.min(VEC_LEN);
    let words = c.div_ceil(64);
    let woff = at / 64;
    *dst_mask = [0u64; VEC_WORDS];
    for (w, dst) in dst_mask.iter_mut().enumerate().take(words) {
        *dst = active.get(woff + w).copied().unwrap_or(0);
    }
    if (c & 63) != 0 && words > 0 {
        dst_mask[words - 1] &= (1u64 << (c & 63)) - 1;
    }
    let mut na = 0u32;
    for &w in dst_mask.iter().take(words) {
        na += w.count_ones();
    }
    na as u16
}

/// Commutes a `SiftCmpOp` code.
#[inline]
pub const fn par_cmp_commute(op: u32) -> u32 {
    match op {
        PAR_CMP_LT => PAR_CMP_GT,
        PAR_CMP_LE => PAR_CMP_GE,
        PAR_CMP_GT => PAR_CMP_LT,
        PAR_CMP_GE => PAR_CMP_LE,
        _ => op,
    }
}

/// Computes largest thread count in `[2, max_threads]` that fits `pinrun` arenas.
#[inline]
pub fn pin_fit_threads(thread_hash_bytes_1: u64, scratch_bytes: usize, max_threads: i32) -> i32 {
    if max_threads < 2 {
        return 0;
    }
    let min_per = scratch_bytes as u64 + WORK_BYTES + STATE_MIN_PIN + SINK_MIN_BYTES;
    (thread_hash_bytes_1 / min_per).min(max_threads as u64) as i32
}

/// Computes per-thread `(state, sink)` arena sizes for `pinrun`, or `None` if budget is too small.
pub fn pin_arenas_fit(
    per_thread_bytes: u64,
    has_strs: bool,
    words: u32,
    rows: u64,
    out_rec: u64,
    scratch_bytes: usize,
    nthreads: i32,
) -> Option<(usize, usize)> {
    let rec = if has_strs {
        64u64
    } else if words <= 1 {
        8u64
    } else {
        8u64 * u64::from(words.next_power_of_two())
    };
    let fixed = scratch_bytes as u64 + WORK_BYTES;
    if per_thread_bytes < fixed + STATE_MIN_PIN + SINK_MIN_BYTES {
        return None;
    }
    let share = per_thread_bytes - fixed;
    let nt = nthreads.max(1) as u64;
    let state = ((4 * rec * rows / nt)
        .min(share * 5 / 6)
        .min(SIFT_PAR_GROUP_ARENA_MAX as u64))
    .max(STATE_MIN_PIN);
    let sink = ((2 * out_rec * rows / nt).min((share / 6).min(share - state))).max(SINK_MIN_BYTES);
    Some((state as usize, sink as usize))
}

/// Checks whether `sz` fits in `each` bytes per thread, returning the clamped state arena size.
#[inline]
pub fn par_arenas_state_size(each: u64, sz: ParArenaSizes) -> Option<usize> {
    let need = sz.scratch as u64 + sz.work as u64 + sz.state_min as u64;
    if each < need {
        return None;
    }
    let avail = (each - sz.scratch as u64 - sz.work as u64) as usize;
    Some(sz.state_want.min(avail).min(SIFT_PAR_GROUP_ARENA_MAX))
}

#[derive(Debug)]
pub struct ParGroupSizesArgs {
    pub each: u64,
    pub nk: u32,
    pub nsum: u32,
    pub strs_mask: u64,
    pub nleaves: i32,
    pub topk: u32,
    pub word_rec_size: u64,
    pub slot_words: u64,
    pub groups_est: u32,
    pub rows: u64,
    pub nthreads: i32,
}
/// Computes per-thread arena sizes for parallel grouped aggregation.
pub fn par_group_sizes(
    ParGroupSizesArgs {
        each,
        nk,
        nsum,
        strs_mask,
        nleaves,
        topk,
        word_rec_size,
        slot_words,
        groups_est,
        rows,
        nthreads,
    }: ParGroupSizesArgs,
) -> ParArenaSizes {
    const STATE_MIN: usize = 1 << 20;
    const SIFT_PAR_GROUP_LOW: u64 = 4096;
    let granule_rows = sift_abi::format::SIFT_GRANULE_ROWS as u64;
    let words = u64::from(nk + nsum);
    let texts = u64::from(strs_mask.count_ones());
    let rec = if texts > 0 {
        8 * words + 56 * texts
    } else {
        word_rec_size
    };
    let slot = 8 * slot_words;
    let scratch = (granule_rows * (8 * (words + texts) + 16 * nleaves as u64)) as usize;
    let batch_state = if u64::from(groups_est) <= SIFT_PAR_GROUP_LOW {
        6 * rec.max(slot) * (granule_rows + SIFT_PAR_GROUP_LOW)
    } else {
        0
    };
    let nt = nthreads.max(1) as u64;
    let per = rows / nt;
    let g_term = if u64::from(groups_est) > SIFT_PAR_GROUP_LOW {
        per
    } else {
        per.min(u64::from(groups_est))
    };
    let extra = if topk == 0 {
        2 * rec * u64::from(groups_est) / nt
    } else {
        0
    };
    let cap4m = (4u64 << 20).min(each / 6) as usize;
    ParArenaSizes {
        scratch: if scratch > (4usize << 20) {
            scratch
        } else {
            cap4m
        },
        work: cap4m,
        state_min: STATE_MIN,
        state_want: (STATE_MIN as u64 + batch_state + 4 * rec * g_term + extra) as usize,
    }
}

#[derive(Debug)]
pub struct ParDistinctSizesArgs {
    pub each: u64,
    pub kw_raw: u32,
    pub kstr: bool,
    pub vstr: bool,
    pub nsum: u32,
    pub nmm: u32,
    pub groups_est: u32,
    pub rows: u64,
    pub nthreads: i32,
}
/// Computes per-thread arena sizes for parallel distinct aggregation.
pub fn par_distinct_sizes(
    ParDistinctSizesArgs {
        each,
        kw_raw,
        kstr,
        vstr,
        nsum,
        nmm,
        groups_est,
        rows,
        nthreads,
    }: ParDistinctSizesArgs,
) -> ParArenaSizes {
    const STATE_MIN: u64 = 1 << 20;
    const DIRECT_MAX: u64 = 1 << 16;
    const SIFT_KEY_HEAD: u32 = 3;
    let nt = nthreads.max(1) as u64;
    let per = rows / nt;
    let per_hi = rows.min(per * 2);
    let grouped = kw_raw > 0 || kstr;
    let keys = if grouped {
        per_hi.min(if groups_est > 0 {
            u64::from(groups_est)
        } else {
            per_hi / 8
        })
    } else {
        0
    };
    let texts = if vstr { per_hi / 8 } else { 0 };
    let direct = kw_raw == 1 && !kstr;
    let kw = kw_raw + u32::from(kw_raw > 0);
    let pay = 2 + nsum + 3 * nmm;
    let key_bytes = u64::from(5 * (SIFT_KEY_HEAD + kw + pay) + 8 + pay) * size_of::<u64>() as u64
        + if kstr { 64 } else { 0 };
    let direct_bytes = if direct {
        (DIRECT_MAX * u64::from(pay) * size_of::<u64>() as u64).min(each / 8)
    } else {
        0
    };
    let pair_sz = if grouped { 16u64 } else { 8u64 };
    let base = STATE_MIN + direct_bytes + 3 * pair_sz * per_hi + key_bytes * keys + 256 * texts;
    ParArenaSizes {
        scratch: (4u64 << 20).min(each / 6) as usize,
        work: ((4u64 << 20) + rows / 16).min(each / 6) as usize,
        state_min: STATE_MIN as usize,
        state_want: (base + base / 4) as usize,
    }
}

/// Computes per-thread arena sizes for parallel top-K rows scans.
pub fn par_rows_sizes(k: u32, work_mem_kb: u64, nthreads: i32, ptr_size: usize) -> ParArenaSizes {
    let each = work_mem_kb * 1024 / (nthreads.max(1) as u64);
    let merge_min = 4096 + (nthreads.max(1) as usize) * (128 + 2 * (k as usize) * ptr_size);
    let state_min = merge_min.max(256usize << 10);
    ParArenaSizes {
        scratch: (8u64 << 20).min(each / 4) as usize,
        work: (8u64 << 20).min(each / 4) as usize,
        state_min,
        state_want: state_min.max(1usize << 20),
    }
}

/// Checks whether all non-null order-preserving integer keys lie in `[aff_lo, aff_hi]`.
pub fn par_affine_holds(aff_lo: i64, aff_hi: i64, keys: &[u64], knulls: Option<&[u64]>) -> bool {
    const SIGN_FLIP: u64 = 1u64 << 63;
    for (i, &k) in keys.iter().enumerate() {
        if let Some(kn) = knulls
            && (kn.get(i).copied().unwrap_or(0) & 1) != 0
        {
            continue;
        }
        let v = (k ^ SIGN_FLIP) as i64;
        if v < aff_lo || v > aff_hi {
            return false;
        }
    }
    true
}

// ============================================================================
// Packed F2 Leading-Key Bound Decoding (`src/col/f2/agg/lead.c`)
// ============================================================================

const BOUND_COMPS: usize = 3;
const BOUND_PAYLOAD: usize = 38;
pub const BOUND_BYTES: usize = 40;
const KEY_DESC_FLAG: u32 = 1;

const TAG_VALUE: u8 = 1;
const TAG_NULL: u8 = 2;
const TAG_TID: u8 = 3;
const TAG_NULL_FIRST: u8 = 4;
const TAG_VALUE_NF: u8 = 5;

#[inline]
const fn bound_elem_bytes(tag: u8) -> usize {
    if tag == TAG_VALUE || tag == TAG_VALUE_NF {
        8
    } else if tag == TAG_TID {
        6
    } else {
        0
    }
}

/// Decodes the leading signed 64-bit integer from a 40-byte packed F2 partition bound.
pub fn decode_lead_int_bound(packed: &[u8; BOUND_BYTES], flags: u32) -> Option<i64> {
    let mut at = 0usize;
    let mut ncomp = 0usize;
    let mut has_tid = false;
    while at < BOUND_PAYLOAD && packed[at] != 0 {
        let tag = packed[at];
        let step = 1 + bound_elem_bytes(tag);
        if tag > TAG_VALUE_NF || at + step > BOUND_PAYLOAD {
            return None;
        }
        if tag == TAG_TID {
            if has_tid {
                return None;
            }
            has_tid = true;
        } else {
            if has_tid || ncomp >= BOUND_COMPS {
                return None;
            }
            ncomp += 1;
        }
        at += step;
    }
    if packed[at..].iter().any(|&b| b != 0) || at == 0 {
        return None;
    }
    let first_tag = packed[0];
    if first_tag == TAG_TID || first_tag == TAG_NULL || first_tag == TAG_NULL_FIRST {
        return None;
    }
    let u = u64::from_be_bytes([
        packed[1], packed[2], packed[3], packed[4], packed[5], packed[6], packed[7], packed[8],
    ]);
    let stored = (u ^ (1u64 << 63)) as i64;
    Some(if (flags & KEY_DESC_FLAG) != 0 {
        !stored
    } else {
        stored
    })
}

/// Extracts the leading integer key range `(min, max)` from `(lo, hi)` packed F2 bounds.
pub fn decode_lead_int_range(
    lo: &[u8; BOUND_BYTES],
    hi: &[u8; BOUND_BYTES],
    flags: u32,
) -> Option<(i64, i64)> {
    let a = decode_lead_int_bound(lo, flags)?;
    let b = decode_lead_int_bound(hi, flags)?;
    Some((a.min(b), a.max(b)))
}
