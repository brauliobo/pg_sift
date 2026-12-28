//! Checked integer (`i16`/`i32`/`i64`), float (`f32`/`f64`), and scaled numeric
//! (`Num64`/`Num128`) vectorized arithmetic kernels with exact row-major `FailTracker`.
//!
//! Mirrors `src/agg/vexpr/kern.c` with zero `unsafe` code and zero fused
//! multiply-add (`mul_add`) so float rounding matches `-ffp-contract=off`.

use sift_vec::{BitMask2048, VEC_LEN};

use crate::fail::{FailTracker, VexprErrKind};
use crate::ir::VecOpCode;

/// Exact power of 10 in `i64` for `0..=18`, returning `None` if `exp > 18`.
#[inline]
pub(crate) const fn pow10_i64(exp: u32) -> Option<i64> {
    if exp > 18 {
        return None;
    }
    let mut v = 1i64;
    let mut i = 0;
    while i < exp {
        v *= 10;
        i += 1;
    }
    Some(v)
}

trait CheckedInt: Copy + PartialEq + Sized {
    const MIN_VAL: Self;
    const ZERO: Self;
    const NEG_ONE: Self;
    fn ovf_err() -> VexprErrKind;
    fn ovf_add(self, rhs: Self) -> (Self, bool);
    fn ovf_sub(self, rhs: Self) -> (Self, bool);
    fn ovf_mul(self, rhs: Self) -> (Self, bool);
    fn ovf_neg(self) -> (Self, bool);
    fn ovf_abs(self) -> (Self, bool);
    fn raw_div(self, rhs: Self) -> Self;
    fn raw_rem(self, rhs: Self) -> Self;
}

macro_rules! impl_checked_int {
    ($T:ty, $err:expr) => {
        impl CheckedInt for $T {
            const MIN_VAL: Self = <$T>::MIN;
            const ZERO: Self = 0;
            const NEG_ONE: Self = -1;
            #[inline]
            fn ovf_err() -> VexprErrKind {
                $err
            }
            #[inline]
            fn ovf_add(self, rhs: Self) -> (Self, bool) {
                self.overflowing_add(rhs)
            }
            #[inline]
            fn ovf_sub(self, rhs: Self) -> (Self, bool) {
                self.overflowing_sub(rhs)
            }
            #[inline]
            fn ovf_mul(self, rhs: Self) -> (Self, bool) {
                self.overflowing_mul(rhs)
            }
            #[inline]
            fn ovf_neg(self) -> (Self, bool) {
                self.overflowing_neg()
            }
            #[inline]
            fn ovf_abs(self) -> (Self, bool) {
                self.overflowing_abs()
            }
            #[inline]
            fn raw_div(self, rhs: Self) -> Self {
                self / rhs
            }
            #[inline]
            fn raw_rem(self, rhs: Self) -> Self {
                self % rhs
            }
        }
    };
}

impl_checked_int!(i32, VexprErrKind::Int4OutOfRange);
impl_checked_int!(i64, VexprErrKind::Int8OutOfRange);
impl_checked_int!(i128, VexprErrKind::Int8OutOfRange);

fn arith_signed<T: CheckedInt>(
    op: VecOpCode,
    a: &[T],
    b: Option<&[T]>,
    imm: T,
    chk: &BitMask2048,
    n_raw: u16,
    out: &mut [T],
    fail: &mut FailTracker,
) {
    let n = n_raw.min(VEC_LEN as u16);
    for r in chk.iter_ones(n) {
        let i = usize::from(r);
        let x = a[i];
        let y = b.map_or(imm, |bs| bs[i]);
        let (val, err) = match op {
            VecOpCode::Add | VecOpCode::Sub | VecOpCode::Mul => {
                let (v, ovf) = match op {
                    VecOpCode::Add => x.ovf_add(y),
                    VecOpCode::Sub => x.ovf_sub(y),
                    _ => x.ovf_mul(y),
                };
                (v, ovf.then(T::ovf_err))
            }
            VecOpCode::Div => {
                if y == T::ZERO {
                    (T::ZERO, Some(VexprErrKind::DivisionByZero))
                } else if y == T::NEG_ONE && x == T::MIN_VAL {
                    (T::ZERO, Some(T::ovf_err()))
                } else {
                    (x.raw_div(y), None)
                }
            }
            VecOpCode::Mod => {
                if y == T::ZERO {
                    (T::ZERO, Some(VexprErrKind::DivisionByZero))
                } else if y == T::NEG_ONE {
                    (T::ZERO, None)
                } else {
                    (x.raw_rem(y), None)
                }
            }
            VecOpCode::Neg => {
                let (v, ovf) = x.ovf_neg();
                (v, ovf.then(T::ovf_err))
            }
            VecOpCode::Abs => {
                let (v, ovf) = x.ovf_abs();
                (v, ovf.then(T::ovf_err))
            }
        };
        if let Some(e) = err {
            fail.record(u32::from(r), e);
        }
        out[i] = val;
    }
}

