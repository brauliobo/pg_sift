//! Safe Rust parallel thread-pool shape planning, active-row column packing,
//! deterministic `fsum_of_double`, and emit-row unpacking for `src/agg/par/threads_pg*.c`
//! (`#![forbid(unsafe_code)]`).

use sift_abi::agg::SAGG_AVG;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::agg::SAGG_MAX;
use sift_abi::agg::SAGG_MIN;
use sift_abi::agg::SAGG_SUM;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
pub(crate) const PAR_SIGN_FLIP: u64 = 1u64 << 63;

const FSUM_BITS: i32 = 26;
const FSUM_MASK: u128 = (1u128 << FSUM_BITS) - 1;
const FSUM_HI_SHIFT: u32 = 48;
const FSUM_FLAG_SHIFT: u32 = 56;
const FSUM_NAN: u64 = 1;
const FSUM_PINF: u64 = 2;
const FSUM_NINF: u64 = 4;
const FSUM_POS_ZERO: u64 = 8;

/// Bit-identical mirror of `fsum_of_double(sum, count)` (`src/agg/accumulator.h`).
/// Returns `(n, v0, v1, aux)`.
#[must_use]
pub fn fsum_of_double(sum: f64, count: i64) -> (i64, u64, i64, i64) {
    let mut n = count;
    if count <= 0 {
        return (n, 0, 0, 0);
    }
    if sum.is_nan() {
        n |= (FSUM_NAN << FSUM_FLAG_SHIFT) as i64;
        return (n, sum.to_bits(), 0, 0);
    }
    if sum.is_infinite() {
        let fl = if sum > 0.0 { FSUM_PINF } else { FSUM_NINF };
        n |= (fl << FSUM_FLAG_SHIFT) as i64;
        return (n, 0, 0, 0);
    }
    if sum == 0.0 {
        if !sum.is_sign_negative() {
            n |= (FSUM_POS_ZERO << FSUM_FLAG_SHIFT) as i64;
        }
        return (n, 0, 0, 0);
    }
    let u = sum.to_bits();
    let e = ((u >> 52) & 0x7ff) as i32;
    let m = (u & ((1u64 << 52) - 1)) | if e != 0 { 1u64 << 52 } else { 0 };
    let pos = if e != 0 { e - 1 } else { 0 };
    let top = (pos + 52) / FSUM_BITS;
    n = (((n as u64) & !(0xffu64 << FSUM_HI_SHIFT)) | (((top + 1) as u64) << FSUM_HI_SHIFT)) as i64;
    let s = pos - FSUM_BITS * (top - 2);
    let t = if s >= 0 {
        u128::from(m) << (s as u32)
    } else if -s < 64 {
        u128::from(m >> ((-s) as u32))
    } else {
        0u128
    };
    let d0 = (t >> (2 * FSUM_BITS)) as i64;
    let d1 = ((t >> FSUM_BITS) & FSUM_MASK) as i64;
    let d2 = (t & FSUM_MASK) as i64;
    if (u >> 63) != 0 {
        (n, (-d0) as u64, -d1, -d2)
    } else {
        (n, d0 as u64, d1, d2)
    }
}

/// Computes accumulator word count for one aggregate call in `PAR_KIND_GROUP` (`grp_agg_words`).
/// Returns `-1` when unsupported.
#[must_use]
pub const fn grp_agg_words(
    kind: u32,
    typid: u32,
    has_fclause: bool,
    nxcols: i32,
    has_derive: bool,
    exact_float: bool,
) -> i32 {
    if has_fclause || nxcols != 0 {
        return -1;
    }
    if kind == SAGG_COUNT_STAR {
        return 0;
    }
    if kind == SAGG_COUNT {
        return 1;
    }
    if kind == SAGG_SUM || kind == SAGG_AVG {
        if typid == FLOAT8OID && !has_derive && !exact_float {
            return 4;
        }
        if typid == INT8OID {
            return 3;
        }
        if typid == INT2OID || typid == INT4OID {
            return 2;
        }
        return -1;
    }
    if (kind == SAGG_MIN || kind == SAGG_MAX)
        && !has_derive
        && matches!(
            typid,
            INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | FLOAT8OID
        )
    {
        return 2;
    }
    -1
}

/// Iterates set bits in `active[..]` for rows `< n`, calling `f(row_idx, compact_idx)`.
#[inline]
pub(crate) fn for_each_active_row<F>(n: u32, active: &[u64], mut f: F)
where
    F: FnMut(usize, usize),
{
    let nwords = (n as usize).div_ceil(64).min(active.len());
    let mut i = 0usize;
    for (w, &word) in active.iter().take(nwords).enumerate() {
        let mut bits = word;
        while bits != 0 {
            let r = w * 64 + (bits.trailing_zeros() as usize);
            f(r, i);
            i += 1;
            bits &= bits - 1;
        }
    }
}

