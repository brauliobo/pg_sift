use crate::abi::vec::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128};
use crate::vexpr::kern::{CVexprFail, run_arith};
use crate::vexpr::types::{CSiftVecOp, VEXPR_ADD, VEXPR_DIV, VEXPR_MOD, VEXPR_MUL, VEXPR_NEG, VEXPR_SUB};
use crate::views::{VecView, VecViewMut};
pub use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
pub use sift_agg_vexpr::type_rules::{
    cast_lanes, cmp_i32_res, cmp_ord, esize, eval_cmp_typed, exec_arith_i128, fail_live, nan_cmp, ones,
    pow10_d as pow10_f64, pow10_i128,
};
use sift_agg_vexpr::{VecOpCode, arith_f64, arith_i32, arith_i64};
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
#[inline(always)]
pub(crate) fn cmp_to_simd_op(cmp: i32) -> sift_simd::agg::CmpOp {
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
#[inline]
const fn arith_opcode(op: u8) -> VecOpCode {
    match op {
        VEXPR_ADD => VecOpCode::Add,
        VEXPR_SUB => VecOpCode::Sub,
        VEXPR_MUL => VecOpCode::Mul,
        VEXPR_DIV => VecOpCode::Div,
        VEXPR_MOD => VecOpCode::Mod,
        VEXPR_NEG => VecOpCode::Neg,
        _ => VecOpCode::Abs,
    }
}
pub fn exec_cmp_vec(
    ty: u32,
    cmp: i32,
    a: &VecView<'_>,
    b: Option<&VecView<'_>>,
    op: &CSiftVecOp,
    out: &mut [u64; VEC_WORDS],
) {
    out.fill(0);
    // SAFETY: `imm_i64` and `imm_f64` are plain scalar fields in the `CSiftVecOpImm` union.
    let (imm_i64, imm_f64) = unsafe { (op.imm.imm_i64, op.imm.imm_f64) };
    if b.is_none() {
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
        SVEC_I32 => eval_cmp_typed(a.i32s(), b.map(VecView::i32s), imm_i64 as i32, out, |x, y| cmp_ord(cmp, x.cmp(&y))),
        SVEC_I64 | SVEC_NUM64 => {
            eval_cmp_typed(a.i64s(), b.map(VecView::i64s), imm_i64, out, |x, y| cmp_ord(cmp, x.cmp(&y)))
        }
        SVEC_NUM128 => {
            eval_cmp_typed(a.i128s(), b.map(VecView::i128s), i128::from(imm_i64), out, |x, y| cmp_ord(cmp, x.cmp(&y)))
        }
        _ => eval_cmp_typed(a.f64s(), b.map(VecView::f64s), imm_f64, out, |x, y| cmp_i32_res(cmp, f8_cmp(x, y))),
    }
}
pub fn exec_cast_values(
    ty: u32,
    ty_to: u32,
    src: &VecView<'_>,
    dst: &mut VecViewMut<'_>,
    nan_src: &VecView<'_>,
    scale_from: i32,
    nw: usize,
    tail: u64,
) {
    match (ty, ty_to) {
        (SVEC_I32, SVEC_I64 | SVEC_NUM64) => cast_lanes(src.i32s(), dst.i64s_mut(), i64::from),
        (SVEC_I32, SVEC_F64) => cast_lanes(src.i32s(), dst.slice_mut::<f64>(), f64::from),
        (SVEC_I64, SVEC_F64) => cast_lanes(src.i64s(), dst.slice_mut::<f64>(), |x| x as f64),
        (SVEC_I32, SVEC_NUM128) => cast_lanes(src.i32s(), dst.i128s_mut(), i128::from),
        (SVEC_I64 | SVEC_NUM64, SVEC_NUM128) => cast_lanes(src.i64s(), dst.i128s_mut(), i128::from),
        (SVEC_NUM64, SVEC_F64) => {
            let div = pow10_f64(scale_from);
            cast_lanes(src.i64s(), dst.slice_mut::<f64>(), |x| (x as f64) / div);
        }
        _ => {
            let div = pow10_f64(scale_from);
            cast_lanes(src.i128s(), dst.slice_mut::<f64>(), |x| (x as f64) / div);
        }
    }
    if ty_to == SVEC_F64 && nan_src.nan().is_some() {
        for (i, slot) in dst.slice_mut::<f64>().iter_mut().enumerate() {
            if ((nword(nw, tail, nan_src, i >> 6) >> (i & 63)) & 1) != 0 {
                *slot = f64::NAN;
            }
        }
    }
}
pub fn exec_arith_i32(
    op: u8,
    dst: &mut [i32],
    a: &[i32],
    b: Option<&[i32]>,
    c: i32,
    chk: &[u64],
    fail: &mut CVexprFail,
) {
    run_arith(arith_opcode(op), dst, a, b, c, chk, Some(fail), arith_i32);
}
pub fn exec_arith_i64(
    op: u8,
    dst: &mut [i64],
    a: &[i64],
    b: Option<&[i64]>,
    c: i64,
    chk: &[u64],
    fail: &mut CVexprFail,
) {
    run_arith(arith_opcode(op), dst, a, b, c, chk, Some(fail), arith_i64);
}
pub fn exec_arith_f64(
    op: u8,
    dst: &mut [f64],
    a: &[f64],
    b: Option<&[f64]>,
    c: f64,
    chk: &[u64],
    fail: &mut CVexprFail,
) {
    match op {
        VEXPR_NEG => cast_lanes(a, dst, |x| -x),
        VEXPR_ADD | VEXPR_SUB | VEXPR_MUL | VEXPR_DIV => {
            run_arith(arith_opcode(op), dst, a, b, c, chk, Some(fail), arith_f64);
        }
        _ => cast_lanes(a, dst, f64::abs),
    }
}