#[derive(Debug)]
pub struct ArithI16Args<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub op: VecOpCode,
    pub a: &'a0 [i32],
    pub b: Option<&'a1 [i32]>,
    pub imm: i32,
    pub chk: &'a2 BitMask2048,
    pub n_raw: u16,
    pub out: &'a3 mut [i32],
    pub fail: &'a4 mut FailTracker,
}
/// Checked `i16` (stored in `i32` lanes) arithmetic matching PG `int2*` semantics.
pub fn arith_i16(
    ArithI16Args {
        op,
        a,
        b,
        imm,
        chk,
        n_raw,
        out,
        fail,
    }: ArithI16Args<'_, '_, '_, '_, '_>,
) {
    let n = n_raw.min(VEC_LEN as u16);
    for r in chk.iter_ones(n) {
        let i = usize::from(r);
        let x = i64::from(a[i]);
        let y = i64::from(b.map_or(imm, |bs| bs[i]));
        let res = match op {
            VecOpCode::Add => x + y,
            VecOpCode::Sub => x - y,
            VecOpCode::Mul => x * y,
            VecOpCode::Div => {
                if y == 0 {
                    fail.record(u32::from(r), VexprErrKind::DivisionByZero);
                    out[i] = 0;
                    continue;
                }
                if y == -1 && x == i64::from(i16::MIN) {
                    fail.record(u32::from(r), VexprErrKind::Int2OutOfRange);
                    out[i] = 0;
                    continue;
                }
                x / y
            }
            VecOpCode::Mod => {
                if y == 0 {
                    fail.record(u32::from(r), VexprErrKind::DivisionByZero);
                    out[i] = 0;
                    continue;
                }
                if y == -1 {
                    out[i] = 0;
                    continue;
                }
                x % y
            }
            VecOpCode::Neg => -x,
            VecOpCode::Abs => x.abs(),
        };
        if res < i64::from(i16::MIN) || res > i64::from(i16::MAX) {
            fail.record(u32::from(r), VexprErrKind::Int2OutOfRange);
        }
        out[i] = res as i32;
    }
}

#[derive(Debug)]
pub struct ArithI32Args<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub op: VecOpCode,
    pub a: &'a0 [i32],
    pub b: Option<&'a1 [i32]>,
    pub imm: i32,
    pub chk: &'a2 BitMask2048,
    pub n_raw: u16,
    pub out: &'a3 mut [i32],
    pub fail: &'a4 mut FailTracker,
}
/// Checked `i32` arithmetic matching PG `int4*` semantics (`INT32_MIN / -1` raises, `INT32_MIN % -1 == 0`).
pub fn arith_i32(
    ArithI32Args {
        op,
        a,
        b,
        imm,
        chk,
        n_raw,
        out,
        fail,
    }: ArithI32Args<'_, '_, '_, '_, '_>,
) {
    arith_signed(op, a, b, imm, chk, n_raw, out, fail);
}

#[derive(Debug)]
pub struct ArithI64Args<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub op: VecOpCode,
    pub a: &'a0 [i64],
    pub b: Option<&'a1 [i64]>,
    pub imm: i64,
    pub chk: &'a2 BitMask2048,
    pub n_raw: u16,
    pub out: &'a3 mut [i64],
    pub fail: &'a4 mut FailTracker,
}
/// Checked `i64` / `Num64` arithmetic matching PG `int8*` semantics.
pub fn arith_i64(
    ArithI64Args {
        op,
        a,
        b,
        imm,
        chk,
        n_raw,
        out,
        fail,
    }: ArithI64Args<'_, '_, '_, '_, '_>,
) {
    arith_signed(op, a, b, imm, chk, n_raw, out, fail);
}

trait CheckedFloat: Copy {
    fn from_f64(x: f64) -> Self;
    fn to_f64(self) -> f64;
    fn is_zero(self) -> bool;
    fn is_inf(self) -> bool;
    fn is_nan_val(self) -> bool;
    fn f_add(self, rhs: Self) -> Self;
    fn f_sub(self, rhs: Self) -> Self;
    fn f_mul(self, rhs: Self) -> Self;
    fn f_div(self, rhs: Self) -> Self;
    fn f_neg(self) -> Self;
    fn f_abs(self) -> Self;
}

impl CheckedFloat for f32 {
    #[inline]
    fn from_f64(x: f64) -> Self {
        x as Self
    }
    #[inline]
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    #[inline]
    fn is_zero(self) -> bool {
        self == 0.0
    }
    #[inline]
    fn is_inf(self) -> bool {
        self.is_infinite()
    }
    #[inline]
    fn is_nan_val(self) -> bool {
        self.is_nan()
    }
    #[inline]
    fn f_add(self, rhs: Self) -> Self {
        self + rhs
    }
    #[inline]
    fn f_sub(self, rhs: Self) -> Self {
        self - rhs
    }
    #[inline]
    fn f_mul(self, rhs: Self) -> Self {
        self * rhs
    }
    #[inline]
    fn f_div(self, rhs: Self) -> Self {
        self / rhs
    }
    #[inline]
    fn f_neg(self) -> Self {
        -self
    }
    #[inline]
    fn f_abs(self) -> Self {
        self.abs()
    }
}

