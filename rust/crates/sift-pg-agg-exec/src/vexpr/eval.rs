use crate::abi::vec::allocate;
use crate::abi::vec::{
    SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::c::sift_host_free;
use crate::consts::VEC_PAD;
use crate::filter::eval::{CSiftInSet, sift_in_set_has_row};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::kern::CVexprFail;
use crate::vexpr::ops::{
    SCMP_NE, esize, exec_arith_f64, exec_arith_i32, exec_arith_i64, exec_arith_i128,
    exec_cast_values, exec_cmp_vec, fail_live, nan_cmp, nword, ones, pow10_i128, source_of, vword,
};
use crate::vexpr::types::{
    CSiftVecOp, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS, SIFT_VEXPR_MAX_REGS, VEXPR_ABS,
    VEXPR_ACT_AND, VEXPR_ACT_ANDN, VEXPR_ACT_COPY, VEXPR_ACT_NOTFALSE, VEXPR_ACT_NOTVALID,
    VEXPR_ACT_UNKNOWN, VEXPR_ADD, VEXPR_BLEND, VEXPR_CAST, VEXPR_CMP, VEXPR_COPY, VEXPR_DATE_TRUNC,
    VEXPR_DIV, VEXPR_EXTRACT, VEXPR_FLAG_CONST_B, VEXPR_FLAG_DISTINCT, VEXPR_FLAG_FLOAT4,
    VEXPR_FLAG_INT2, VEXPR_FLAG_NOT_IN, VEXPR_IN, VEXPR_INIT_NULL, VEXPR_IS_NULL, VEXPR_JSONB_TEXT,
    VEXPR_LOAD_COL, VEXPR_LOAD_CONST, VEXPR_LOAD_NULL, VEXPR_MASK_AND, VEXPR_MASK_BLEND,
    VEXPR_MASK_CMP, VEXPR_MASK_CONST, VEXPR_MASK_IN, VEXPR_MASK_ISNULL, VEXPR_MASK_NOT,
    VEXPR_MASK_OR, VEXPR_MASK_UNKNOWN, VEXPR_MOD, VEXPR_MUL, VEXPR_NEG, VEXPR_RESCALE,
    VEXPR_SKIP_IF_EMPTY, VEXPR_STR_CONCAT, VEXPR_STR_MATCH, VEXPR_STR_SUBSTR, VEXPR_STR_UNARY,
    VEXPR_SUB,
};
use crate::views::{VecView, VecViewMut};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
const REG_BYTES_NARROW: usize = VEC_LEN * 8 + VEC_PAD;
const REG_BYTES_WIDE: usize = VEC_LEN * 16 + VEC_PAD;
const VCAL_SCRATCH_INTS: usize = 5 * VEC_LEN;
pub const VX_ACT_DONE: u32 = 0;
pub const VX_ACT_RAISE_FAIL: u32 = 1;
pub const VX_ACT_REFUSE_NAN: u32 = 2;
pub const VX_ACT_EXT_ARITH_I16: u32 = 3;
pub const VX_ACT_EXT_ARITH_F32: u32 = 4;
pub const VX_ACT_EXT_NUM_ARITH: u32 = 5;
pub const VX_ACT_EXT_CAST_DATUM: u32 = 6;
pub const VX_ACT_EXT_CMP_NUM: u32 = 7;
pub const VX_ACT_EXT_CMP_STR: u32 = 8;
pub const VX_ACT_EXT_LOAD_STR_COL: u32 = 9;
pub const VX_ACT_EXT_LOAD_STR_CONST: u32 = 10;
pub const VX_ACT_EXT_OP: u32 = 11;
pub const VX_ACT_CALENDAR: u32 = 12;
/// C-ABI mirror of `VMask`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CVMask {
    pub v: [u64; VEC_WORDS],
    pub k: [u64; VEC_WORDS],
}
pub use sift_pg_base::abi::agg_types::CSiftVexprMaskIn;
/// C-ABI mirror of `SiftVexprIn`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprIn {
    pub cols: *const CSiftVec,
    pub masks: *const CSiftVexprMaskIn,
}
/// C-ABI mirror of `SiftVexprOut`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprOut {
    pub is_bool: bool,
    pub vec: *const CSiftVec,
    pub true_bits: *const u64,
    pub known_bits: *const u64,
}
#[repr(C, align(64))]
#[derive(Debug)]
pub struct CSiftVexprCtx {
    pub regs: [CSiftVec; SIFT_VEXPR_MAX_REGS],
    pub own: [bool; SIFT_VEXPR_MAX_REGS],
    pub valid: [[u64; VEC_WORDS]; SIFT_VEXPR_MAX_REGS],
    pub nan: [[u64; VEC_WORDS]; SIFT_VEXPR_MAX_REGS],
    pub m: [CVMask; SIFT_VEXPR_MAX_MASKS],
    pub civ: [i32; VCAL_SCRATCH_INTS],
    pub bufs: *mut u8,
    pub scratch: *mut u8,
    pub reg_bytes: usize,
    pub cxt: *mut HostMemCtx,
    pub batch_cxt: *mut HostMemCtx,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftVexprRun {
    pub pc: u16,
    pub n: u16,
    pub nw: usize,
    pub tail: u64,
    pub fail: CVexprFail,
    pub chk: [u64; VEC_WORDS],
    pub src_a: CSiftVec,
    pub src_b: CSiftVec,
    pub cal_src: *const c_void,
}
sift_pg_base::from_zeros!(CSiftVexprRun);
fn own_reg(c: &mut CSiftVexprCtx, reg: usize, ty: u32, scale: i16, n: u16) -> *mut CSiftVec {
    let data = unsafe { c.bufs.add(reg * c.reg_bytes) }.cast::<c_void>();
    let valid_p = c.valid[reg].as_mut_ptr();
    c.regs[reg] = CSiftVec {
        data: data.cast(),
        valid: valid_p,
        sel: ptr::null_mut(),
        len: n,
        all_valid: false,
        dense: true,
        r#type: ty,
        scale,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
    c.own[reg] = true;
    &mut c.regs[reg]
}
fn put_nan(
    c: &mut CSiftVexprCtx,
    nw: usize,
    tail: u64,
    dst: usize,
    a: &VecView<'_>,
    m: Option<&[u64]>,
) {
    if a.nan().is_none() && (m.is_none() || c.regs[dst].nan.is_null()) {
        if m.is_none() {
            c.regs[dst].nan = ptr::null();
        }
        return;
    }
    let d_copy = c.regs[dst];
    let d_view = unsafe { VecView::with_len(&d_copy, a.len()) };
    for w in 0..nw {
        let an = nword(nw, tail, a, w);
        c.nan[dst][w] = match m {
            None => an,
            Some(mw_s) => {
                let dn = nword(nw, tail, &d_view, w);
                let mw = mw_s[w];
                (dn & !mw) | (an & mw)
            }
        };
    }
    c.regs[dst].nan = c.nan[dst].as_ptr();
}
fn alloc_bufs(c: &mut CSiftVexprCtx, reg_bytes: usize) -> Result<(), SiftError> {
    unsafe {
        let bufs = allocate(c.cxt, reg_bytes * SIFT_VEXPR_MAX_REGS, 64, true)?.cast::<u8>();
        let scratch = match allocate(c.cxt, reg_bytes, 64, true) {
            Ok(p) => p.cast::<u8>(),
            Err(st) => {
                sift_host_free(bufs);
                return Err(st);
            }
        };
        if !c.bufs.is_null() {
            sift_host_free(c.bufs);
            sift_host_free(c.scratch);
        }
        c.bufs = bufs;
        c.scratch = scratch;
        c.reg_bytes = reg_bytes;
        Ok(())
    }
}
pub unsafe fn sift_rs_vexpr_ctx_new(
    cxt: *mut HostMemCtx,
    out: &mut *mut CSiftVexprCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { new_context(cxt) } {
        Ok(ctx) => {
            *out = ctx;
            SiftStatus::Ok
        }
        Err(e) => unsafe { crate::guard::write_error(err, &e) },
    }
}
pub(crate) unsafe fn new_context(cxt: *mut HostMemCtx) -> Result<*mut CSiftVexprCtx, SiftError> {
    unsafe {
        let ctx = allocate(cxt, size_of::<CSiftVexprCtx>(), 64, true)?.cast::<CSiftVexprCtx>();
        (*ctx).cxt = cxt;
        alloc_bufs(&mut *ctx, REG_BYTES_NARROW).inspect_err(|_| sift_host_free(ctx))?;
        Ok(ctx)
    }
}
pub unsafe fn sift_rs_vexpr_ctx_free_mem(c: *mut CSiftVexprCtx) {
    if c.is_null() {
        return;
    }
    unsafe {
        if !(*c).bufs.is_null() {
            sift_host_free((*c).bufs);
        }
        if !(*c).scratch.is_null() {
            sift_host_free((*c).scratch);
        }
        sift_host_free(c);
    }
}
pub(super) unsafe fn begin(
    ctx: &mut CSiftVexprCtx,
    prog: &CSiftVexprProg,
    active: *const u64,
    n: u16,
) -> Result<CSiftVexprRun, SiftError> {
    if prog.wide && ctx.reg_bytes < REG_BYTES_WIDE {
        alloc_bufs(ctx, REG_BYTES_WIDE)?;
    }
    let nw = usize::from(n).div_ceil(64);
    let tail = if n == 0 {
        0
    } else if (n & 63) == 0 {
        u64::MAX
    } else {
        (1u64 << (n & 63)) - 1
    };
    let act_s = unsafe { opt_slice(active, nw) };
    for (w, &act_w) in act_s.iter().enumerate() {
        let mask_w = ones(nw, tail, w);
        ctx.m[0].v[w] = act_w & mask_w;
        ctx.m[0].k[w] = mask_w;
    }
    let mut run: CSiftVexprRun = FromZeros::new_zeroed();
    run.n = n;
    run.nw = nw;
    run.tail = tail;
    run.fail.row = i32::MAX;
    Ok(run)
}
pub unsafe fn sift_rs_vexpr_cmp_finish(ctx: &mut CSiftVexprCtx, o: &CSiftVecOp, r: &CSiftVexprRun) {
    let n_u = usize::from(r.n);
    let a = ctx.regs[o.a as usize];
    let bk = (o.flags & VEXPR_FLAG_CONST_B) != 0;
    let b = if bk { a } else { ctx.regs[o.b as usize] };
    let av_view = unsafe { VecView::with_len(&a, n_u) };
    let bv_view = unsafe { VecView::with_len(&b, n_u) };
    let m = &mut ctx.m[o.dst as usize];
    for w in 0..r.nw {
        let (av, bv, an, bn) = (
            vword(r.nw, r.tail, &av_view, w),
            if bk {
                u64::MAX
            } else {
                vword(r.nw, r.tail, &bv_view, w)
            },
            nword(r.nw, r.tail, &av_view, w),
            if bk {
                0
            } else {
                nword(r.nw, r.tail, &bv_view, w)
            },
        );
        let known = av & bv;
        let nan = (an & (bv | bn)) | (bn & (av | an));
        m.k[w] = known | nan;
        m.v[w] = (m.v[w] & known) | (nan_cmp(o.aux, an, bn) & nan);
        if (o.flags & VEXPR_FLAG_DISTINCT) != 0 {
            let ow = ones(r.nw, r.tail, w);
            m.v[w] = ((av | an) | (bv | bn)) & !m.v[w] & ow;
            m.k[w] = ow;
        }
    }
}
pub unsafe fn sift_rs_vexpr_step(
    c: *mut CSiftVexprCtx,
    prog: &CSiftVexprProg,
    input: &CSiftVexprIn,
    run: &mut CSiftVexprRun,
) -> u32 {
    unsafe {
        let (ctx, p, inp, r) = (&mut *c, prog, input, run);
        let (n, n_usize, nw, tail) = (r.n, usize::from(r.n), r.nw, r.tail);
        while r.pc < p.n_ops {
            let op = &p.ops[r.pc as usize];
            r.pc += 1;
            let (dst, oa, ob, oc, act) = (
                op.dst as usize,
                op.a as usize,
                op.b as usize,
                op.c as usize,
                op.act as usize,
            );
            let (ty, ty_to) = (u32::from(op.r#type), u32::from(op.type_to));
            match op.op {
                VEXPR_LOAD_COL => {
                    let src = *inp.cols.add(op.aux as usize);
                    if ty == SVEC_STRVIEW && (src.r#type == SVEC_DICT32 || !src.dict.is_null()) {
                        own_reg(ctx, dst, SVEC_STRVIEW, 0, n);
                        r.src_a = src;
                        return VX_ACT_EXT_LOAD_STR_COL;
                    }
                    ctx.regs[dst] = src;
                    ctx.own[dst] = false;
                }
                VEXPR_LOAD_CONST => {
                    let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                    if ty == SVEC_STRVIEW {
                        return VX_ACT_EXT_LOAD_STR_CONST;
                    }
                    (*d_ptr).all_valid = true;
                    (*d_ptr).valid = ptr::null_mut();
                    let data = (*d_ptr).data;
                    match ty {
                        SVEC_I32 => {
                            let ptr: *mut i32 = data.cast();
                            opt_slice_mut(ptr, n_usize).fill(op.imm.imm_i64 as i32)
                        }
                        SVEC_I64 | SVEC_NUM64 => {
                            let ptr: *mut i64 = data.cast();
                            opt_slice_mut(ptr, n_usize).fill(op.imm.imm_i64)
                        }
                        SVEC_NUM128 => {
                            let ptr: *mut sift_abi::ffi::CSiftI128 = data.cast();
                            opt_slice_mut(ptr, n_usize)
                                .fill(sift_abi::ffi::CSiftI128::from(i128::from(op.imm.imm_i64)))
                        }
                        SVEC_DATUM => {
                            let ptr: *mut usize = data.cast();
                            opt_slice_mut(ptr, n_usize).fill(op.imm.value)
                        }
                        _ => {
                            let ptr: *mut f64 = data.cast();
                            opt_slice_mut(ptr, n_usize).fill(op.imm.imm_f64)
                        }
                    }
                }
                VEXPR_LOAD_NULL | VEXPR_INIT_NULL => {
                    own_reg(ctx, dst, ty, op.scale, n);
                    ctx.valid[dst].fill(0);
                }
                VEXPR_COPY => {
                    if dst == oa && ctx.own[dst] {
                        continue;
                    }
                    let a = ctx.regs[oa];
                    let av = VecView::with_len(&a, n_usize);
                    let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                    sift_pg_base::guard::copy_opt(
                        a.data.cast::<u8>(),
                        (*d_ptr).data.cast::<u8>(),
                        n_usize * esize(ty),
                    );
                    (*d_ptr).all_valid = a.all_valid;
                    if a.all_valid {
                        (*d_ptr).valid = ptr::null_mut();
                    } else if let Some(av_w) = av.valid() {
                        ctx.valid[dst][..nw].copy_from_slice(&av_w[..nw]);
                    }
                    put_nan(ctx, nw, tail, dst, &av, None);
                }
                VEXPR_BLEND => {
                    let s = ctx.regs[oa];
                    let sv_view = VecView::with_len(&s, n_usize);
                    let m_bits = ctx.m[oc].v;
                    put_nan(ctx, nw, tail, dst, &sv_view, Some(&m_bits[..nw]));
                    if ctx.regs[dst].all_valid {
                        ctx.regs[dst].valid = ctx.valid[dst].as_mut_ptr();
                        for w in 0..nw {
                            ctx.valid[dst][w] = ones(nw, tail, w);
                        }
                        ctx.regs[dst].all_valid = false;
                    }
                    for (w, &mw) in m_bits.iter().enumerate().take(nw) {
                        let sv = vword(nw, tail, &sv_view, w);
                        ctx.valid[dst][w] = (ctx.valid[dst][w] & !mw) | (sv & mw);
                    }
                    let mut d_view = VecViewMut::with_len(&mut ctx.regs[dst], n_usize);
                    let mask = &m_bits[..nw];
                    #[inline]
                    fn blend_lanes<T: Copy>(dst: &mut [T], src: &[T], mask: &[u64]) {
                        for (w, &mw) in mask.iter().enumerate() {
                            let base = 64 * w;
                            for bit in crate::common::iter_bits(mw) {
                                let idx = base + bit;
                                if idx >= dst.len() {
                                    break;
                                }
                                dst[idx] = src[idx];
                            }
                        }
                    }
                    match ty {
                        SVEC_I32 => blend_lanes(d_view.i32s_mut(), sv_view.i32s(), mask),
                        SVEC_NUM128 | SVEC_STRVIEW => {
                            blend_lanes(d_view.slice_mut::<[u64; 2]>(), sv_view.wide_raws(), mask)
                        }
                        _ => blend_lanes(d_view.u64s_mut(), sv_view.u64s(), mask),
                    }
                }
                VEXPR_CAST => {
                    let a = ctx.regs[oa];
                    let av = VecView::with_len(&a, n_usize);
                    let to_datum = ty_to == SVEC_DATUM;
                    let nan_valid = to_datum || ty_to == SVEC_F64;
                    let d_ptr = own_reg(ctx, dst, ty_to, op.scale, n);
                    for w in 0..nw {
                        let vw = vword(nw, tail, &av, w);
                        let nw_b = if nan_valid {
                            nword(nw, tail, &av, w)
                        } else {
                            0
                        };
                        ctx.valid[dst][w] = vw | nw_b;
                    }
                    let all_v = a.all_valid && (!nan_valid || a.nan.is_null());
                    let src = {
                        (*d_ptr).all_valid = all_v;
                        if all_v {
                            (*d_ptr).valid = ptr::null_mut();
                        }
                        if ty_to == SVEC_NUM128 {
                            (*d_ptr).nan = a.nan;
                        }
                        source_of(
                            ctx.scratch,
                            a.data,
                            (*d_ptr).data,
                            n,
                            esize(ty),
                            esize(ty_to),
                        )
                    };
                    if to_datum {
                        let act_v = ctx.m[act].v;
                        for (w, &aw) in act_v.iter().enumerate().take(nw) {
                            let present = vword(nw, tail, &av, w) | nword(nw, tail, &av, w);
                            r.chk[w] = aw & present;
                        }
                        r.src_a = a;
                        r.src_a.data = src.cast::<u8>().cast_mut();
                        return VX_ACT_EXT_CAST_DATUM;
                    }
                    exec_cast_values(
                        ty,
                        ty_to,
                        src.cast(),
                        (*d_ptr).data,
                        &av,
                        op.aux,
                        n_usize,
                        nw,
                        tail,
                    );
                }
                VEXPR_RESCALE => {
                    let a = ctx.regs[oa];
                    let av = VecView::with_len(&a, n_usize);
                    let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                    for w in 0..nw {
                        ctx.valid[dst][w] = vword(nw, tail, &av, w);
                    }
                    (*d_ptr).all_valid = a.all_valid;
                    if a.all_valid {
                        (*d_ptr).valid = ptr::null_mut();
                    }
                    (*d_ptr).nan = a.nan;
                    let mut dv = VecViewMut::with_len(&mut *d_ptr, n_usize);
                    if ty == SVEC_NUM64 {
                        let mul = pow10_i128(op.aux) as i64;
                        for (d, &x) in dv.i64s_mut().iter_mut().zip(av.i64s()) {
                            *d = x.wrapping_mul(mul);
                        }
                    } else {
                        let mul = pow10_i128(op.aux);
                        for (d, &x) in dv.i128s_mut().iter_mut().zip(av.i128s()) {
                            *d = x.wrapping_mul(mul);
                        }
                    }
                }
                VEXPR_ADD | VEXPR_SUB | VEXPR_MUL | VEXPR_DIV | VEXPR_MOD | VEXPR_NEG
                | VEXPR_ABS => {
                    let a = ctx.regs[oa];
                    let bk = (op.flags & VEXPR_FLAG_CONST_B) != 0;
                    let b = if bk { a } else { ctx.regs[ob] };
                    let av = VecView::with_len(&a, n_usize);
                    let bv = VecView::with_len(&b, n_usize);
                    let unary = op.op == VEXPR_NEG || op.op == VEXPR_ABS;
                    let all_v = a.all_valid && (bk || unary || b.all_valid);
                    let act_v = ctx.m[act].v;
                    let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                    if !a.nan.is_null() || (!bk && !unary && !b.nan.is_null()) {
                        for w in 0..nw {
                            ctx.nan[dst][w] = {
                                let an = nword(nw, tail, &av, w);
                                if bk || unary {
                                    an
                                } else {
                                    let bn = nword(nw, tail, &bv, w);
                                    (an | bn)
                                        & (vword(nw, tail, &av, w) | an)
                                        & (vword(nw, tail, &bv, w) | bn)
                                }
                            };
                        }
                        (*d_ptr).nan = ctx.nan[dst].as_ptr();
                    }
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let res = vword(nw, tail, &av, w)
                            & if bk || unary {
                                u64::MAX
                            } else {
                                vword(nw, tail, &bv, w)
                            };
                        if !all_v {
                            ctx.valid[dst][w] = res;
                        }
                        r.chk[w] = aw & res;
                    }
                    (*d_ptr).all_valid = all_v;
                    if all_v {
                        (*d_ptr).valid = ptr::null_mut();
                    }
                    match ty {
                        SVEC_I32 => {
                            if (op.flags & VEXPR_FLAG_INT2) != 0 {
                                r.src_a = a;
                                r.src_b = b;
                                return VX_ACT_EXT_ARITH_I16;
                            }
                            let (dst, pa, pb, chk) = (
                                (*d_ptr).data,
                                a.data.cast_const().cast(),
                                b.data.cast_const().cast(),
                                r.chk.as_ptr(),
                            );
                            exec_arith_i32(
                                op.op,
                                dst,
                                pa,
                                pb,
                                op.imm.imm_i64 as i32,
                                bk,
                                chk,
                                n,
                                &mut r.fail,
                            );
                        }
                        SVEC_I64 | SVEC_NUM64 => {
                            let (da, db) = (a.data.cast_const().cast(), b.data.cast_const().cast());
                            exec_arith_i64(
                                op.op,
                                (*d_ptr).data,
                                da,
                                db,
                                op.imm.imm_i64,
                                bk,
                                r.chk.as_ptr(),
                                n,
                                &mut r.fail,
                            );
                        }
                        SVEC_NUM128 => {
                            let mut dv = VecViewMut::with_len(&mut *d_ptr, n_usize);
                            exec_arith_i128(
                                op.op,
                                dv.i128s_mut(),
                                av.i128s(),
                                (!bk).then(|| bv.i128s()),
                                i128::from(op.imm.imm_i64),
                            );
                        }
                        SVEC_DATUM => {
                            r.src_a = a;
                            r.src_b = b;
                            return VX_ACT_EXT_NUM_ARITH;
                        }
                        _ => {
                            if (op.flags & VEXPR_FLAG_FLOAT4) != 0 && !unary {
                                r.src_a = a;
                                r.src_b = b;
                                return VX_ACT_EXT_ARITH_F32;
                            }
                            exec_arith_f64(
                                op.op,
                                (*d_ptr).data,
                                a.data.cast_const().cast(),
                                b.data.cast_const().cast(),
                                op.imm.imm_f64,
                                bk,
                                r.chk.as_ptr(),
                                n,
                                &mut r.fail,
                            );
                        }
                    }
                }
                VEXPR_CMP => {
                    let a = ctx.regs[oa];
                    let bk = (op.flags & VEXPR_FLAG_CONST_B) != 0;
                    let b = if bk { a } else { ctx.regs[ob] };
                    if ty == SVEC_DATUM {
                        return VX_ACT_EXT_CMP_NUM;
                    }
                    if ty == SVEC_STRVIEW {
                        return VX_ACT_EXT_CMP_STR;
                    }
                    let av = VecView::with_len(&a, n_usize);
                    let bv = VecView::with_len(&b, n_usize);
                    exec_cmp_vec(ty, op.aux, &av, &bv, bk, op, &mut ctx.m[dst].v);
                    sift_rs_vexpr_cmp_finish(&mut *ctx, &*op, &*r);
                }
                VEXPR_IN => {
                    let set = &*op.imm.set.cast::<CSiftInSet>();
                    let in_v = ctx.regs[oa];
                    let in_view = VecView::with_len(&in_v, n_usize);
                    let act_v = ctx.m[act].v;
                    let neg = (op.flags & VEXPR_FLAG_NOT_IN) != 0;
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let (valid, nan_w) = (
                            aw & vword(nw, tail, &in_view, w),
                            aw & nword(nw, tail, &in_view, w),
                        );
                        if set.empty {
                            ctx.m[dst].k[w] = aw;
                            ctx.m[dst].v[w] = if neg { aw } else { 0 };
                            continue;
                        }
                        let mut hit = if set.has_nan { nan_w } else { 0 };
                        let mut rows = valid;
                        while rows != 0 {
                            let bit = rows.trailing_zeros();
                            rows &= rows - 1;
                            if sift_in_set_has_row(&*set, &in_v, (64 * w as u32) + bit) {
                                hit |= 1u64 << bit;
                            }
                        }
                        let k = if set.has_null { hit } else { valid | nan_w };
                        ctx.m[dst].k[w] = k;
                        ctx.m[dst].v[w] = if neg { k & !hit } else { hit };
                    }
                }
                VEXPR_IS_NULL | VEXPR_MASK_IN | VEXPR_MASK_CONST => {
                    let minp_opt = if op.op == VEXPR_MASK_IN {
                        let minp = &*inp.masks.add(op.aux as usize);
                        let valid_s = (!minp.valid.is_null()).then(|| opt_slice(minp.valid, nw));
                        let bits_s = opt_slice(minp.bits, nw);
                        Some((valid_s, bits_s))
                    } else {
                        None
                    };
                    let reg_view =
                        (op.op == VEXPR_IS_NULL).then(|| VecView::with_len(&ctx.regs[oa], n_usize));
                    for w in 0..nw {
                        let ow = ones(nw, tail, w);
                        if op.op == VEXPR_MASK_CONST {
                            ctx.m[dst].v[w] = if op.aux > 0 { ow } else { 0 };
                            ctx.m[dst].k[w] = if op.aux >= 0 { ow } else { 0 };
                        } else if let Some((valid_s, bits_s)) = minp_opt {
                            let known = valid_s.map_or(u64::MAX, |vs| vs[w]) & ow;
                            ctx.m[dst].k[w] = known;
                            ctx.m[dst].v[w] = bits_s[w] & known;
                        } else if let Some(rv) = reg_view {
                            let valid = vword(nw, tail, &rv, w) | nword(nw, tail, &rv, w);
                            ctx.m[dst].v[w] = if op.aux != 0 { valid } else { ow & !valid };
                            ctx.m[dst].k[w] = ow;
                        }
                    }
                }
                VEXPR_MASK_CMP | VEXPR_MASK_AND | VEXPR_MASK_OR | VEXPR_MASK_NOT => {
                    let (a, b) = (
                        ctx.m[oa],
                        if op.op == VEXPR_MASK_NOT {
                            ctx.m[oa]
                        } else {
                            ctx.m[ob]
                        },
                    );
                    for w in 0..nw {
                        match op.op {
                            VEXPR_MASK_AND => {
                                let v = a.v[w] & b.v[w];
                                ctx.m[dst].v[w] = v;
                                ctx.m[dst].k[w] = v | (a.k[w] & !a.v[w]) | (b.k[w] & !b.v[w]);
                            }
                            VEXPR_MASK_OR => {
                                let v = a.v[w] | b.v[w];
                                ctx.m[dst].v[w] = v;
                                ctx.m[dst].k[w] = v | (a.k[w] & b.k[w]);
                            }
                            VEXPR_MASK_CMP => {
                                let distinct = (op.flags & VEXPR_FLAG_DISTINCT) != 0;
                                let known = a.k[w] & b.k[w];
                                let diff = a.v[w] ^ b.v[w];
                                ctx.m[dst].v[w] = if distinct {
                                    (diff & known) | (a.k[w] ^ b.k[w])
                                } else {
                                    (if op.aux == SCMP_NE { diff } else { !diff }) & known
                                };
                                ctx.m[dst].k[w] = if distinct { ones(nw, tail, w) } else { known };
                            }
                            _ => {
                                ctx.m[dst].v[w] = a.k[w] & !a.v[w];
                                ctx.m[dst].k[w] = a.k[w];
                            }
                        }
                    }
                }
                VEXPR_MASK_BLEND => {
                    let (a, mb) = (ctx.m[oa], ctx.m[oc].v);
                    for (w, &mw) in mb.iter().enumerate().take(nw) {
                        ctx.m[dst].v[w] = (ctx.m[dst].v[w] & !mw) | (a.v[w] & mw);
                        ctx.m[dst].k[w] = (ctx.m[dst].k[w] & !mw) | (a.k[w] & mw);
                    }
                }
                VEXPR_MASK_UNKNOWN => {
                    for w in 0..nw {
                        ctx.m[dst].v[w] = 0;
                        ctx.m[dst].k[w] = 0;
                    }
                }
                VEXPR_MASK_ISNULL => {
                    let a = ctx.m[oa];
                    for w in 0..nw {
                        let ow = ones(nw, tail, w);
                        ctx.m[dst].v[w] = (if op.aux != 0 { a.k[w] } else { !a.k[w] }) & ow;
                        ctx.m[dst].k[w] = ow;
                    }
                }
                VEXPR_DATE_TRUNC | VEXPR_EXTRACT => {
                    let a = ctx.regs[oa];
                    let av = VecView::with_len(&a, n_usize);
                    let d_ptr = own_reg(ctx, dst, ty_to, op.scale, n);
                    r.cal_src = source_of(
                        ctx.scratch,
                        a.data,
                        (*d_ptr).data,
                        n,
                        esize(ty),
                        esize(ty_to),
                    );
                    let act_v = ctx.m[act].v;
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let vw = vword(nw, tail, &av, w);
                        ctx.valid[dst][w] = vw;
                        r.chk[w] = aw & vw;
                    }
                    (*d_ptr).all_valid = false;
                    return VX_ACT_CALENDAR;
                }
                VEXPR_STR_UNARY | VEXPR_STR_SUBSTR | VEXPR_STR_CONCAT | VEXPR_JSONB_TEXT
                | VEXPR_STR_MATCH => {
                    return VX_ACT_EXT_OP;
                }
                VEXPR_SKIP_IF_EMPTY => {
                    if ctx.m[oa].v[..nw].iter().all(|&w| w == 0) {
                        r.pc = (r.pc as i32 + op.aux) as u16;
                    }
                }
                _ => {
                    let a = ctx.m[oa];
                    let b = if op.op == VEXPR_ACT_COPY || op.op == VEXPR_ACT_NOTVALID {
                        a
                    } else {
                        ctx.m[ob]
                    };
                    let rb_view = (op.op == VEXPR_ACT_NOTVALID)
                        .then(|| VecView::with_len(&ctx.regs[ob], n_usize));
                    for w in 0..nw {
                        let x = match op.op {
                            VEXPR_ACT_COPY => a.v[w],
                            VEXPR_ACT_AND => a.v[w] & b.v[w],
                            VEXPR_ACT_ANDN => a.v[w] & !b.v[w],
                            VEXPR_ACT_NOTFALSE => a.v[w] & (!b.k[w] | b.v[w]),
                            VEXPR_ACT_UNKNOWN => a.v[w] & !b.k[w],
                            _ => rb_view.map_or(0, |rbv| {
                                a.v[w] & !(vword(nw, tail, &rbv, w) | nword(nw, tail, &rbv, w))
                            }),
                        };
                        ctx.m[dst].v[w] = x;
                        ctx.m[dst].k[w] = ones(nw, tail, w);
                    }
                }
            }
        }
        if r.fail.row != i32::MAX {
            return VX_ACT_RAISE_FAIL;
        }
        if !p.out_is_bool {
            let out_reg = VecView::with_len(&ctx.regs[p.out as usize], n_usize);
            for w in 0..nw {
                if (nword(nw, tail, &out_reg, w) & ctx.m[0].v[w] & fail_live(r.fail.row, w)) != 0 {
                    return VX_ACT_REFUSE_NAN;
                }
            }
        }
        VX_ACT_DONE
    }
}
pub unsafe fn sift_rs_vexpr_finish_out(
    ctx: &CSiftVexprCtx,
    p: &CSiftVexprProg,
    out: *mut CSiftVexprOut,
) {
    unsafe {
        let idx = p.out as usize;
        let out = &mut *out;
        out.is_bool = p.out_is_bool;
        out.vec = if p.out_is_bool {
            ptr::null()
        } else {
            &ctx.regs[idx]
        };
        out.true_bits = if p.out_is_bool {
            ctx.m[idx].v.as_ptr()
        } else {
            ptr::null()
        };
        out.known_bits = if p.out_is_bool {
            ctx.m[idx].k.as_ptr()
        } else {
            ptr::null()
        };
    }
}
