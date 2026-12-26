//! Live C-ABI exports for `src/agg/vexpr/vexpr.h` VM execution, replacing `src/agg/vexpr/vexpr.c` (995 LOC).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::{
    CSiftVec, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
    SVEC_STRVIEW,
};
use crate::agg::exec::vexpr::kern::CVexprFail;
use crate::c_host::sift_host_free;

use crate::agg::exec::abi::vec::host_alloc_huge;
use crate::agg::exec::filter::eval::{CSiftInSet, sift_in_set_has_row};
use crate::agg::exec::vexpr::ops::{
    SCMP_NE, esize, exec_arith_f64, exec_arith_i32, exec_arith_i64, exec_arith_i128,
    exec_cast_values, exec_cmp_vec, fail_live, nan_cmp, nword, ones, pow10_i128, source_of, vword,
};
use crate::agg::exec::vexpr::types::{
    CSiftVecOp, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS, SIFT_VEXPR_MAX_REGS, VOP_ABS, VOP_ACT_AND,
    VOP_ACT_ANDN, VOP_ACT_COPY, VOP_ACT_NOTFALSE, VOP_ACT_NOTVALID, VOP_ACT_UNKNOWN, VOP_ADD,
    VOP_BLEND, VOP_CAST, VOP_CMP, VOP_COPY, VOP_DATE_TRUNC, VOP_DIV, VOP_EXTRACT, VOP_FLAG_CONST_B,
    VOP_FLAG_DISTINCT, VOP_FLAG_FLOAT4, VOP_FLAG_INT2, VOP_FLAG_NOT_IN, VOP_IN, VOP_INIT_NULL,
    VOP_IS_NULL, VOP_JSONB_TEXT, VOP_LOAD_COL, VOP_LOAD_CONST, VOP_LOAD_NULL, VOP_MASK_AND,
    VOP_MASK_BLEND, VOP_MASK_CMP, VOP_MASK_CONST, VOP_MASK_IN, VOP_MASK_ISNULL, VOP_MASK_NOT,
    VOP_MASK_OR, VOP_MASK_UNKNOWN, VOP_MOD, VOP_MUL, VOP_NEG, VOP_RESCALE, VOP_SKIP_IF_EMPTY,
    VOP_STR_CONCAT, VOP_STR_MATCH, VOP_STR_SUBSTR, VOP_STR_UNARY, VOP_SUB,
};

use crate::agg::exec::consts::VEC_PAD;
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

/// C-ABI mirror of `SiftVexprMaskIn`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprMaskIn {
    pub bits: *const u64,
    pub valid: *const u64,
}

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

/// Backing struct for opaque `SiftVexprCtx`.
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

/// Persistent step state for one `sift_vexpr_eval` invocation.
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

