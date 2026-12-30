//! Pure-Rust vectorized expression opcodes, flags, type-inference lattice, and
//! bitmask/comparison helpers (`#![forbid(unsafe_code)]`).

use core::cmp::Ordering;
use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};

pub const SIFT_VEXPR_MAX_REGS: usize = 16;
pub const MAX_DEPTH: i32 = 64;
pub const LIM_NUM64: f64 = 9.2e18;
pub const LIM_NUM128: f64 = 1.6e38;
pub const LIM_TO_F64: f64 = 1e15;
pub const MAX_F64_SCALE: i32 = 22;

pub const SVX_IN: u32 = 12;
pub const SVX_STR_UNARY: u32 = 24;
pub const SVX_STR_SUBSTR: u32 = 25;
pub const SVX_STR_CONCAT: u32 = 26;
pub const SVX_JSONB_TEXT: u32 = 27;
pub const SVX_STR_MATCH: u32 = 28;

pub const VEXPR_LOAD_COL: u8 = 0;
pub const VEXPR_LOAD_CONST: u8 = 1;
pub const VEXPR_LOAD_NULL: u8 = 2;
pub const VEXPR_CAST: u8 = 3;
pub const VEXPR_ADD: u8 = 4;
pub const VEXPR_SUB: u8 = 5;
pub const VEXPR_MUL: u8 = 6;
pub const VEXPR_DIV: u8 = 7;
pub const VEXPR_NEG: u8 = 8;
pub const VEXPR_ABS: u8 = 9;
pub const VEXPR_CMP: u8 = 10;
pub const VEXPR_IS_NULL: u8 = 11;
pub const VEXPR_MASK_AND: u8 = 12;
pub const VEXPR_MASK_OR: u8 = 13;
pub const VEXPR_MASK_NOT: u8 = 14;
pub const VEXPR_MASK_IN: u8 = 15;
pub const VEXPR_MASK_CONST: u8 = 16;
pub const VEXPR_INIT_NULL: u8 = 17;
pub const VEXPR_COPY: u8 = 18;
pub const VEXPR_BLEND: u8 = 19;
pub const VEXPR_ACT_COPY: u8 = 20;
pub const VEXPR_ACT_AND: u8 = 21;
pub const VEXPR_ACT_ANDN: u8 = 22;
pub const VEXPR_ACT_NOTFALSE: u8 = 23;
pub const VEXPR_ACT_NOTVALID: u8 = 24;
pub const VEXPR_SKIP_IF_EMPTY: u8 = 25;
pub const VEXPR_RESCALE: u8 = 26;
pub const VEXPR_DATE_TRUNC: u8 = 27;
pub const VEXPR_EXTRACT: u8 = 28;
pub const VEXPR_MASK_BLEND: u8 = 29;
pub const VEXPR_MASK_UNKNOWN: u8 = 30;
pub const VEXPR_MASK_ISNULL: u8 = 31;
pub const VEXPR_ACT_UNKNOWN: u8 = 32;
pub const VEXPR_MOD: u8 = 33;
pub const VEXPR_IN: u8 = 34;
pub const VEXPR_MASK_CMP: u8 = 35;
pub const VEXPR_STR_UNARY: u8 = 36;
pub const VEXPR_STR_SUBSTR: u8 = 37;
pub const VEXPR_STR_CONCAT: u8 = 38;
pub const VEXPR_JSONB_TEXT: u8 = 39;
pub const VEXPR_STR_MATCH: u8 = 40;

pub const VEXPR_FLAG_CONST_B: u16 = 1;
pub const VEXPR_FLAG_DISTINCT: u16 = 2;
pub const VEXPR_FLAG_NOT_IN: u16 = 4;
pub const VEXPR_FLAG_INT2: u16 = 8;
pub const VEXPR_FLAG_FLOAT4: u16 = 16;
pub const VEXPR_FLAG_STRICT: u16 = 32;
pub const VEXPR_FLAG_EXPLICIT_TZ: u16 = 512;

pub use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};

#[derive(Debug, Copy, Clone, Default)]
pub struct Ti {
    pub ty: u32,
    pub scale: i32,
    pub bound: f64,
    pub inf: bool,
}

#[inline]
pub const fn is_int(t: u32) -> bool {
    t == SVEC_I32 || t == SVEC_I64
}

#[inline]
pub const fn is_numeric(t: u32) -> bool {
    t == SVEC_NUM64 || t == SVEC_NUM128
}

#[inline]
pub fn pow10_d(e: i32) -> f64 {
    let mut p = 1.0f64;
    for _ in 0..e {
        p *= 10.0;
    }
    p
}

#[inline]
pub fn pow10_i128(shift: i32) -> i128 {
    let mut p = 1i128;
    for _ in 0..shift {
        p *= 10;
    }
    p
}

#[inline]
pub fn bound_at(t: &Ti, scale: i32) -> f64 {
    t.bound * pow10_d(scale - t.scale)
}

#[inline]
pub fn numeric_type(bound: f64) -> u32 {
    if bound <= LIM_NUM64 {
        SVEC_NUM64
    } else {
        SVEC_NUM128
    }
}

