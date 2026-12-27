//! Pure-Rust batch-qual, source-qual, and private/optional scan-key classification
//! And bitmask kernels for F2 `agg/qual/{qual,bqual,pg}` and `agg/source_quals`.

use sift_abi::pg::TIMESTAMPTZOID;
pub const BT_LESS: i32 = 1;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER: i32 = 5;

pub const COL_STRAT_NE: i32 = 6;
pub const COL_STRAT_LIKE: i32 = 7;
pub const COL_STRAT_NOT_LIKE: i32 = 9;

pub const SIFT_LIKE_CONTAINS: u32 = 1;
pub(crate) const SIFT_LIKE_INFIX_MIN: u32 = 3;

pub const SIFT_BQ_VX: i32 = 1;
pub const SIFT_BQ_STEP: i32 = 2;
pub const SIFT_BQ_TEXT: i32 = 3;
pub const SIFT_BQ_PG: i32 = 4;
pub const SIFT_BQ_PGX: i32 = 5;

pub use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};

pub const OID_DATE: u32 = 1082;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_NUMERIC: u32 = 1700;

/// Maps a negator operator's opfamily strategy to Sift's private scan strategy (`<>`, `NOT LIKE`).
#[inline]
pub const fn qual_private_strategy(neg_strat: i32) -> i32 {
    if neg_strat == BT_EQUAL {
        COL_STRAT_NE
    } else if neg_strat == COL_STRAT_LIKE {
        COL_STRAT_NOT_LIKE
    } else {
        0
    }
}

/// Evaluates `IS NULL` / `IS NOT NULL` against a known nullness flag.
#[inline]
pub const fn qual_eval_null_test(is_null_test: bool, val_is_null: bool) -> bool {
    is_null_test == val_is_null
}

/// Checks if a parsed LIKE pattern qualifies for exact infix filtering.
#[inline]
pub const fn qual_like_exact_check(shape: u32, litlen: u32) -> bool {
    shape == SIFT_LIKE_CONTAINS && litlen >= SIFT_LIKE_INFIX_MIN
}

/// Checks whether `(t1, t2)` is a cross-time pair requiring timezone/cast semantics.
#[inline]
pub(crate) const fn qual_xtime_pair(t1: u32, t2: u32) -> bool {
    let is_t1 = matches!(t1, OID_DATE | OID_TIMESTAMP | TIMESTAMPTZOID);
    let is_t2 = matches!(t2, OID_DATE | OID_TIMESTAMP | TIMESTAMPTZOID);
    is_t1 && is_t2 && t1 != t2
}

/// Validates whether an `OpExpr` batch qual can be promoted to an index qual.
#[inline]
pub const fn qual_promote_op_ok(
    strat: i32,
    coltype: u32,
    agg_class: u32,
    text_bytes_eq: bool,
) -> bool {
    if strat < BT_LESS || strat > BT_GREATER || coltype == OID_NUMERIC {
        return false;
    }
    if agg_class == SAGG_C_TEXT && (strat != BT_EQUAL || !text_bytes_eq) {
        return false;
    }
    true
}

/// Validates whether a `ScalarArrayOpExpr` batch qual can be promoted to an index qual.
#[inline]
pub const fn qual_promote_saop_ok(
    use_or: bool,
    amsearcharray: bool,
    coltype: u32,
    elemtype: u32,
    agg_class: u32,
    strat: i32,
    text_bytes_eq: bool,
) -> bool {
    if !use_or || !amsearcharray || elemtype == 0 {
        return false;
    }
    if agg_class == SAGG_C_F64 || coltype == OID_NUMERIC || qual_xtime_pair(coltype, elemtype) {
        return false;
    }
    if strat != BT_EQUAL {
        return false;
    }
    if agg_class == SAGG_C_TEXT && !text_bytes_eq {
        return false;
    }
    true
}

