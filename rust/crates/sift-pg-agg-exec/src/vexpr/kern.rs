//! C-ABI FFI exports for vectorized arithmetic expression kernels
//! (`src/agg/vexpr/vexpr.h`), replacing `src/agg/vexpr/kern.c` and backed by
//! `sift_agg_vexpr::arith` and `sift_agg_vexpr::fail`.

use core::ffi::c_void;
use core::slice;

use sift_agg_vexpr::{
    FailTracker, VecOpCode, VexprErrKind, arith_f32, arith_f64, arith_i16, arith_i32, arith_i64,
};
use sift_vec::{BitMask2048, VEC_LEN, VEC_WORDS};

/// C-ABI mirror of `Fail` in `src/agg/vexpr/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVexprFail {
    pub row: i32,
    pub kind: u8,
    pub at: i32,
    pub host: *mut c_void,
}

pub(crate) const E_FOVF: u8 = 4;
pub(crate) const E_FUNF: u8 = 5;
pub(crate) const E_FDIV0: u8 = 6;

#[inline]
fn err_kind_to_c(k: &VexprErrKind) -> u8 {
    match k {
        VexprErrKind::Int2OutOfRange => 0,
        VexprErrKind::Int4OutOfRange => 1,
        VexprErrKind::Int8OutOfRange => 2,
        VexprErrKind::DivisionByZero => 3,
        VexprErrKind::FloatOverflow => E_FOVF,
        VexprErrKind::FloatUnderflow => E_FUNF,
        VexprErrKind::FloatDivisionByZero => E_FDIV0,
        VexprErrKind::TimestampOutOfRange => 7,
        VexprErrKind::DateOutOfRange => 8,
        VexprErrKind::NegativeSubstrLen => 9,
        VexprErrKind::Host(_)
        | VexprErrKind::InvalidParameterValue(_)
        | VexprErrKind::NumericNanUnsupported => 10,
    }
}

#[inline]
unsafe fn load_chk(chk: *const u64, n: u16) -> BitMask2048 {
    let mut mask = BitMask2048::default();
    if chk.is_null() || n == 0 {
        return mask;
    }
    let nw = usize::from(n).div_ceil(64).min(VEC_WORDS);
    // SAFETY: caller guarantees `chk` has at least `ceil(n / 64)` readable u64 words.
    let src = unsafe { slice::from_raw_parts(chk, nw) };
    mask.words[..nw].copy_from_slice(src);
    mask
}

#[inline]
unsafe fn merge_fail(f: *mut CVexprFail, tracker: &FailTracker) {
    if f.is_null() {
        return;
    }
    if let Some(kind) = tracker.error.as_ref() {
        // SAFETY: `f` is non-null and points to a valid writable `CVexprFail`.
        let dst = unsafe { &mut *f };
        let r = tracker.first_row as i32;
        if r < dst.row {
            dst.row = r;
            dst.kind = err_kind_to_c(kind);
        }
    }
}

/// Runs a binary arithmetic kernel safely even when `d` aliases `a` or `b`.
#[allow(clippy::too_many_arguments)]
unsafe fn run_bin<T, F>(
    op: VecOpCode,
    d: *mut T,
    a: *const T,
    b: *const T,
    bc: T,
    bk: bool,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
    kernel: F,
) where
    T: Copy + Default,
    F: FnOnce(VecOpCode, &[T], Option<&[T]>, T, &BitMask2048, u16, &mut [T], &mut FailTracker),
{
    let len = usize::from(n).min(VEC_LEN);
    if len == 0 || d.is_null() || a.is_null() || (!bk && b.is_null()) {
        return;
    }
    // SAFETY: `chk` has at least `ceil(n / 64)` readable words.
    let mask = unsafe { load_chk(chk, len as u16) };
    let mut tracker = FailTracker::new();
    let d_const = d.cast_const();
    let alias_a = core::ptr::eq(d_const, a);
    let alias_b = !bk && core::ptr::eq(d_const, b);

    let mut a_buf = [T::default(); VEC_LEN];
    let mut b_buf = [T::default(); VEC_LEN];

    let a_slice: &[T] = if alias_a {
        // SAFETY: `a` holds `len` readable elements.
        a_buf[..len].copy_from_slice(unsafe { slice::from_raw_parts(a, len) });
        &a_buf[..len]
    } else {
        // SAFETY: `a` holds `len` readable elements and does not alias `d`.
        unsafe { slice::from_raw_parts(a, len) }
    };

    let b_slice: Option<&[T]> = if bk {
        None
    } else if alias_b {
        // SAFETY: `b` holds `len` readable elements.
        b_buf[..len].copy_from_slice(unsafe { slice::from_raw_parts(b, len) });
        Some(&b_buf[..len])
    } else {
        // SAFETY: `b` holds `len` readable elements and does not alias `d`.
        Some(unsafe { slice::from_raw_parts(b, len) })
    };

    // SAFETY: `d` holds `len` writable elements and does not alias `a_slice` or `b_slice`.
    let out = unsafe { slice::from_raw_parts_mut(d, len) };
    kernel(
        op,
        a_slice,
        b_slice,
        bc,
        &mask,
        len as u16,
        out,
        &mut tracker,
    );
    // SAFETY: `f` is null or points to a valid writable `CVexprFail`.
    unsafe { merge_fail(f, &tracker) };
}

