use crate::abi::vec::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128};
use crate::vexpr::kern::{
    CVexprFail, vx_abs_i32, vx_abs_i64, vx_add_f64, vx_add_i32, vx_add_i64, vx_div_f64, vx_div_i32,
    vx_div_i64, vx_mod_i32, vx_mod_i64, vx_mul_f64, vx_mul_i32, vx_mul_i64, vx_neg_i32, vx_neg_i64,
    vx_sub_f64, vx_sub_i32, vx_sub_i64,
};
use crate::vexpr::types::{
    CSiftVecOp, VEXPR_ADD, VEXPR_DIV, VEXPR_MOD, VEXPR_MUL, VEXPR_NEG, VEXPR_SUB,
};
use crate::views::VecView;
use core::ffi::c_void;
use core::ptr;
pub use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
pub use sift_agg_vexpr::type_rules::{
    cast_lanes, cmp_i32_res, cmp_ord, esize, eval_cmp_typed, exec_arith_i128, fail_live, nan_cmp,
    ones, pow10_d as pow10_f64, pow10_i128,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::agg::f8_cmp;
use sift_vec::VEC_WORDS;
#[inline]
pub fn vword(nw: usize, tail: u64, v: &VecView<'_>, w: usize) -> u64 {
    v.valid_word(w, ones(nw, tail, w))
}
#[inline]
pub fn nword(nw: usize, tail: u64, v: &VecView<'_>, w: usize) -> u64 {
    v.nan_word(w, ones(nw, tail, w))
}
#[inline]
pub unsafe fn source_of(
    scratch: *mut u8,
    src: *const u8,
    dst: *const u8,
    n: u16,
    from_sz: usize,
    to_sz: usize,
) -> *const c_void {
    if !ptr::eq(src, dst) || to_sz <= from_sz {
        return src.cast();
    }
    unsafe { sift_pg_base::guard::copy_opt(src.cast::<u8>(), scratch, usize::from(n) * from_sz) };
    scratch.cast()
}
#[inline(always)]
fn cmp_to_simd_op(cmp: i32) -> sift_simd::agg::CmpOp {
    use sift_simd::agg::CmpOp;
    match cmp {
        SCMP_EQ => CmpOp::Eq,
        SCMP_NE => CmpOp::Ne,
        SCMP_LT => CmpOp::Lt,
        SCMP_LE => CmpOp::Le,
        SCMP_GT => CmpOp::Gt,
        _ => CmpOp::Ge,
    }
}
pub fn exec_cmp_vec(
    ty: u32,
    cmp: i32,
    a: &VecView<'_>,
    b: &VecView<'_>,
    bk: bool,
    op: &CSiftVecOp,
    out: &mut [u64; VEC_WORDS],
) {
    out.fill(0);
    let (imm_i64, imm_f64) = unsafe { (op.imm.imm_i64, op.imm.imm_f64) };
    if bk {
        let sop = cmp_to_simd_op(cmp);
        match ty {
            SVEC_I32 => {
                sift_simd::agg::cmp_i32(out, a.i32s(), sop, imm_i64 as i32);
                return;
            }
            SVEC_I64 | SVEC_NUM64 => {
                sift_simd::agg::cmp_i64(out, a.i64s(), sop, imm_i64);
                return;
            }
            SVEC_NUM128 => {}
            _ => {
                sift_simd::agg::cmp_f64(out, a.f64s(), sop, imm_f64);
                return;
            }
        }
    }
    match ty {
        SVEC_I32 => eval_cmp_typed(
            a.i32s(),
            (!bk).then(|| b.i32s()),
            imm_i64 as i32,
            out,
            |x, y| cmp_ord(cmp, x.cmp(&y)),
        ),
        SVEC_I64 | SVEC_NUM64 => {
            eval_cmp_typed(a.i64s(), (!bk).then(|| b.i64s()), imm_i64, out, |x, y| {
                cmp_ord(cmp, x.cmp(&y))
            })
        }
        SVEC_NUM128 => eval_cmp_typed(
            a.i128s(),
            (!bk).then(|| b.i128s()),
            i128::from(imm_i64),
            out,
            |x, y| cmp_ord(cmp, x.cmp(&y)),
        ),
        _ => eval_cmp_typed(a.f64s(), (!bk).then(|| b.f64s()), imm_f64, out, |x, y| {
            cmp_i32_res(cmp, f8_cmp(x, y))
        }),
    }
}
pub unsafe fn exec_cast_values(
    ty: u32,
    ty_to: u32,
    src: *const u8,
    dst: *mut u8,
    a: &VecView<'_>,
    scale_from: i32,
    n_usize: usize,
    nw: usize,
    tail: u64,
) {
    #[inline]
    unsafe fn cast_raw<S: Copy, D: Copy>(
        src: *const u8,
        dst: *mut u8,
        n: usize,
        f: impl FnMut(S) -> D,
    ) {
        let s: *const S = src.cast();
        let d: *mut D = dst.cast();
        unsafe { cast_lanes(opt_slice(s, n), opt_slice_mut(d, n), f) }
    }
    unsafe {
        match (ty, ty_to) {
            (SVEC_I32, SVEC_I64 | SVEC_NUM64) => cast_raw::<i32, i64>(src, dst, n_usize, i64::from),
            (SVEC_I32, SVEC_F64) => cast_raw::<i32, f64>(src, dst, n_usize, f64::from),
            (SVEC_I64, SVEC_F64) => cast_raw::<i64, f64>(src, dst, n_usize, |x| x as f64),
            (SVEC_I32, SVEC_NUM128) => {
                cast_raw::<i32, sift_abi::ffi::CSiftI128>(src, dst, n_usize, |x| {
                    sift_abi::ffi::CSiftI128::from(i128::from(x))
                })
            }
            (SVEC_I64 | SVEC_NUM64, SVEC_NUM128) => {
                cast_raw::<i64, sift_abi::ffi::CSiftI128>(src, dst, n_usize, |x| {
                    sift_abi::ffi::CSiftI128::from(i128::from(x))
                })
            }
            (SVEC_NUM64, SVEC_F64) => {
                let div = pow10_f64(scale_from);
                cast_raw::<i64, f64>(src, dst, n_usize, |x| (x as f64) / div);
            }
            _ => {
                let div = pow10_f64(scale_from);
                cast_raw::<sift_abi::ffi::CSiftI128, f64>(src, dst, n_usize, |x| {
                    (i128::from(x) as f64) / div
                });
            }
        }
        if ty_to == SVEC_F64 && a.nan().is_some() {
            let dst_f64: *mut f64 = dst.cast();
            let ds = opt_slice_mut(dst_f64, n_usize);
            for (i, slot) in ds.iter_mut().enumerate() {
                if ((nword(nw, tail, a, i >> 6) >> (i & 63)) & 1) != 0 {
                    *slot = f64::NAN;
                }
            }
        }
    }
}
pub unsafe fn exec_arith_i32(
    op: u8,
    dst: *mut u8,
    a: *const c_void,
    b: *const c_void,
    c: i32,
    bk: bool,
    chk: *const u64,
    n: u16,
    fail: &mut CVexprFail,
) {
    unsafe {
        let (o_p, x_p, y_p) = (dst.cast::<i32>(), a.cast::<i32>(), b.cast::<i32>());
        match op {
            VEXPR_ADD => vx_add_i32(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_SUB => vx_sub_i32(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MUL => vx_mul_i32(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_DIV => vx_div_i32(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MOD => vx_mod_i32(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_NEG => vx_neg_i32(o_p, x_p, chk, n, fail),
            _ => vx_abs_i32(o_p, x_p, chk, n, fail),
        }
    }
}
pub unsafe fn exec_arith_i64(
    op: u8,
    dst: *mut u8,
    a: *const c_void,
    b: *const c_void,
    c: i64,
    bk: bool,
    chk: *const u64,
    n: u16,
    fail: &mut CVexprFail,
) {
    unsafe {
        let (o_p, x_p, y_p) = (dst.cast::<i64>(), a.cast::<i64>(), b.cast::<i64>());
        match op {
            VEXPR_ADD => vx_add_i64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_SUB => vx_sub_i64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MUL => vx_mul_i64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_DIV => vx_div_i64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MOD => vx_mod_i64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_NEG => vx_neg_i64(o_p, x_p, chk, n, fail),
            _ => vx_abs_i64(o_p, x_p, chk, n, fail),
        }
    }
}
pub unsafe fn exec_arith_f64(
    op: u8,
    dst: *mut u8,
    a: *const c_void,
    b: *const c_void,
    c: f64,
    bk: bool,
    chk: *const u64,
    n: u16,
    fail: &mut CVexprFail,
) {
    let n_usize = usize::from(n);
    unsafe {
        let (o_p, x_p, y_p) = (dst.cast::<f64>(), a.cast::<f64>(), b.cast::<f64>());
        match op {
            VEXPR_ADD => vx_add_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_SUB => vx_sub_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MUL => vx_mul_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_DIV => vx_div_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_NEG => cast_lanes(opt_slice(x_p, n_usize), opt_slice_mut(o_p, n_usize), |x| -x),
            _ => cast_lanes(
                opt_slice(x_p, n_usize),
                opt_slice_mut(o_p, n_usize),
                f64::abs,
            ),
        }
    }
}