/// Packs active row non-null flags (`0` or `1`) into `out` (`par_nonnull_flags`).
pub fn pack_nonnull_flags(n: u32, active: &[u64], isnull: &[bool], out: &mut [u64]) {
    for_each_active_row(n, active, |r, i| {
        out[i] = u64::from(!isnull[r]);
    });
}

#[derive(Debug)]
pub struct PackFsumActiveArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub n: u32,
    pub active: &'a0 [u64],
    pub isnull: &'a1 [bool],
    pub fvals: &'a2 [f64],
    pub w0: &'a3 mut [u64],
    pub w1: &'a4 mut [u64],
    pub w2: &'a5 mut [u64],
    pub w3: &'a6 mut [u64],
}
/// Packs active row `f64` values into 4-word `fsum_of_double` columns (`grp_fill` float sums).
pub fn pack_fsum_active(
    PackFsumActiveArgs {
        n,
        active,
        isnull,
        fvals,
        w0,
        w1,
        w2,
        w3,
    }: PackFsumActiveArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    for_each_active_row(n, active, |r, i| {
        if isnull[r] {
            w0[i] = 0;
            w1[i] = 0;
            w2[i] = 0;
            w3[i] = 0;
        } else {
            let (an, av0, av1, aaux) = fsum_of_double(fvals[r], 1);
            w0[i] = an as u64;
            w1[i] = av0;
            w2[i] = av1 as u64;
            w3[i] = aaux as u64;
        }
    });
}

/// Sign-extends low 64-bit sum words into `hi` words (`grp_fill` wide sums).
pub fn pack_wide_sum_hi(sm: &[u64], hi: &mut [u64]) {
    for (dst, &v) in hi.iter_mut().zip(sm) {
        *dst = ((v as i64) >> 63) as u64;
    }
}

/// Packs active row `(has_val, val_bits)` for integer or float8 MIN/MAX (`grp_fill`).
pub fn pack_minmax_active(
    n: u32,
    active: &[u64],
    isnull: &[bool],
    ivals: Option<&[i64]>,
    fvals: Option<&[f64]>,
    has_out: &mut [u64],
    val_out: &mut [u64],
) {
    for_each_active_row(n, active, |r, i| {
        if isnull[r] {
            has_out[i] = 0;
            val_out[i] = 0;
        } else {
            has_out[i] = 1;
            val_out[i] = if let Some(fs) = fvals {
                fs[r].to_bits()
            } else if let Some(is) = ivals {
                is[r] as u64
            } else {
                0
            };
        }
    });
}

/// Packs active row `(val, vnull)` for integer `COUNT(DISTINCT)` (`dist_fill`).
pub fn pack_dist_i64_active(
    n: u32,
    active: &[u64],
    isnull: &[bool],
    ivals: &[i64],
    val_out: &mut [u64],
    vnull_out: &mut [u8],
) {
    for_each_active_row(n, active, |r, i| {
        val_out[i] = ivals[r] as u64;
        vnull_out[i] = u8::from(isnull[r]);
    });
}

/// Packs active row `tid` (`(job << 16) | r`) (`rows_fill`).
pub fn pack_rows_tids(n: u32, active: &[u64], job: u32, tid_out: &mut [u64]) {
    let hi = u64::from(job) << 16;
    for_each_active_row(n, active, |r, i| {
        tid_out[i] = hi | (r as u64);
    });
}

/// Packs active row integer key + null flag (`rows_fill`).
pub fn pack_rows_i64_key(
    n: u32,
    active: &[u64],
    isnull: &[bool],
    ivals: &[i64],
    key_out: &mut [i64],
    null_out: &mut [bool],
) {
    for_each_active_row(n, active, |r, i| {
        key_out[i] = ivals[r];
        null_out[i] = isnull[r];
    });
}

/// Decoded group-emit accumulator entry (`grp_emit` / `dist_emit`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct UnpackedAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub fsum: bool,
    pub aux: i64,
    pub mm_idx: i32,
}

/// Unpacks integer keys & null bitmask for `grp_emit` (returning `nulls_mask`).
pub fn unpack_grp_keys(
    nk: usize,
    strs_mask: u32,
    has_knulls: bool,
    row_keys: &[u64],
    str_lens: &[u32],
    out_keys: &mut [i64],
) -> u64 {
    let kn = if has_knulls { row_keys[nk] } else { 0 };
    let mut nl = 0u64;
    for i in 0..nk {
        if ((u64::from(strs_mask) >> i) & 1) != 0 {
            if str_lens[i] == SIFT_STR_NULL {
                nl |= 1u64 << i;
            }
        } else if ((kn >> i) & 1) != 0 {
            nl |= 1u64 << i;
        } else {
            out_keys[i] = (row_keys[i] ^ PAR_SIGN_FLIP) as i64;
        }
    }
    nl
}