fn own_reg(c: &mut CSiftVexprCtx, reg: usize, ty: u32, scale: i16, n: u16) -> *mut CSiftVec {
    // SAFETY: `c.bufs` has `SIFT_VEXPR_MAX_REGS * c.reg_bytes` bytes.
    let data = unsafe { c.bufs.add(reg * c.reg_bytes) }.cast::<c_void>();
    let valid_p = c.valid[reg].as_mut_ptr();
    c.regs[reg] = CSiftVec {
        data,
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

unsafe fn put_nan(
    c: &mut CSiftVexprCtx,
    nw: usize,
    tail: u64,
    dst: usize,
    a: &CSiftVec,
    m: *const u64,
) {
    if a.nan.is_null() && (m.is_null() || c.regs[dst].nan.is_null()) {
        if m.is_null() {
            c.regs[dst].nan = ptr::null();
        }
        return;
    }
    let d_copy = c.regs[dst];
    for w in 0..nw {
        // SAFETY: reads `a` NaN word.
        let an = unsafe { nword(nw, tail, a, w) };
        c.nan[dst][w] = if m.is_null() {
            an
        } else {
            // SAFETY: reads `d` NaN word.
            let dn = unsafe { nword(nw, tail, &d_copy, w) };
            // SAFETY: `m` has `nw` readable words.
            let mw = unsafe { *m.add(w) };
            (dn & !mw) | (an & mw)
        };
    }
    c.regs[dst].nan = c.nan[dst].as_ptr();
}

unsafe fn alloc_bufs(
    c: &mut CSiftVexprCtx,
    reg_bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: allocates 64-byte aligned zeroed register buffers in `c.cxt`.
    let bufs = unsafe { host_alloc_huge(c.cxt, reg_bytes * SIFT_VEXPR_MAX_REGS, 64, true, err) }?
        .cast::<u8>();
    // SAFETY: allocates 64-byte aligned zeroed scratch buffer in `c.cxt`.
    let scratch = match unsafe { host_alloc_huge(c.cxt, reg_bytes, 64, true, err) } {
        Ok(p) => p.cast::<u8>(),
        Err(st) => {
            // SAFETY: frees `bufs` on failure.
            unsafe { sift_host_free(bufs.cast()) };
            return Err(st);
        }
    };
    if !c.bufs.is_null() {
        // SAFETY: frees old buffers.
        unsafe {
            sift_host_free(c.bufs.cast());
            sift_host_free(c.scratch.cast());
        }
    }
    c.bufs = bufs;
    c.scratch = scratch;
    c.reg_bytes = reg_bytes;
    Ok(())
}

/// Allocates a new `SiftVexprCtx` in `cxt`.
///
/// # Safety
/// `cxt`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_vexpr_ctx_new(
    cxt: *mut HostMemCtx,
    out: *mut *mut CSiftVexprCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates 64-byte aligned zeroed `CSiftVexprCtx`.
    let p =
        match unsafe { host_alloc_huge(cxt, core::mem::size_of::<CSiftVexprCtx>(), 64, true, err) }
        {
            Ok(ptr) => ptr.cast::<CSiftVexprCtx>(),
            Err(st) => return st,
        };
    // SAFETY: `p` is newly allocated and valid.
    let ctx = unsafe { &mut *p };
    ctx.cxt = cxt;
    // SAFETY: allocates initial narrow register file.
    if let Err(st) = unsafe { alloc_bufs(ctx, REG_BYTES_NARROW, err) } {
        // SAFETY: frees `p` on failure.
        unsafe { sift_host_free(p.cast()) };
        return st;
    }
    // SAFETY: `out` is writable.
    unsafe { *out = p };
    SiftStatus::Ok
}

/// Frees buffers and struct of `SiftVexprCtx` (after C deletes `batch_cxt`).
///
/// # Safety
/// `c` must be a valid `CSiftVexprCtx` pointer.
pub unsafe extern "C" fn sift_rs_vexpr_ctx_free_mem(c: *mut CSiftVexprCtx) {
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid; frees owned buffers and struct.
    unsafe {
        if !(*c).bufs.is_null() {
            sift_host_free((*c).bufs.cast());
        }
        if !(*c).scratch.is_null() {
            sift_host_free((*c).scratch.cast());
        }
        sift_host_free(c.cast());
    }
}

/// Initializes a `CSiftVexprRun` and widens register buffers if `prog.wide`.
///
/// # Safety
/// `c`, `prog`, `active`, `run`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_vexpr_begin(
    c: *mut CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    active: *const u64,
    n: u16,
    run: *mut CSiftVexprRun,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is valid.
    let ctx = unsafe { &mut *c };
    // SAFETY: `prog` is valid.
    let p = unsafe { &*prog };
    if p.wide && ctx.reg_bytes < REG_BYTES_WIDE {
        // SAFETY: widens register file to 16 bytes/lane.
        if let Err(st) = unsafe { alloc_bufs(ctx, REG_BYTES_WIDE, err) } {
            return st;
        }
    }
    let nw = usize::from(n).div_ceil(64);
    let tail = if n == 0 {
        0
    } else if (n & 63) == 0 {
        u64::MAX
    } else {
        (1u64 << (n & 63)) - 1
    };
    for w in 0..nw {
        let mask_w = ones(nw, tail, w);
        // SAFETY: `active` covers `nw` words.
        let act_w = unsafe { *active.add(w) };
        ctx.m[0].v[w] = act_w & mask_w;
        ctx.m[0].k[w] = mask_w;
    }
    // SAFETY: `run` is valid and writable.
    unsafe {
        (*run).pc = 0;
        (*run).n = n;
        (*run).nw = nw;
        (*run).tail = tail;
        (*run).fail = CVexprFail {
            row: i32::MAX,
            kind: 0,
            at: 0,
            host: ptr::null_mut(),
        };
        (*run).cal_src = ptr::null();
    }
    SiftStatus::Ok
}