/// Classifies a batch qual clause into a `SiftBqStage` at plan time (`-1` if unsupported).
#[inline]
pub const fn bq_plan_stage(
    has_text: bool,
    has_pgx: bool,
    pg_ok: bool,
    step_pos: bool,
    machine_ok: bool,
) -> i32 {
    if has_text {
        SIFT_BQ_TEXT
    } else if has_pgx {
        if pg_ok { SIFT_BQ_PGX } else { -1 }
    } else if step_pos {
        if machine_ok || pg_ok {
            SIFT_BQ_STEP
        } else {
            -1
        }
    } else if machine_ok {
        SIFT_BQ_VX
    } else if pg_ok {
        SIFT_BQ_PG
    } else {
        -1
    }
}

/// Classifies a batch qual clause into a `SiftBqStage` without re-checking PG plan eligibility.
#[inline]
pub const fn bq_clause_stage(
    has_text: bool,
    step_pos: bool,
    has_pgx: bool,
    machine_ok: bool,
) -> i32 {
    if has_text {
        SIFT_BQ_TEXT
    } else if step_pos {
        SIFT_BQ_STEP
    } else if has_pgx {
        SIFT_BQ_PGX
    } else if machine_ok {
        SIFT_BQ_VX
    } else {
        SIFT_BQ_PG
    }
}

/// Finds 0-based column position in `SiftAggInput` keys array (`-1` if absent).
#[inline]
pub fn bq_input_pos(is_table: bool, nkeys: i32, keys: &[i16], attno: i16) -> i32 {
    if is_table {
        return if attno > 0 && i32::from(attno) <= nkeys {
            i32::from(attno) - 1
        } else {
            -1
        };
    }
    if attno <= 0 {
        return -1;
    }
    for (i, &k) in keys.iter().take(nkeys.max(0) as usize).enumerate() {
        if k == attno {
            return i as i32;
        }
    }
    -1
}

/// Narrows `bs->mask` by PG boolean evaluation results `(isnull, vals)`, returning new `n_active`.
#[inline]
pub fn bq_apply_bool_mask(mask: &mut [u64], n_raw: u16, isnull: &[bool], vals: &[usize]) -> u16 {
    let words = usize::from(n_raw).div_ceil(64);
    let mut left = 0u16;
    for (w, word_slot) in mask.iter_mut().take(words).enumerate() {
        let mut bits = *word_slot;
        let mut keep = 0u64;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            if !isnull[r] && vals[r] != 0 {
                keep |= 1u64 << bit;
            }
        }
        *word_slot = keep;
        left += keep.count_ones() as u16;
    }
    left
}

/// Propagates head-row `pass` bitmask back to every active row of `mask`, returning new `n_active`.
#[inline]
pub fn bq_propagate_step_mask(mask: &mut [u64], n_raw: u16, head_of: &[u16], pass: &[u64]) -> u16 {
    let words = usize::from(n_raw).div_ceil(64);
    let mut left = 0u16;
    for (w, word_slot) in mask.iter_mut().take(words).enumerate() {
        let mut bits = *word_slot;
        let mut keep = 0u64;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            let h = usize::from(head_of[r]);
            if ((pass[h >> 6] >> (h & 63)) & 1) != 0 {
                keep |= 1u64 << bit;
            }
        }
        *word_slot = keep;
        left += keep.count_ones() as u16;
    }
    left
}

/// Initializes a `SiftBatchSel` bitmask from an optional source mask and returns `n_active`.
#[inline]
pub fn source_take_rows_mask(n: u16, src_mask: Option<&[u64]>, dst_mask: &mut [u64]) -> u16 {
    let n_u = usize::from(n);
    let words = n_u.div_ceil(64);
    let mut active = 0u16;
    for (w, dst) in dst_mask.iter_mut().take(words).enumerate() {
        let v = if let Some(sm) = src_mask {
            sm[w]
        } else if (w + 1) * 64 <= n_u {
            u64::MAX
        } else {
            (1u64 << (n_u & 63)) - 1
        };
        *dst = v;
        active += v.count_ones() as u16;
    }
    active
}

/// Narrows `i64` vector values to `i32` for `SVEC_I32` machine qual input.
#[inline]
pub fn qual_narrow_i64_to_i32(src: &[i64], dst: &mut [i32]) {
    for (&v, out) in src.iter().zip(dst.iter_mut()) {
        *out = v as i32;
    }
}