impl CheckedFloat for f64 {
    #[inline]
    fn from_f64(x: f64) -> Self {
        x
    }
    #[inline]
    fn to_f64(self) -> f64 {
        self
    }
    #[inline]
    fn is_zero(self) -> bool {
        self == 0.0
    }
    #[inline]
    fn is_inf(self) -> bool {
        self.is_infinite()
    }
    #[inline]
    fn is_nan_val(self) -> bool {
        self.is_nan()
    }
    #[inline]
    fn f_add(self, rhs: Self) -> Self {
        self + rhs
    }
    #[inline]
    fn f_sub(self, rhs: Self) -> Self {
        self - rhs
    }
    #[inline]
    fn f_mul(self, rhs: Self) -> Self {
        self * rhs
    }
    #[inline]
    fn f_div(self, rhs: Self) -> Self {
        self / rhs
    }
    #[inline]
    fn f_neg(self) -> Self {
        -self
    }
    #[inline]
    fn f_abs(self) -> Self {
        self.abs()
    }
}

fn arith_float_generic<F: CheckedFloat>(
    op: VecOpCode,
    a: &[f64],
    b: Option<&[f64]>,
    imm: f64,
    chk: &BitMask2048,
    n_raw: u16,
    out: &mut [f64],
    fail: &mut FailTracker,
) {
    let n = n_raw.min(VEC_LEN as u16);
    for r in chk.iter_ones(n) {
        let i = usize::from(r);
        let x = F::from_f64(a[i]);
        let y = F::from_f64(b.map_or(imm, |bs| bs[i]));
        let res = match op {
            VecOpCode::Add | VecOpCode::Sub => {
                let v = if op == VecOpCode::Add {
                    x.f_add(y)
                } else {
                    x.f_sub(y)
                };
                if v.is_inf() && !x.is_inf() && !y.is_inf() {
                    fail.record(u32::from(r), VexprErrKind::FloatOverflow);
                }
                v
            }
            VecOpCode::Mul => {
                let v = x.f_mul(y);
                if v.is_inf() && !x.is_inf() && !y.is_inf() {
                    fail.record(u32::from(r), VexprErrKind::FloatOverflow);
                } else if v.is_zero() && !x.is_zero() && !y.is_zero() {
                    fail.record(u32::from(r), VexprErrKind::FloatUnderflow);
                }
                v
            }
            VecOpCode::Div => {
                if y.is_zero() && !x.is_nan_val() {
                    fail.record(u32::from(r), VexprErrKind::FloatDivisionByZero);
                    F::from_f64(0.0)
                } else {
                    let v = x.f_div(y);
                    if v.is_inf() && !x.is_inf() {
                        fail.record(u32::from(r), VexprErrKind::FloatOverflow);
                    } else if v.is_zero() && !x.is_zero() && !y.is_inf() {
                        fail.record(u32::from(r), VexprErrKind::FloatUnderflow);
                    }
                    v
                }
            }
            VecOpCode::Neg => x.f_neg(),
            VecOpCode::Abs => x.f_abs(),
            _ => x,
        };
        out[i] = res.to_f64();
    }
}

#[derive(Debug)]
pub struct ArithF32Args<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub op: VecOpCode,
    pub a: &'a0 [f64],
    pub b: Option<&'a1 [f64]>,
    pub imm: f64,
    pub chk: &'a2 BitMask2048,
    pub n_raw: u16,
    pub out: &'a3 mut [f64],
    pub fail: &'a4 mut FailTracker,
}
/// Checked `f32` (stored in `f64` lanes with `VEXPR_FLAG_FLOAT4`) arithmetic matching PG `float4*`.
pub fn arith_f32(
    ArithF32Args {
        op,
        a,
        b,
        imm,
        chk,
        n_raw,
        out,
        fail,
    }: ArithF32Args<'_, '_, '_, '_, '_>,
) {
    arith_float_generic::<f32>(op, a, b, imm, chk, n_raw, out, fail);
}

#[derive(Debug)]
pub struct ArithF64Args<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub op: VecOpCode,
    pub a: &'a0 [f64],
    pub b: Option<&'a1 [f64]>,
    pub imm: f64,
    pub chk: &'a2 BitMask2048,
    pub n_raw: u16,
    pub out: &'a3 mut [f64],
    pub fail: &'a4 mut FailTracker,
}
/// Checked `f64` arithmetic matching PG `float8*` overflow, underflow, and division-by-zero rules.
pub fn arith_f64(
    ArithF64Args {
        op,
        a,
        b,
        imm,
        chk,
        n_raw,
        out,
        fail,
    }: ArithF64Args<'_, '_, '_, '_, '_>,
) {
    arith_float_generic::<f64>(op, a, b, imm, chk, n_raw, out, fail);
}
