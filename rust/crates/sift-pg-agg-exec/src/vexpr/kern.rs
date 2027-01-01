use sift_agg_vexpr::{FailTracker, VecOpCode, VexprErrKind, arith_f32, arith_f64, arith_i16, arith_i32, arith_i64};
use sift_vec::{BitMask2048, VEC_LEN, VEC_WORDS};
/// C-ABI mirror of `Fail` in `src/agg/vec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVexprFail {
    pub row: i32,
    pub kind: u8,
    pub at: i32,
    pub host: *mut sift_abi::PgErrorData,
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
        VexprErrKind::Host(_) | VexprErrKind::InvalidParameterValue(_) | VexprErrKind::NumericNanUnsupported => 10,
    }
}
#[inline]
pub(super) fn load_chk_slice(chk: &[u64], n: u16) -> BitMask2048 {
    let mut mask = BitMask2048::default();
    let nw = usize::from(n).div_ceil(64).min(VEC_WORDS).min(chk.len());
    mask.words[..nw].copy_from_slice(&chk[..nw]);
    mask
}
impl CVexprFail {
    #[inline]
    pub(super) fn merge_tracker(&mut self, tracker: &FailTracker) {
        if let Some(kind) = tracker.error.as_ref() {
            let r = tracker.first_row as i32;
            if r < self.row {
                self.row = r;
                self.kind = err_kind_to_c(kind);
            }
        }
    }
}
#[inline]
pub(super) fn run_arith<T, F>(
    op: VecOpCode,
    out: &mut [T],
    a: &[T],
    b: Option<&[T]>,
    bc: T,
    chk: &[u64],
    fail: Option<&mut CVexprFail>,
    kernel: F,
) where
    T: Copy + Default,
    F: FnOnce(VecOpCode, &[T], Option<&[T]>, T, &BitMask2048, u16, &mut [T], &mut FailTracker),
{
    let len = out.len().min(a.len()).min(VEC_LEN);
    if len == 0 {
        return;
    }
    let mask = load_chk_slice(chk, len as u16);
    let mut tracker = FailTracker::new();
    kernel(op, &a[..len], b.map(|s| &s[..len]), bc, &mask, len as u16, &mut out[..len], &mut tracker);
    if let Some(dst) = fail {
        dst.merge_tracker(&tracker);
    }
}
macro_rules! export_vx_bin {
    ($name:ident, $ty:ty, $op:expr, $kern:ident) => {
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
            let len = usize::from(n).min(VEC_LEN);
            if len == 0 || d.is_null() || a.is_null() || (!bk && b.is_null()) {
                return;
            }
            let nw = len.div_ceil(64).min(VEC_WORDS);
            let mut a_buf = [<$ty>::default(); VEC_LEN];
            let mut b_buf = [<$ty>::default(); VEC_LEN];
            // SAFETY: caller passes valid `d`, `a`, optional `b`, `chk`, and `f` buffers for `n` rows.
            let (a_slice, b_slice, out, chk_s, fail) = unsafe {
                let a_s = if core::ptr::eq(d.cast_const(), a) {
                    a_buf[..len].copy_from_slice(crate::guard::opt_slice(a, len));
                    &a_buf[..len]
                } else {
                    crate::guard::opt_slice(a, len)
                };
                let b_s = if bk {
                    None
                } else if core::ptr::eq(d.cast_const(), b) {
                    b_buf[..len].copy_from_slice(crate::guard::opt_slice(b, len));
                    Some(&b_buf[..len])
                } else {
                    Some(crate::guard::opt_slice(b, len))
                };
                let chk_s = if chk.is_null() { &[] } else { crate::guard::opt_slice(chk, nw) };
                (a_s, b_s, crate::guard::opt_slice_mut(d, len), chk_s, f.as_mut())
            };
            run_arith($op, out, a_slice, b_slice, bc, chk_s, fail, $kern);
        }
    };
}
macro_rules! export_vx_un {
    ($name:ident, $ty:ty, $op:expr, $kern:ident) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(d: *mut $ty, a: *const $ty, chk: *const u64, n: u16, f: *mut CVexprFail) {
            let len = usize::from(n).min(VEC_LEN);
            if len == 0 || d.is_null() || a.is_null() {
                return;
            }
            let nw = len.div_ceil(64).min(VEC_WORDS);
            let mut a_buf = [<$ty>::default(); VEC_LEN];
            // SAFETY: caller passes valid `d`, `a`, `chk`, and `f` buffers for `n` rows.
            let (a_slice, out, chk_s, fail) = unsafe {
                let a_s = if core::ptr::eq(d.cast_const(), a) {
                    a_buf[..len].copy_from_slice(crate::guard::opt_slice(a, len));
                    &a_buf[..len]
                } else {
                    crate::guard::opt_slice(a, len)
                };
                let chk_s = if chk.is_null() { &[] } else { crate::guard::opt_slice(chk, nw) };
                (a_s, crate::guard::opt_slice_mut(d, len), chk_s, f.as_mut())
            };
            run_arith($op, out, a_slice, None, <$ty>::default(), chk_s, fail, $kern);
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