/// Unpacks aggregate accumulators for `grp_emit`.
pub fn unpack_grp_accs(
    agg_kinds: &[u32],
    float_sums: u64,
    wide_sums: u64,
    row_count: u64,
    row_sums: &[u64],
    out: &mut [UnpackedAcc],
) {
    let mut m = 0usize;
    for (j, &kind) in agg_kinds.iter().enumerate() {
        let mut a = UnpackedAcc {
            mm_idx: -1,
            ..UnpackedAcc::default()
        };
        if kind == SAGG_COUNT_STAR {
            a.n = row_count as i64;
        } else if kind == SAGG_COUNT {
            a.n = row_sums[m] as i64;
            m += 1;
        } else if kind == SAGG_SUM || kind == SAGG_AVG {
            if ((float_sums >> m) & 1) != 0 {
                a.n = row_sums[m] as i64;
                a.v0 = row_sums[m + 1];
                a.v1 = row_sums[m + 2] as i64;
                a.aux = row_sums[m + 3] as i64;
                a.fsum = true;
                m += 4;
            } else if ((wide_sums >> m) & 1) != 0 {
                a.v0 = row_sums[m];
                a.v1 = row_sums[m + 1] as i64;
                a.n = row_sums[m + 2] as i64;
                m += 3;
            } else {
                let v0 = row_sums[m];
                a.v0 = v0;
                a.v1 = if (v0 as i64) < 0 { -1 } else { 0 };
                a.n = row_sums[m + 1] as i64;
                m += 2;
            }
        } else {
            a.n = i64::from(row_sums[m] != 0);
            a.v0 = row_sums[m + 1];
            m += 2;
        }
        out[j] = a;
    }
}

/// Decodes integer/string keys for `dist_emit` / `dist_val` (`decode_dkeys`).
/// Returns `(nulls_mask, text_key_slot)` where `text_key_slot` is `Some(i)` if key `i` is non-null text.
pub fn decode_dist_keys(
    ktext: &[bool],
    dist_knulls: bool,
    ds_kw: usize,
    rk: &[u64],
    str_len: u32,
    out_keys: &mut [i64],
) -> (u64, Option<usize>) {
    let kn = if dist_knulls { rk[ds_kw - 1] } else { 0 };
    let mut nl = 0u64;
    let mut wd = 0usize;
    let mut text_slot = None;
    for (i, &is_txt) in ktext.iter().enumerate() {
        if is_txt {
            if str_len == SIFT_STR_NULL {
                nl |= 1u64 << i;
            } else {
                text_slot = Some(i);
            }
        } else {
            let v = rk[wd] as i64;
            wd += 1;
            if ((kn >> i) & 1) != 0 {
                nl |= 1u64 << i;
            } else {
                out_keys[i] = v;
            }
        }
    }
    (nl, text_slot)
}

/// Unpacks aggregate accumulators for `dist_emit`.
pub fn unpack_dist_accs(
    agg_kinds: &[u32],
    row_rows: u64,
    row_distinct: u64,
    row_sums: &[u64],
    out: &mut [UnpackedAcc],
) {
    let mut m = 0usize;
    let mut mm = 0i32;
    for (j, &kind) in agg_kinds.iter().enumerate() {
        let mut a = UnpackedAcc {
            mm_idx: -1,
            ..UnpackedAcc::default()
        };
        if kind == SAGG_COUNT_DISTINCT {
            a.v0 = row_distinct;
        } else if kind == SAGG_MIN || kind == SAGG_MAX {
            a.mm_idx = mm;
            mm += 1;
        } else if kind == SAGG_COUNT_STAR {
            a.n = row_rows as i64;
        } else if kind == SAGG_COUNT {
            a.n = row_sums[m] as i64;
            m += 1;
        } else if kind == SAGG_SUM || kind == SAGG_AVG {
            let v0 = row_sums[m];
            a.v0 = v0;
            a.v1 = if (v0 as i64) < 0 { -1 } else { 0 };
            a.n = row_sums[m + 1] as i64;
            m += 2;
        }
        out[j] = a;
    }
}

