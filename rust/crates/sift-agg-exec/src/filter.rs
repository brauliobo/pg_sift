//! Safe vectorized predicate & bitmap evaluation primitives (`#![forbid(unsafe_code)]`).
//!

use sift_simd::agg::f8_cmp;
use sift_vec::VEC_WORDS;

/// Predicate operator constants matching `SiftPredOp` (`src/agg/filter/ffi.h`).
pub const SPO_EQ: u32 = 0;
pub const SPO_NE: u32 = 1;
pub const SPO_LT: u32 = 2;
pub const SPO_LE: u32 = 3;
pub const SPO_GT: u32 = 4;

/// Tests whether comparison result `c` satisfies predicate operator `op`.
#[inline]
#[must_use]
pub const fn op_holds(op: u32, c: i32) -> bool {
    match op {
        SPO_EQ => c == 0,
        SPO_NE => c != 0,
        SPO_LT => c < 0,
        SPO_LE => c <= 0,
        SPO_GT => c > 0,
        _ => c >= 0,
    }
}

/// Three-way comparison for `i64`.
#[inline]
#[must_use]
pub const fn cmp_i64(a: i64, b: i64) -> i32 {
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

/// Initializes a batch active bitmask for `n_rows` from an optional input mask.
pub fn init_active_mask(
    n_rows: usize,
    active: Option<&[u64]>,
    dst: &mut [u64; VEC_WORDS],
) -> usize {
    let words = n_rows.div_ceil(64).min(VEC_WORDS);
    dst.fill(0);
    for (w, slot) in dst.iter_mut().enumerate().take(words) {
        *slot = if let Some(act) = active {
            act[w]
        } else if w + 1 < words || (n_rows & 63) == 0 {
            u64::MAX
        } else {
            (1u64 << (n_rows & 63)) - 1
        };
    }
    words
}

/// Evaluates `IS NULL` / `IS NOT NULL` over `words` bitmap words.
pub fn eval_null_pred_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    nan: Option<&[u64]>,
    want_not_null: bool,
    res: &[u64; VEC_WORDS],
    any: &mut [u64; VEC_WORDS],
) {
    for w in 0..words {
        let rows = res[w] & !any[w];
        if rows == 0 {
            continue;
        }
        let vv = if all_valid {
            u64::MAX
        } else {
            valid.map_or(0, |v| v[w])
        };
        let vn = nan.map_or(0, |n| n[w]);
        let vm = vv | vn;
        any[w] |= rows & if want_not_null { vm } else { !vm };
    }
}

/// Evaluates a predicate closure over every active valid row not yet set in `any`.
#[inline]
pub(crate) fn eval_valid_rows_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    src_mask: &[u64; VEC_WORDS],
    any: &mut [u64; VEC_WORDS],
    mut pred: impl FnMut(usize) -> bool,
) {
    for w in 0..words {
        let vm = if all_valid {
            u64::MAX
        } else {
            valid.map_or(0, |v| v[w])
        };
        let mut rows = (src_mask[w] & !any[w]) & vm;
        while rows != 0 {
            let bit = rows.trailing_zeros() as usize;
            rows &= rows - 1;
            if pred(64 * w + bit) {
                any[w] |= 1u64 << bit;
            }
        }
    }
}

/// Marks all active valid rows (used when a dict32 LUT matches all/none with negation).
pub fn mark_all_valid_rows(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    src_mask: &[u64; VEC_WORDS],
    any: &mut [u64; VEC_WORDS],
) {
    for w in 0..words {
        let vm = if all_valid {
            u64::MAX
        } else {
            valid.map_or(0, |v| v[w])
        };
        any[w] |= (src_mask[w] & !any[w]) & vm;
    }
}

#[derive(Debug)]
pub struct EvalI32CmpMaskArgs<'a0, 'a1> {
    pub src_mask: &'a0 [u64; VEC_WORDS],
    pub any: &'a1 mut [u64; VEC_WORDS],
}
impl<'a0, 'a1> EvalI32CmpMaskArgs<'a0, 'a1> {
    #[inline(always)]
    pub fn new(src_mask: &'a0 [u64; VEC_WORDS], any: &'a1 mut [u64; VEC_WORDS]) -> Self {
        Self { src_mask, any }
    }
}

/// Evaluates `col <op> rhs` for `i32` lane slices.
pub fn eval_i32_cmp_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    data: &[i32],
    op: u32,
    rhs: i64,
    EvalI32CmpMaskArgs { src_mask, any }: EvalI32CmpMaskArgs<'_, '_>,
) {
    eval_valid_rows_mask(words, all_valid, valid, src_mask, any, |r| {
        op_holds(op, cmp_i64(i64::from(data[r]), rhs))
    });
}

#[derive(Debug)]
pub struct EvalI64CmpMaskArgs<'a2, 'a3> {
    pub src_mask: &'a2 [u64; VEC_WORDS],
    pub any: &'a3 mut [u64; VEC_WORDS],
}
/// Evaluates `col <op> rhs` for `i64` / `num64` lane slices.
pub fn eval_i64_cmp_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    data: &[i64],
    op: u32,
    rhs: i64,
    EvalI64CmpMaskArgs { src_mask, any }: EvalI64CmpMaskArgs<'_, '_>,
) {
    eval_valid_rows_mask(words, all_valid, valid, src_mask, any, |r| {
        op_holds(op, cmp_i64(data[r], rhs))
    });
}