/// Finalizes compare mask slot after an external comparison (`VX_ACT_EXT_CMP_NUM`/`STR`).
///
/// # Safety
/// `c`, `op`, and `run` must be valid pointers.
pub unsafe extern "C" fn sift_rs_vexpr_cmp_finish(
    c: *mut CSiftVexprCtx,
    op: *const CSiftVecOp,
    run: *const CSiftVexprRun,
) {
    // SAFETY: `c` is valid.
    let ctx = unsafe { &mut *c };
    // SAFETY: `op` is valid.
    let o = unsafe { &*op };
    // SAFETY: `run` is valid.
    let r = unsafe { &*run };
    let a = ctx.regs[o.a as usize];
    let bk = (o.flags & VOP_FLAG_CONST_B) != 0;
    let b = if bk { a } else { ctx.regs[o.b as usize] };
    let m = &mut ctx.m[o.dst as usize];
    for w in 0..r.nw {
        // SAFETY: reads valid/nan words for `a` and `b`.
        let (av, bv, an, bn) = unsafe {
            (
                vword(r.nw, r.tail, &a, w),
                if bk {
                    u64::MAX
                } else {
                    vword(r.nw, r.tail, &b, w)
                },
                nword(r.nw, r.tail, &a, w),
                if bk { 0 } else { nword(r.nw, r.tail, &b, w) },
            )
        };
        let known = av & bv;
        let nan = (an & (bv | bn)) | (bn & (av | an));
        m.k[w] = known | nan;
        m.v[w] = (m.v[w] & known) | (nan_cmp(o.aux, an, bn) & nan);
        if (o.flags & VOP_FLAG_DISTINCT) != 0 {
            let ow = ones(r.nw, r.tail, w);
            m.v[w] = ((av | an) | (bv | bn)) & !m.v[w] & ow;
            m.k[w] = ow;
        }
    }
}