/// Runs a unary arithmetic kernel safely even when `d` aliases `a`.
unsafe fn run_un<T, F>(
    op: VecOpCode,
    d: *mut T,
    a: *const T,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
    kernel: F,
) where
    T: Copy + Default,
    F: FnOnce(VecOpCode, &[T], Option<&[T]>, T, &BitMask2048, u16, &mut [T], &mut FailTracker),
{
    let len = usize::from(n).min(VEC_LEN);
    if len == 0 || d.is_null() || a.is_null() {
        return;
    }
    // SAFETY: `chk` has at least `ceil(n / 64)` readable words.
    let mask = unsafe { load_chk(chk, len as u16) };
    let mut tracker = FailTracker::new();
    let mut a_buf = [T::default(); VEC_LEN];

    let a_slice: &[T] = if core::ptr::eq(d.cast_const(), a) {
        // SAFETY: `a` holds `len` readable elements.
        a_buf[..len].copy_from_slice(unsafe { slice::from_raw_parts(a, len) });
        &a_buf[..len]
    } else {
        // SAFETY: `a` holds `len` readable elements and does not alias `d`.
        unsafe { slice::from_raw_parts(a, len) }
    };

    // SAFETY: `d` holds `len` writable elements and does not alias `a_slice`.
    let out = unsafe { slice::from_raw_parts_mut(d, len) };
    kernel(
        op,
        a_slice,
        None,
        T::default(),
        &mask,
        len as u16,
        out,
        &mut tracker,
    );
    // SAFETY: `f` is null or points to a valid writable `CVexprFail`.
    unsafe { merge_fail(f, &tracker) };
}

macro_rules! export_vx_bin {
    ($name:ident, $ty:ty, $op:expr, $kern:ident) => {
        /// # Safety
        /// `d`, `a`, and (when `!bk`) `b` must be valid for `n` elements; `chk` must hold
        /// `ceil(n / 64)` words; `f` must be null or point to a valid `CVexprFail`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            d: *mut $ty,
            a: *const $ty,
            b: *const $ty,
            bc: $ty,
            bk: bool,
            chk: *const u64,
            n: u16,
            f: *mut CVexprFail,
        ) {
            // SAFETY: caller upholds pointer and slice length preconditions.
            unsafe { run_bin($op, d, a, b, bc, bk, chk, n, f, $kern) };
        }
    };
}

macro_rules! export_vx_un {
    ($name:ident, $ty:ty, $op:expr, $kern:ident) => {
        /// # Safety
        /// `d` and `a` must be valid for `n` elements; `chk` must hold `ceil(n / 64)` words;
        /// `f` must be null or point to a valid `CVexprFail`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            d: *mut $ty,
            a: *const $ty,
            chk: *const u64,
            n: u16,
            f: *mut CVexprFail,
        ) {
            // SAFETY: caller upholds pointer and slice length preconditions.
            unsafe { run_un($op, d, a, chk, n, f, $kern) };
        }
    };
}

export_vx_bin!(vx_add_i32, i32, VecOpCode::Add, arith_i32);
export_vx_bin!(vx_sub_i32, i32, VecOpCode::Sub, arith_i32);
export_vx_bin!(vx_mul_i32, i32, VecOpCode::Mul, arith_i32);
export_vx_bin!(vx_div_i32, i32, VecOpCode::Div, arith_i32);
export_vx_bin!(vx_mod_i32, i32, VecOpCode::Mod, arith_i32);

export_vx_bin!(vx_add_i64, i64, VecOpCode::Add, arith_i64);
export_vx_bin!(vx_sub_i64, i64, VecOpCode::Sub, arith_i64);
export_vx_bin!(vx_mul_i64, i64, VecOpCode::Mul, arith_i64);
export_vx_bin!(vx_div_i64, i64, VecOpCode::Div, arith_i64);
export_vx_bin!(vx_mod_i64, i64, VecOpCode::Mod, arith_i64);

export_vx_bin!(vx_add_f64, f64, VecOpCode::Add, arith_f64);
export_vx_bin!(vx_sub_f64, f64, VecOpCode::Sub, arith_f64);
export_vx_bin!(vx_mul_f64, f64, VecOpCode::Mul, arith_f64);
export_vx_bin!(vx_div_f64, f64, VecOpCode::Div, arith_f64);

export_vx_bin!(vx_add_i16, i32, VecOpCode::Add, arith_i16);
export_vx_bin!(vx_sub_i16, i32, VecOpCode::Sub, arith_i16);
export_vx_bin!(vx_mul_i16, i32, VecOpCode::Mul, arith_i16);
export_vx_bin!(vx_div_i16, i32, VecOpCode::Div, arith_i16);
export_vx_bin!(vx_mod_i16, i32, VecOpCode::Mod, arith_i16);

export_vx_bin!(vx_add_f32, f64, VecOpCode::Add, arith_f32);
export_vx_bin!(vx_sub_f32, f64, VecOpCode::Sub, arith_f32);
export_vx_bin!(vx_mul_f32, f64, VecOpCode::Mul, arith_f32);
export_vx_bin!(vx_div_f32, f64, VecOpCode::Div, arith_f32);

export_vx_un!(vx_neg_i16, i32, VecOpCode::Neg, arith_i16);
export_vx_un!(vx_abs_i16, i32, VecOpCode::Abs, arith_i16);
export_vx_un!(vx_neg_i32, i32, VecOpCode::Neg, arith_i32);
export_vx_un!(vx_abs_i32, i32, VecOpCode::Abs, arith_i32);
export_vx_un!(vx_neg_i64, i64, VecOpCode::Neg, arith_i64);
export_vx_un!(vx_abs_i64, i64, VecOpCode::Abs, arith_i64);