pub fn unify(a: &Ti, b: &Ti, rescale: bool) -> Option<Ti> {
    let mut out = Ti::default();
    if a.ty == SVEC_STRVIEW || b.ty == SVEC_STRVIEW {
        return (a.ty == b.ty).then_some(Ti {
            ty: SVEC_STRVIEW,
            ..out
        });
    }
    if a.ty == SVEC_DATUM || b.ty == SVEC_DATUM {
        let o = if a.ty == SVEC_DATUM { b } else { a };
        return (o.ty == SVEC_DATUM || is_numeric(o.ty) || is_int(o.ty)).then_some(Ti {
            ty: SVEC_DATUM,
            ..out
        });
    }
    if a.ty == SVEC_F64 || b.ty == SVEC_F64 {
        let o = if a.ty == SVEC_F64 { b } else { a };
        if is_numeric(o.ty) && (o.bound > LIM_TO_F64 || o.scale > MAX_F64_SCALE) {
            return None;
        }
        return Some(Ti {
            ty: SVEC_F64,
            ..out
        });
    }
    if is_numeric(a.ty) || is_numeric(b.ty) {
        let sa = if is_numeric(a.ty) { a.scale } else { 0 };
        let sb = if is_numeric(b.ty) { b.scale } else { 0 };
        out.scale = if rescale { sa.max(sb) } else { 0 };
        out.bound = if rescale {
            (a.bound * pow10_d(out.scale - sa)).max(b.bound * pow10_d(out.scale - sb))
        } else {
            a.bound.max(b.bound)
        };
        if out.bound > LIM_NUM128 {
            return None;
        }
        out.ty = numeric_type(out.bound);
        return Some(out);
    }
    if !is_int(a.ty) || !is_int(b.ty) {
        return None;
    }
    out.ty = if a.ty == SVEC_I64 || b.ty == SVEC_I64 {
        SVEC_I64
    } else {
        SVEC_I32
    };
    out.bound = a.bound.max(b.bound);
    Some(out)
}

#[inline]
pub const fn ones(nw: usize, tail: u64, w: usize) -> u64 {
    if w + 1 == nw { tail } else { u64::MAX }
}

#[inline]
pub const fn fail_live(row: i32, w: usize) -> u64 {
    let lo = (w as i32) * 64;
    let hi = lo + 64;
    if row >= hi {
        u64::MAX
    } else if row <= lo {
        0
    } else {
        (1u64 << (row - lo)) - 1
    }
}

#[inline]
pub const fn esize(t: u32) -> usize {
    if t == SVEC_I32 {
        4
    } else if t == SVEC_NUM128 || t == SVEC_STRVIEW {
        16
    } else {
        8
    }
}

#[inline]
pub const fn nan_cmp(cmp: i32, an: u64, bn: u64) -> u64 {
    match cmp {
        SCMP_EQ => an & bn,
        SCMP_NE => an ^ bn,
        SCMP_LT => !an & bn,
        SCMP_LE => bn,
        SCMP_GT => an & !bn,
        _ => an,
    }
}

#[inline]
pub fn cmp_ord(cmp: i32, ord: Ordering) -> bool {
    match cmp {
        SCMP_EQ => ord == Ordering::Equal,
        SCMP_NE => ord != Ordering::Equal,
        SCMP_LT => ord == Ordering::Less,
        SCMP_LE => ord != Ordering::Greater,
        SCMP_GT => ord == Ordering::Greater,
        _ => ord != Ordering::Less,
    }
}

#[inline]
pub fn cmp_i32_res(cmp: i32, c: i32) -> bool {
    match cmp {
        SCMP_EQ => c == 0,
        SCMP_NE => c != 0,
        SCMP_LT => c < 0,
        SCMP_LE => c <= 0,
        SCMP_GT => c > 0,
        _ => c >= 0,
    }
}

pub fn eval_cmp_typed<T: Copy>(
    xs: &[T],
    ys: Option<&[T]>,
    c: T,
    out: &mut [u64],
    mut pred: impl FnMut(T, T) -> bool,
) {
    let n = xs.len();
    let nw = n.div_ceil(64);
    match ys {
        None => {
            for (wi, slot) in out[..nw].iter_mut().enumerate() {
                let start = wi * 64;
                let end = n.min(start + 64);
                let mut w = 0u64;
                for (j, &x) in xs[start..end].iter().enumerate() {
                    w |= u64::from(pred(x, c)) << j;
                }
                *slot = w;
            }
        }
        Some(ys) => {
            for (wi, slot) in out[..nw].iter_mut().enumerate() {
                let start = wi * 64;
                let end = n.min(start + 64);
                let mut w = 0u64;
                for (j, (&x, &y)) in xs[start..end].iter().zip(&ys[start..end]).enumerate() {
                    w |= u64::from(pred(x, y)) << j;
                }
                *slot = w;
            }
        }
    }
}

#[inline]
pub fn cast_lanes<S: Copy, D: Copy>(xs: &[S], ds: &mut [D], mut f: impl FnMut(S) -> D) {
    for (d, &x) in ds.iter_mut().zip(xs) {
        *d = f(x);
    }
}

pub fn exec_arith_i128(
    op_code: u8,
    o_s: &mut [i128],
    x_s: &[i128],
    y_s: Option<&[i128]>,
    bc: i128,
) {
    for (i, &x) in x_s.iter().enumerate() {
        let y = y_s.map_or(bc, |ys| ys[i]);
        o_s[i] = match op_code {
            VEXPR_ADD => x.wrapping_add(y),
            VEXPR_SUB => x.wrapping_sub(y),
            VEXPR_MUL => x.wrapping_mul(y),
            VEXPR_NEG => 0i128.wrapping_sub(x),
            _ => {
                if x < 0 {
                    0i128.wrapping_sub(x)
                } else {
                    x
                }
            }
        };
    }
}