#[derive(Debug)]
pub struct EvalBoolCmpMaskArgs<'a2, 'a3> {
    pub src_mask: &'a2 [u64; VEC_WORDS],
    pub any: &'a3 mut [u64; VEC_WORDS],
}
/// Evaluates `col <op> rhs` for `bool` (`u8`) lane slices.
pub fn eval_bool_cmp_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    data: &[u8],
    op: u32,
    rhs: i64,
    EvalBoolCmpMaskArgs { src_mask, any }: EvalBoolCmpMaskArgs<'_, '_>,
) {
    eval_valid_rows_mask(words, all_valid, valid, src_mask, any, |r| {
        op_holds(op, cmp_i64(i64::from(data[r]), rhs))
    });
}

#[derive(Debug)]
pub struct EvalF64CmpMaskArgs<'a2, 'a3> {
    pub src_mask: &'a2 [u64; VEC_WORDS],
    pub any: &'a3 mut [u64; VEC_WORDS],
}
/// Evaluates `col <op> rhs` for `f64` lane slices using PostgreSQL `float8` total order.
pub fn eval_f64_cmp_mask(
    words: usize,
    all_valid: bool,
    valid: Option<&[u64]>,
    data: &[f64],
    op: u32,
    rhs: f64,
    EvalF64CmpMaskArgs { src_mask, any }: EvalF64CmpMaskArgs<'_, '_>,
) {
    eval_valid_rows_mask(words, all_valid, valid, src_mask, any, |r| {
        op_holds(op, f8_cmp(data[r], rhs))
    });
}

/// Typed scalar lane slice for vectorized comparison predicates.
#[derive(Clone, Copy, Debug)]
pub enum ScalarCol<'a> {
    I32(&'a [i32]),
    I64(&'a [i64]),
    Bool(&'a [u8]),
    F64(&'a [f64]),
}

#[derive(Debug)]
pub struct EvalScalarCmpMaskArgs<'a0, 'a1, 'a2, 'a3> {
    pub words: usize,
    pub all_valid: bool,
    pub valid: Option<&'a0 [u64]>,
    pub col: ScalarCol<'a1>,
    pub op: u32,
    pub rhs_i: i64,
    pub rhs_f: f64,
    pub src_mask: &'a2 [u64; VEC_WORDS],
    pub any: &'a3 mut [u64; VEC_WORDS],
}
/// Evaluates `col <op> rhs` for any supported scalar column lane slice.
pub fn eval_scalar_cmp_mask(
    EvalScalarCmpMaskArgs {
        words,
        all_valid,
        valid,
        col,
        op,
        rhs_i,
        rhs_f,
        src_mask,
        any,
    }: EvalScalarCmpMaskArgs<'_, '_, '_, '_>,
) {
    let (w, av, v) = (words, all_valid, valid);
    match col {
        ScalarCol::I32(d) => eval_i32_cmp_mask(
            w,
            av,
            v,
            d,
            op,
            rhs_i,
            EvalI32CmpMaskArgs::new(src_mask, any),
        ),
        ScalarCol::I64(d) => {
            eval_i64_cmp_mask(w, av, v, d, op, rhs_i, EvalI64CmpMaskArgs { src_mask, any })
        }
        ScalarCol::Bool(d) => eval_bool_cmp_mask(
            w,
            av,
            v,
            d,
            op,
            rhs_i,
            EvalBoolCmpMaskArgs { src_mask, any },
        ),
        ScalarCol::F64(d) => {
            eval_f64_cmp_mask(w, av, v, d, op, rhs_f, EvalF64CmpMaskArgs { src_mask, any })
        }
    }
}

#[derive(Debug)]
pub struct EvalDict32LutMaskArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub words: usize,
    pub all_valid: bool,
    pub valid: Option<&'a0 [u64]>,
    pub codes: &'a1 [u32],
    pub lut: &'a2 [u8],
    pub neg: bool,
    pub src_mask: &'a3 [u64; VEC_WORDS],
    pub any: &'a4 mut [u64; VEC_WORDS],
}
/// Evaluates a `DICT32` predicate via a prebuilt code lookup table `lut[..dn]`.
pub fn eval_dict32_lut_mask(
    EvalDict32LutMaskArgs {
        words,
        all_valid,
        valid,
        codes,
        lut,
        neg,
        src_mask,
        any,
    }: EvalDict32LutMaskArgs<'_, '_, '_, '_, '_>,
) {
    let dn = lut.len();
    eval_valid_rows_mask(words, all_valid, valid, src_mask, any, |r| {
        let code = codes[r] as usize;
        let hit = code < dn && lut[code] != 0;
        hit != neg
    });
}

/// Intersects `res[..words] &= any[..words]` and returns whether any bit remains live.
#[inline]
pub fn intersect_mask_live(
    words: usize,
    res: &mut [u64; VEC_WORDS],
    any: &[u64; VEC_WORDS],
) -> bool {
    let mut live = 0u64;
    for w in 0..words {
        res[w] &= any[w];
        live |= res[w];
    }
    live != 0
}
