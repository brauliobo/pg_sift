use crate::abi::vec::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::kern::{
    CVexprFail, vx_abs_i32, vx_abs_i64, vx_add_f64, vx_add_i32, vx_add_i64, vx_div_f64, vx_div_i32,
    vx_div_i64, vx_mod_i32, vx_mod_i64, vx_mul_f64, vx_mul_i32, vx_mul_i64, vx_neg_i32, vx_neg_i64,
    vx_sub_f64, vx_sub_i32, vx_sub_i64,
};
use crate::vexpr::types::{
    CSiftVecOp, VEXPR_ADD, VEXPR_DIV, VEXPR_MOD, VEXPR_MUL, VEXPR_NEG, VEXPR_SUB,
};
use core::cmp::Ordering;
use core::ffi::c_void;
use core::ptr;
pub use sift_abi::agg::{SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::agg::f8_cmp;
use sift_vec::VEC_WORDS;
#[inline]
pub const fn ones(nw: usize, tail: u64, w: usize) -> u64 {
    if w + 1 == nw { tail } else { u64::MAX }
}
#[inline]
pub unsafe fn vword(nw: usize, tail: u64, v: &CSiftVec, w: usize) -> u64 {
    let m = ones(nw, tail, w);
    if v.all_valid || v.valid.is_null() {
        m
    } else {
        let word = unsafe { *v.valid.add(w) };
        word & m
    }
}
#[inline]
pub unsafe fn nword(nw: usize, tail: u64, v: &CSiftVec, w: usize) -> u64 {
    if v.nan.is_null() {
        0
    } else {
        let word = unsafe { *v.nan.add(w) };
        word & ones(nw, tail, w)
    }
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
    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), scratch, usize::from(n) * from_sz) };
    scratch.cast()
}
#[inline]
pub fn pow10_f64(scale: i32) -> f64 {
    let mut p = 1.0f64;
    for _ in 0..scale {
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
fn cmp_ord(cmp: i32, ord: Ordering) -> bool {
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
fn cmp_i32_res(cmp: i32, c: i32) -> bool {
    match cmp {
        SCMP_EQ => c == 0,
        SCMP_NE => c != 0,
        SCMP_LT => c < 0,
        SCMP_LE => c <= 0,
        SCMP_GT => c > 0,
        _ => c >= 0,
    }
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
fn eval_cmp_typed<T: Copy>(
    a: &CSiftVec,
    b: &CSiftVec,
    bk: bool,
    c: T,
    n: usize,
    out: &mut [u64],
    mut pred: impl FnMut(T, T) -> bool,
) {
    unsafe {
        let xs = opt_slice(a.data.cast::<T>(), n);
        let nw = n.div_ceil(64);
        if bk {
            for (wi, slot) in out[..nw].iter_mut().enumerate() {
                let start = wi * 64;
                let end = n.min(start + 64);
                let mut w = 0u64;
                for (j, &x) in xs[start..end].iter().enumerate() {
                    w |= u64::from(pred(x, c)) << j;
                }
                *slot = w;
            }
        } else {
            let ys = opt_slice(b.data.cast::<T>(), n);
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
unsafe fn cast_lanes<S: Copy, D: Copy>(
    src: *const u8,
    dst: *mut u8,
    n: usize,
    mut f: impl FnMut(S) -> D,
) {
    unsafe {
        let xs = opt_slice(src.cast::<S>(), n);
        let ds = opt_slice_mut(dst.cast::<D>(), n);
        for (d, &x) in ds.iter_mut().zip(xs) {
            *d = f(x);
        }
    }
}
#[derive(Debug)]
pub struct ExecCmpVecArgs<'a0, 'a1, 'a2, 'a3> {
    pub ty: u32,
    pub cmp: i32,
    pub a: &'a0 CSiftVec,
    pub b: &'a1 CSiftVec,
    pub bk: bool,
    pub op: &'a2 CSiftVecOp,
    pub n: usize,
    pub out: &'a3 mut [u64; VEC_WORDS],
}
pub unsafe fn exec_cmp_vec(
    ExecCmpVecArgs {
        ty,
        cmp,
        a,
        b,
        bk,
        op,
        n,
        out,
    }: ExecCmpVecArgs<'_, '_, '_, '_>,
) {
    out.fill(0);
    unsafe {
        if bk {
            let sop = cmp_to_simd_op(cmp);
            match ty {
                SVEC_I32 => {
                    let xs = opt_slice(a.data.cast::<i32>(), n);
                    sift_simd::agg::cmp_i32(out, xs, sop, op.imm.imm_i64 as i32);
                    return;
                }
                SVEC_I64 | SVEC_NUM64 => {
                    let xs = opt_slice(a.data.cast::<i64>(), n);
                    sift_simd::agg::cmp_i64(out, xs, sop, op.imm.imm_i64);
                    return;
                }
                SVEC_NUM128 => {}
                _ => {
                    let xs = opt_slice(a.data.cast::<f64>(), n);
                    sift_simd::agg::cmp_f64(out, xs, sop, op.imm.imm_f64);
                    return;
                }
            }
        }
        match ty {
            SVEC_I32 => eval_cmp_typed(a, b, bk, op.imm.imm_i64 as i32, n, out, |x, y| {
                cmp_ord(cmp, x.cmp(&y))
            }),
            SVEC_I64 | SVEC_NUM64 => eval_cmp_typed(a, b, bk, op.imm.imm_i64, n, out, |x, y| {
                cmp_ord(cmp, x.cmp(&y))
            }),
            SVEC_NUM128 => eval_cmp_typed(a, b, bk, i128::from(op.imm.imm_i64), n, out, |x, y| {
                cmp_ord(cmp, x.cmp(&y))
            }),
            _ => eval_cmp_typed(a, b, bk, op.imm.imm_f64, n, out, |x, y| {
                cmp_i32_res(cmp, f8_cmp(x, y))
            }),
        }
    }
}
#[derive(Debug)]
pub struct ExecCastValuesArgs<'a0> {
    pub ty: u32,
    pub ty_to: u32,
    pub src: *const u8,
    pub dst: *mut u8,
    pub a: &'a0 CSiftVec,
    pub scale_from: i32,
    pub n_usize: usize,
    pub nw: usize,
    pub tail: u64,
}
pub unsafe fn exec_cast_values(
    ExecCastValuesArgs {
        ty,
        ty_to,
        src,
        dst,
        a,
        scale_from,
        n_usize,
        nw,
        tail,
    }: ExecCastValuesArgs<'_>,
) {
    unsafe {
        match (ty, ty_to) {
            (SVEC_I32, SVEC_I64 | SVEC_NUM64) => {
                cast_lanes::<i32, i64>(src.cast(), dst.cast(), n_usize, i64::from)
            }
            (SVEC_I32, SVEC_F64) => {
                cast_lanes::<i32, f64>(src.cast(), dst.cast(), n_usize, f64::from)
            }
            (SVEC_I64, SVEC_F64) => {
                cast_lanes::<i64, f64>(src.cast(), dst.cast(), n_usize, |x| x as f64)
            }
            (SVEC_I32, SVEC_NUM128) => {
                cast_lanes::<i32, i128>(src.cast(), dst.cast(), n_usize, i128::from)
            }
            (SVEC_I64 | SVEC_NUM64, SVEC_NUM128) => {
                let xs = opt_slice(src.cast::<i64>(), n_usize);
                let ds = opt_slice_mut(dst.cast::<i128>(), n_usize);
                for i in 0..n_usize {
                    ds[i] = i128::from(xs[i]);
                }
            }
            (SVEC_NUM64, SVEC_F64) => {
                let div = pow10_f64(scale_from);
                let xs = opt_slice(src.cast::<i64>(), n_usize);
                let ds = opt_slice_mut(dst.cast::<f64>(), n_usize);
                for i in 0..n_usize {
                    ds[i] = (xs[i] as f64) / div;
                }
            }
            _ => {
                let div = pow10_f64(scale_from);
                let xs = opt_slice(src.cast::<i128>(), n_usize);
                let ds = opt_slice_mut(dst.cast::<f64>(), n_usize);
                for i in 0..n_usize {
                    ds[i] = (xs[i] as f64) / div;
                }
            }
        }
        if ty_to == SVEC_F64 && !a.nan.is_null() {
            let ds = opt_slice_mut(dst.cast::<f64>(), n_usize);
            for (i, slot) in ds.iter_mut().enumerate() {
                if ((nword(nw, tail, a, i >> 6) >> (i & 63)) & 1) != 0 {
                    *slot = f64::NAN;
                }
            }
        }
    }
}
pub unsafe fn exec_arith_i128(
    op_code: u8,
    dst: *mut u8,
    a: *const c_void,
    b: *const c_void,
    bc: i128,
    bk: bool,
    n_usize: usize,
) {
    unsafe {
        let o_s = opt_slice_mut(dst.cast::<i128>(), n_usize);
        let x_s = opt_slice(a.cast::<i128>(), n_usize);
        for (i, &x) in x_s.iter().enumerate() {
            let y = if bk { bc } else { *b.cast::<i128>().add(i) };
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
}
#[derive(Debug)]
pub struct ExecArithI32Args<'a0> {
    pub op: u8,
    pub dst: *mut u8,
    pub a: *const c_void,
    pub b: *const c_void,
    pub c: i32,
    pub bk: bool,
    pub chk: *const u64,
    pub n: u16,
    pub fail: &'a0 mut CVexprFail,
}
pub unsafe fn exec_arith_i32(
    ExecArithI32Args {
        op,
        dst,
        a,
        b,
        c,
        bk,
        chk,
        n,
        fail,
    }: ExecArithI32Args<'_>,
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
#[derive(Debug)]
pub struct ExecArithI64Args<'a0> {
    pub chk: *const u64,
    pub n: u16,
    pub fail: &'a0 mut CVexprFail,
}
pub unsafe fn exec_arith_i64(
    op: u8,
    dst: *mut u8,
    a: *const c_void,
    b: *const c_void,
    c: i64,
    bk: bool,
    ExecArithI64Args { chk, n, fail }: ExecArithI64Args<'_>,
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
#[derive(Debug)]
pub struct ExecArithF64Args<'a0> {
    pub op: u8,
    pub dst: *mut u8,
    pub a: *const c_void,
    pub b: *const c_void,
    pub c: f64,
    pub bk: bool,
    pub chk: *const u64,
    pub n: u16,
    pub fail: &'a0 mut CVexprFail,
}
pub unsafe fn exec_arith_f64(
    ExecArithF64Args {
        op,
        dst,
        a,
        b,
        c,
        bk,
        chk,
        n,
        fail,
    }: ExecArithF64Args<'_>,
) {
    let n_usize = usize::from(n);
    unsafe {
        let (o_p, x_p, y_p) = (dst.cast::<f64>(), a.cast::<f64>(), b.cast::<f64>());
        match op {
            VEXPR_ADD => vx_add_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_SUB => vx_sub_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_MUL => vx_mul_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_DIV => vx_div_f64(o_p, x_p, y_p, c, bk, chk, n, fail),
            VEXPR_NEG => {
                let xs = opt_slice(x_p, n_usize);
                let ds = opt_slice_mut(o_p, n_usize);
                for i in 0..n_usize {
                    ds[i] = -xs[i];
                }
            }
            _ => {
                let xs = opt_slice(x_p, n_usize);
                let ds = opt_slice_mut(o_p, n_usize);
                for i in 0..n_usize {
                    ds[i] = xs[i].abs();
                }
            }
        }
    }
}