/// Unpacks `sift_agg_pin_fold_row` accumulators (`src/agg/par/pin_pg.c`).
pub fn unpack_pin_fold_accs(
    agg_kinds: &[u32],
    n_slots: Option<&[i8]>,
    v_slots: Option<&[i8]>,
    row_count: u64,
    row_sums: &[u64],
    out: &mut [UnpackedAcc],
) {
    let mut m = 0usize;
    for (j, &kind) in agg_kinds.iter().enumerate() {
        let na = n_slots.map_or(-1, |ns| ns[j]);
        let va = match v_slots {
            Some(vs) => vs[j],
            None => {
                if kind == SAGG_SUM || kind == SAGG_AVG {
                    let cur = m as i8;
                    m += 1;
                    cur
                } else {
                    -1
                }
            }
        };
        let n = if na >= 0 {
            row_sums[na as usize] as i64
        } else {
            row_count as i64
        };
        let (v0, v1) = if va >= 0 {
            let v = row_sums[va as usize];
            (v, if (v as i64) < 0 { -1 } else { 0 })
        } else {
            (0, 0)
        };
        out[j] = UnpackedAcc {
            n,
            v0,
            v1,
            fsum: false,
            aux: 0,
            mm_idx: -1,
        };
    }
}

/// Unpacks keys & null bitmask for `sift_agg_pin_fold_words` (`src/agg/par/pin_pg.c`).
pub fn unpack_pin_word_keys(
    nk: usize,
    strs_mask: u32,
    row_keys: &[u64],
    str_lens: &[u32],
    out_keys: &mut [i64],
) -> u64 {
    let mut nl = 0u64;
    for i in 0..nk {
        let is_str = ((u64::from(strs_mask) >> i) & 1) != 0;
        let is_null = if is_str {
            str_lens[i] == SIFT_STR_NULL
        } else {
            row_keys[i] == u64::MAX
        };
        if is_null {
            nl |= 1u64 << i;
        }
        if !is_str {
            out_keys[i] = if is_null {
                0
            } else {
                (row_keys[i] ^ PAR_SIGN_FLIP) as i64
            };
        }
    }
    nl
}

/// Evaluates `sift_agg_par_distinct_why` (`src/agg/par/path_pg.c`):
/// returns `0` (OK), `1` (tail+distinct ungrouped), or `2` (too many distincts).
#[inline]
#[must_use]
pub const fn par_distinct_why_code(
    ndist: u32,
    has_tail: bool,
    nkeys: i32,
    nsets: i32,
    max_dist: u32,
) -> u8 {
    if has_tail && ndist > 0 && nkeys == 0 && nsets == 0 {
        1
    } else if ndist > max_dist {
        2
    } else {
        0
    }
}

/// Evaluates `par_plain_col` (`src/agg/par/threads_pg.c`).
#[inline]
#[must_use]
pub const fn is_par_plain_col(
    src: u32,
    derive: i32,
    jleaf: i32,
    scale: i32,
    attno: i32,
    ixpr_vatt: i32,
    typid: u32,
) -> bool {
    src == 0
        && derive == 0
        && jleaf == 0
        && scale == 0
        && attno > 0
        && attno < ixpr_vatt
        && typid != NUMERICOID
}

/// Inserts or deduplicates `leaf` in `leaves[..*nleaves]` (`par_add_leaf` in `threads_pg.c`).
/// Returns `Some(idx)` or `None` if `leaf < 0` or capacity exceeded.
pub fn par_add_leaf_slot(
    leaves: &mut [i32],
    codes: &mut [bool],
    nleaves: &mut usize,
    leaf: i32,
    use_codes: bool,
) -> Option<usize> {
    if leaf < 0 {
        return None;
    }
    for i in 0..*nleaves {
        if leaves[i] == leaf {
            codes[i] &= use_codes;
            return Some(i);
        }
    }
    if *nleaves >= leaves.len() {
        return None;
    }
    let idx = *nleaves;
    leaves[idx] = leaf;
    codes[idx] = use_codes;
    *nleaves = idx + 1;
    Some(idx)
}

/// Prepares active mask and validity bitmap for one `ts_bin_col` slice (`src/agg/par/pin_pg.c`).
/// Returns `n_active`.
pub fn prep_ts_bin_slice(
    cnt: usize,
    active_words: &[u64],
    isnull: &[bool],
    mask_out: &mut [u64],
    valid_out: &mut [u64],
) -> u16 {
    let words = cnt.div_ceil(64);
    mask_out.fill(0);
    valid_out.fill(0);
    mask_out[..words].copy_from_slice(&active_words[..words]);
    let rem = cnt & 63;
    if rem != 0 {
        mask_out[words - 1] &= (1u64 << rem) - 1;
    }
    let mut n_active = 0u16;
    for &w in mask_out.iter().take(words) {
        n_active += w.count_ones() as u16;
    }
    if n_active == 0 {
        return 0;
    }
    for (i, &nul) in isnull.iter().enumerate().take(cnt) {
        if !nul {
            valid_out[i >> 6] |= 1u64 << (i & 63);
        }
    }
    n_active
}