/// Advances the vectorized expression VM until completion or until a PG ext/calendar/error action
/// must run in C (`src/host_pg/agg_exec_shells.c`).
///
/// # Safety
/// `c`, `prog`, `input`, and `run` must be valid pointers.
pub unsafe extern "C" fn sift_rs_vexpr_step(
    c: *mut CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    input: *const CSiftVexprIn,
    run: *mut CSiftVexprRun,
) -> u32 {
    // SAFETY: `c` is valid.
    let ctx = unsafe { &mut *c };
    // SAFETY: `prog` is valid.
    let p = unsafe { &*prog };
    // SAFETY: `input` is valid.
    let inp = unsafe { &*input };
    // SAFETY: `run` is valid.
    let r = unsafe { &mut *run };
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
            VOP_LOAD_COL => {
                // SAFETY: `inp.cols` covers `op.aux`.
                let src = unsafe { *inp.cols.add(op.aux as usize) };
                if ty == SVEC_STRVIEW && (src.r#type == SVEC_DICT32 || !src.dict.is_null()) {
                    own_reg(ctx, dst, SVEC_STRVIEW, 0, n);
                    r.src_a = src;
                    return VX_ACT_EXT_LOAD_STR_COL;
                }
                ctx.regs[dst] = src;
                ctx.own[dst] = false;
            }
            VOP_LOAD_CONST => {
                let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                if ty == SVEC_STRVIEW {
                    return VX_ACT_EXT_LOAD_STR_CONST;
                }
                // SAFETY: fills constant lanes in `d_ptr`.
                unsafe {
                    (*d_ptr).all_valid = true;
                    (*d_ptr).valid = ptr::null_mut();
                    match ty {
                        SVEC_I32 => slice::from_raw_parts_mut((*d_ptr).data.cast::<i32>(), n_usize)
                            .fill(op.imm.imm_i64 as i32),
                        SVEC_I64 | SVEC_NUM64 => {
                            slice::from_raw_parts_mut((*d_ptr).data.cast::<i64>(), n_usize)
                                .fill(op.imm.imm_i64)
                        }
                        SVEC_NUM128 => {
                            slice::from_raw_parts_mut((*d_ptr).data.cast::<i128>(), n_usize)
                                .fill(i128::from(op.imm.imm_i64))
                        }
                        SVEC_DATUM => {
                            slice::from_raw_parts_mut((*d_ptr).data.cast::<usize>(), n_usize)
                                .fill(op.imm.value)
                        }
                        _ => slice::from_raw_parts_mut((*d_ptr).data.cast::<f64>(), n_usize)
                            .fill(op.imm.imm_f64),
                    }
                }
            }
            VOP_LOAD_NULL | VOP_INIT_NULL => {
                own_reg(ctx, dst, ty, op.scale, n);
                ctx.valid[dst].fill(0);
            }
            VOP_COPY => {
                if dst == oa && ctx.own[dst] {
                    continue;
                }
                let a = ctx.regs[oa];
                let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                // SAFETY: copies register bytes and validity into owned `dst`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        a.data.cast::<u8>(),
                        (*d_ptr).data.cast::<u8>(),
                        n_usize * esize(ty),
                    );
                    (*d_ptr).all_valid = a.all_valid;
                    if a.all_valid {
                        (*d_ptr).valid = ptr::null_mut();
                    } else {
                        for w in 0..nw {
                            ctx.valid[dst][w] = *a.valid.add(w);
                        }
                    }
                    put_nan(ctx, nw, tail, dst, &a, ptr::null());
                }
            }
            VOP_BLEND => {
                let s = ctx.regs[oa];
                let m_bits = ctx.m[oc].v;
                // SAFETY: blends NaN bitmap under `m_bits`.
                unsafe { put_nan(ctx, nw, tail, dst, &s, m_bits.as_ptr()) };
                if ctx.regs[dst].all_valid {
                    ctx.regs[dst].valid = ctx.valid[dst].as_mut_ptr();
                    for w in 0..nw {
                        ctx.valid[dst][w] = ones(nw, tail, w);
                    }
                    ctx.regs[dst].all_valid = false;
                }
                for (w, &mw) in m_bits.iter().enumerate().take(nw) {
                    // SAFETY: reads `s` valid word.
                    let sv = unsafe { vword(nw, tail, &s, w) };
                    ctx.valid[dst][w] = (ctx.valid[dst][w] & !mw) | (sv & mw);
                }
                let (d_data, s_data) = (ctx.regs[dst].data, s.data);
                for (w, &mw) in m_bits.iter().enumerate().take(nw) {
                    let mut bits = mw;
                    while bits != 0 {
                        let idx = 64 * w + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if idx >= n_usize {
                            break;
                        }
                        // SAFETY: blends element `idx` from `s_data` into `d_data`.
                        unsafe {
                            if ty == SVEC_I32 {
                                *d_data.cast::<i32>().add(idx) = *s_data.cast::<i32>().add(idx);
                            } else if ty == SVEC_NUM128 || ty == SVEC_STRVIEW {
                                *d_data.cast::<[u64; 2]>().add(idx) =
                                    *s_data.cast::<[u64; 2]>().add(idx);
                            } else {
                                *d_data.cast::<u64>().add(idx) = *s_data.cast::<u64>().add(idx);
                            }
                        }
                    }
                }
            }
            VOP_CAST => {
                let a = ctx.regs[oa];
                let to_datum = ty_to == SVEC_DATUM;
                let nan_valid = to_datum || ty_to == SVEC_F64;
                let d_ptr = own_reg(ctx, dst, ty_to, op.scale, n);
                for w in 0..nw {
                    // SAFETY: combines valid and optional NaN words of `a`.
                    let vw = unsafe { vword(nw, tail, &a, w) };
                    let nw_b = if nan_valid {
                        // SAFETY: reads NaN word of `a`.
                        unsafe { nword(nw, tail, &a, w) }
                    } else {
                        0
                    };
                    ctx.valid[dst][w] = vw | nw_b;
                }
                let all_v = a.all_valid && (!nan_valid || a.nan.is_null());
                // SAFETY: updates `d_ptr` metadata and copies to scratch if widening in place.
                let src = unsafe {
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
                        // SAFETY: reads `a` valid and NaN words.
                        let present = unsafe { vword(nw, tail, &a, w) | nword(nw, tail, &a, w) };
                        r.chk[w] = aw & present;
                    }
                    r.src_a = a;
                    r.src_a.data = src.cast_mut();
                    return VX_ACT_EXT_CAST_DATUM;
                }
                // SAFETY: executes numeric/int/float cast.
                unsafe {
                    exec_cast_values(ty, ty_to, src, (*d_ptr).data, &a, op.aux, n_usize, nw, tail)
                };
            }
            VOP_RESCALE => {
                let a = ctx.regs[oa];
                let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                for w in 0..nw {
                    // SAFETY: copies valid words.
                    ctx.valid[dst][w] = unsafe { vword(nw, tail, &a, w) };
                }
                // SAFETY: updates `d_ptr` metadata and rescales values.
                unsafe {
                    (*d_ptr).all_valid = a.all_valid;
                    if a.all_valid {
                        (*d_ptr).valid = ptr::null_mut();
                    }
                    (*d_ptr).nan = a.nan;
                    if ty == SVEC_NUM64 {
                        let mul = pow10_i128(op.aux) as i64;
                        let xs = slice::from_raw_parts(a.data.cast::<i64>(), n_usize);
                        let ds = slice::from_raw_parts_mut((*d_ptr).data.cast::<i64>(), n_usize);
                        for i in 0..n_usize {
                            ds[i] = xs[i].wrapping_mul(mul);
                        }
                    } else {
                        let mul = pow10_i128(op.aux);
                        let xs = slice::from_raw_parts(a.data.cast::<i128>(), n_usize);
                        let ds = slice::from_raw_parts_mut((*d_ptr).data.cast::<i128>(), n_usize);
                        for i in 0..n_usize {
                            ds[i] = xs[i].wrapping_mul(mul);
                        }
                    }
                }
            }
            VOP_ADD | VOP_SUB | VOP_MUL | VOP_DIV | VOP_MOD | VOP_NEG | VOP_ABS => {
                let a = ctx.regs[oa];
                let bk = (op.flags & VOP_FLAG_CONST_B) != 0;
                let b = if bk { a } else { ctx.regs[ob] };
                let unary = op.op == VOP_NEG || op.op == VOP_ABS;
                let all_v = a.all_valid && (bk || unary || b.all_valid);
                let act_v = ctx.m[act].v;
                let d_ptr = own_reg(ctx, dst, ty, op.scale, n);
                if !a.nan.is_null() || (!bk && !unary && !b.nan.is_null()) {
                    for w in 0..nw {
                        // SAFETY: propagates NaN masks for binary/unary arithmetic.
                        ctx.nan[dst][w] = unsafe {
                            let an = nword(nw, tail, &a, w);
                            if bk || unary {
                                an
                            } else {
                                let bn = nword(nw, tail, &b, w);
                                (an | bn)
                                    & (vword(nw, tail, &a, w) | an)
                                    & (vword(nw, tail, &b, w) | bn)
                            }
                        };
                    }
                    // SAFETY: sets `d_ptr.nan`.
                    unsafe { (*d_ptr).nan = ctx.nan[dst].as_ptr() };
                }
                for (w, &aw) in act_v.iter().enumerate().take(nw) {
                    // SAFETY: computes combined valid word.
                    let res = unsafe {
                        vword(nw, tail, &a, w)
                            & if bk || unary {
                                u64::MAX
                            } else {
                                vword(nw, tail, &b, w)
                            }
                    };
                    if !all_v {
                        ctx.valid[dst][w] = res;
                    }
                    r.chk[w] = aw & res;
                }
                // SAFETY: updates `all_valid` / `valid` on `d_ptr`.
                unsafe {
                    (*d_ptr).all_valid = all_v;
                    if all_v {
                        (*d_ptr).valid = ptr::null_mut();
                    }
                }
                match ty {
                    SVEC_I32 => {
                        if (op.flags & VOP_FLAG_INT2) != 0 {
                            r.src_a = a;
                            r.src_b = b;
                            return VX_ACT_EXT_ARITH_I16;
                        }
                        // SAFETY: runs Rust `i32` arithmetic kernel.
                        unsafe {
                            exec_arith_i32(
                                op.op,
                                (*d_ptr).data,
                                a.data,
                                b.data,
                                op.imm.imm_i64 as i32,
                                bk,
                                r.chk.as_ptr(),
                                n,
                                &mut r.fail,
                            );
                        }
                    }
                    SVEC_I64 | SVEC_NUM64 => {
                        // SAFETY: runs Rust `i64` arithmetic kernel.
                        unsafe {
                            exec_arith_i64(
                                op.op,
                                (*d_ptr).data,
                                a.data,
                                b.data,
                                op.imm.imm_i64,
                                bk,
                                r.chk.as_ptr(),
                                n,
                                &mut r.fail,
                            );
                        }
                    }
                    SVEC_NUM128 => {
                        // SAFETY: runs 128-bit arithmetic.
                        unsafe {
                            exec_arith_i128(
                                op.op,
                                (*d_ptr).data,
                                a.data,
                                b.data,
                                i128::from(op.imm.imm_i64),
                                bk,
                                n_usize,
                            );
                        }
                    }
                    SVEC_DATUM => {
                        r.src_a = a;
                        r.src_b = b;
                        return VX_ACT_EXT_NUM_ARITH;
                    }
                    _ => {
                        if (op.flags & VOP_FLAG_FLOAT4) != 0 && !unary {
                            r.src_a = a;
                            r.src_b = b;
                            return VX_ACT_EXT_ARITH_F32;
                        }
                        // SAFETY: runs Rust `f64` arithmetic kernel.
                        unsafe {
                            exec_arith_f64(
                                op.op,
                                (*d_ptr).data,
                                a.data,
                                b.data,
                                op.imm.imm_f64,
                                bk,
                                r.chk.as_ptr(),
                                n,
                                &mut r.fail,
                            );
                        }
                    }
                }
            }
            VOP_CMP => {
                let a = ctx.regs[oa];
                let bk = (op.flags & VOP_FLAG_CONST_B) != 0;
                let b = if bk { a } else { ctx.regs[ob] };
                if ty == SVEC_DATUM {
                    return VX_ACT_EXT_CMP_NUM;
                }
                if ty == SVEC_STRVIEW {
                    return VX_ACT_EXT_CMP_STR;
                }
                // SAFETY: runs comparison into `ctx.m[dst].v`.
                unsafe { exec_cmp_vec(ty, op.aux, &a, &b, bk, op, n_usize, &mut ctx.m[dst].v) };
                // SAFETY: finalizes 3VL/NaN/DISTINCT bits.
                unsafe { sift_rs_vexpr_cmp_finish(ctx, op, r) };
            }
            VOP_IN => {
                // SAFETY: `op.imm.set` is a valid `CSiftInSet *`.
                let set = unsafe { &*op.imm.set.cast::<CSiftInSet>() };
                let in_v = ctx.regs[oa];
                let act_v = ctx.m[act].v;
                let neg = (op.flags & VOP_FLAG_NOT_IN) != 0;
                for (w, &aw) in act_v.iter().enumerate().take(nw) {
                    // SAFETY: reads `in_v` valid and NaN words.
                    let (valid, nan_w) = unsafe {
                        (
                            aw & vword(nw, tail, &in_v, w),
                            aw & nword(nw, tail, &in_v, w),
                        )
                    };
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
                        // SAFETY: probes `set` at row `64*w + bit`.
                        if unsafe { sift_in_set_has_row(set, &in_v, (64 * w as u32) + bit) } {
                            hit |= 1u64 << bit;
                        }
                    }
                    let k = if set.has_null { hit } else { valid | nan_w };
                    ctx.m[dst].k[w] = k;
                    ctx.m[dst].v[w] = if neg { k & !hit } else { hit };
                }
            }
            VOP_IS_NULL | VOP_MASK_IN | VOP_MASK_CONST => {
                for w in 0..nw {
                    let ow = ones(nw, tail, w);
                    if op.op == VOP_MASK_CONST {
                        ctx.m[dst].v[w] = if op.aux > 0 { ow } else { 0 };
                        ctx.m[dst].k[w] = if op.aux >= 0 { ow } else { 0 };
                    } else if op.op == VOP_MASK_IN {
                        // SAFETY: reads mask input `inp.masks[op.aux]`.
                        unsafe {
                            let minp = &*inp.masks.add(op.aux as usize);
                            let known = (if minp.valid.is_null() {
                                u64::MAX
                            } else {
                                *minp.valid.add(w)
                            }) & ow;
                            ctx.m[dst].k[w] = known;
                            ctx.m[dst].v[w] = *minp.bits.add(w) & known;
                        }
                    } else {
                        let reg = ctx.regs[oa];
                        // SAFETY: reads `reg` valid and NaN words.
                        let valid = unsafe { vword(nw, tail, &reg, w) | nword(nw, tail, &reg, w) };
                        ctx.m[dst].v[w] = if op.aux != 0 { valid } else { ow & !valid };
                        ctx.m[dst].k[w] = ow;
                    }
                }
            }
            VOP_MASK_CMP | VOP_MASK_AND | VOP_MASK_OR | VOP_MASK_NOT => {
                let (a, b) = (
                    ctx.m[oa],
                    if op.op == VOP_MASK_NOT {
                        ctx.m[oa]
                    } else {
                        ctx.m[ob]
                    },
                );
                for w in 0..nw {
                    match op.op {
                        VOP_MASK_AND => {
                            let v = a.v[w] & b.v[w];
                            ctx.m[dst].v[w] = v;
                            ctx.m[dst].k[w] = v | (a.k[w] & !a.v[w]) | (b.k[w] & !b.v[w]);
                        }
                        VOP_MASK_OR => {
                            let v = a.v[w] | b.v[w];
                            ctx.m[dst].v[w] = v;
                            ctx.m[dst].k[w] = v | (a.k[w] & b.k[w]);
                        }
                        VOP_MASK_CMP => {
                            let distinct = (op.flags & VOP_FLAG_DISTINCT) != 0;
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
            VOP_MASK_BLEND => {
                let (a, mb) = (ctx.m[oa], ctx.m[oc].v);
                for (w, &mw) in mb.iter().enumerate().take(nw) {
                    ctx.m[dst].v[w] = (ctx.m[dst].v[w] & !mw) | (a.v[w] & mw);
                    ctx.m[dst].k[w] = (ctx.m[dst].k[w] & !mw) | (a.k[w] & mw);
                }
            }
            VOP_MASK_UNKNOWN => {
                for w in 0..nw {
                    ctx.m[dst].v[w] = 0;
                    ctx.m[dst].k[w] = 0;
                }
            }
            VOP_MASK_ISNULL => {
                let a = ctx.m[oa];
                for w in 0..nw {
                    let ow = ones(nw, tail, w);
                    ctx.m[dst].v[w] = (if op.aux != 0 { a.k[w] } else { !a.k[w] }) & ow;
                    ctx.m[dst].k[w] = ow;
                }
            }
            VOP_DATE_TRUNC | VOP_EXTRACT => {
                let a = ctx.regs[oa];
                let d_ptr = own_reg(ctx, dst, ty_to, op.scale, n);
                // SAFETY: copies to scratch if widening in place.
                r.cal_src = unsafe {
                    source_of(
                        ctx.scratch,
                        a.data,
                        (*d_ptr).data,
                        n,
                        esize(ty),
                        esize(ty_to),
                    )
                };
                let act_v = ctx.m[act].v;
                for (w, &aw) in act_v.iter().enumerate().take(nw) {
                    // SAFETY: reads `a` valid word.
                    let vw = unsafe { vword(nw, tail, &a, w) };
                    ctx.valid[dst][w] = vw;
                    r.chk[w] = aw & vw;
                }
                // SAFETY: `d_ptr` is valid.
                unsafe { (*d_ptr).all_valid = false };
                return VX_ACT_CALENDAR;
            }
            VOP_STR_UNARY | VOP_STR_SUBSTR | VOP_STR_CONCAT | VOP_JSONB_TEXT | VOP_STR_MATCH => {
                return VX_ACT_EXT_OP;
            }
            VOP_SKIP_IF_EMPTY => {
                if ctx.m[oa].v[..nw].iter().all(|&w| w == 0) {
                    r.pc = (r.pc as i32 + op.aux) as u16;
                }
            }
            _ => {
                let a = ctx.m[oa];
                let b = if op.op == VOP_ACT_COPY || op.op == VOP_ACT_NOTVALID {
                    a
                } else {
                    ctx.m[ob]
                };
                for w in 0..nw {
                    let x = match op.op {
                        VOP_ACT_COPY => a.v[w],
                        VOP_ACT_AND => a.v[w] & b.v[w],
                        VOP_ACT_ANDN => a.v[w] & !b.v[w],
                        VOP_ACT_NOTFALSE => a.v[w] & (!b.k[w] | b.v[w]),
                        VOP_ACT_UNKNOWN => a.v[w] & !b.k[w],
                        _ => {
                            let rb = ctx.regs[ob];
                            // SAFETY: reads `rb` valid and NaN words.
                            a.v[w] & !unsafe { vword(nw, tail, &rb, w) | nword(nw, tail, &rb, w) }
                        }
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
        let out_reg = &ctx.regs[p.out as usize];
        for w in 0..nw {
            // SAFETY: checks if any live output row is a numeric NaN.
            if (unsafe { nword(nw, tail, out_reg, w) } & ctx.m[0].v[w] & fail_live(r.fail.row, w))
                != 0
            {
                return VX_ACT_REFUSE_NAN;
            }
        }
    }
    VX_ACT_DONE
}

/// Populates `SiftVexprOut` after `VX_ACT_DONE`.
///
/// # Safety
/// `c`, `prog`, and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_vexpr_finish_out(
    c: *const CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    out: *mut CSiftVexprOut,
) {
    // SAFETY: `c` is valid.
    let ctx = unsafe { &*c };
    // SAFETY: `prog` is valid.
    let p = unsafe { &*prog };
    let idx = p.out as usize;
    // SAFETY: `out` is valid and writable.
    unsafe {
        (*out).is_bool = p.out_is_bool;
        (*out).vec = if p.out_is_bool {
            ptr::null()
        } else {
            &ctx.regs[idx]
        };
        (*out).true_bits = if p.out_is_bool {
            ctx.m[idx].v.as_ptr()
        } else {
            ptr::null()
        };
        (*out).known_bits = if p.out_is_bool {
            ctx.m[idx].k.as_ptr()
        } else {
            ptr::null()
        };
    }
}
