use crate::abi::vec::allocate;
use crate::abi::vec::{SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::c::sift_host_free;
use crate::consts::VEC_PAD;
use crate::filter::eval::{CSiftInSet, sift_in_set_has_row};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::vexpr::kern::CVexprFail;
use crate::vexpr::ops::{
    SCMP_NE, arith_opcode_of, esize, exec_arith_f64, exec_arith_i128, exec_cast_values, exec_cmp_vec, fail_live,
    nan_cmp, nword, ones, pow10_i128, vword,
};
use crate::vexpr::types::{
    CSiftVecOp, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS, SIFT_VEXPR_MAX_REGS, VEXPR_ABS, VEXPR_ACT_AND, VEXPR_ACT_ANDN,
    VEXPR_ACT_COPY, VEXPR_ACT_NOTFALSE, VEXPR_ACT_NOTVALID, VEXPR_ACT_UNKNOWN, VEXPR_ADD, VEXPR_BLEND, VEXPR_CAST,
    VEXPR_CMP, VEXPR_COPY, VEXPR_DATE_TRUNC, VEXPR_DIV, VEXPR_EXTRACT, VEXPR_FLAG_CONST_B, VEXPR_FLAG_DISTINCT,
    VEXPR_FLAG_FLOAT4, VEXPR_FLAG_INT2, VEXPR_FLAG_NOT_IN, VEXPR_IN, VEXPR_INIT_NULL, VEXPR_IS_NULL, VEXPR_JSONB_TEXT,
    VEXPR_LOAD_COL, VEXPR_LOAD_CONST, VEXPR_LOAD_NULL, VEXPR_MASK_AND, VEXPR_MASK_BLEND, VEXPR_MASK_CMP,
    VEXPR_MASK_CONST, VEXPR_MASK_IN, VEXPR_MASK_ISNULL, VEXPR_MASK_NOT, VEXPR_MASK_OR, VEXPR_MASK_UNKNOWN, VEXPR_MOD,
    VEXPR_MUL, VEXPR_NEG, VEXPR_RESCALE, VEXPR_SKIP_IF_EMPTY, VEXPR_STR_CONCAT, VEXPR_STR_MATCH, VEXPR_STR_SUBSTR,
    VEXPR_STR_UNARY, VEXPR_SUB,
};
use crate::views::{VecView, VecViewMut};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
const REG_BYTES_NARROW: usize = VEC_LEN * 8 + VEC_PAD;
const REG_BYTES_WIDE: usize = VEC_LEN * 16 + VEC_PAD;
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
pub(super) struct VexprInput<'a>(&'a CSiftVexprIn);
impl<'a> VexprInput<'a> {
    #[inline]
    pub(super) unsafe fn from_raw(raw: *const CSiftVexprIn) -> Result<Self, SiftError> {
        unsafe { raw.as_ref() }.map(Self).ok_or_else(|| SiftError::invariant("missing vexpr input"))
    }
    #[inline]
    fn col(&self, idx: usize) -> CSiftVec {
        unsafe { *self.0.cols.add(idx) }
    }
    #[inline]
    fn mask(&self, idx: usize, nw: usize) -> (Option<&'a [u64]>, &'a [u64]) {
        unsafe {
            let m = &*self.0.masks.add(idx);
            ((!m.valid.is_null()).then(|| opt_slice(m.valid, nw)), opt_slice(m.bits, nw))
        }
    }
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
    regs: [CSiftVec; SIFT_VEXPR_MAX_REGS],
    own: [bool; SIFT_VEXPR_MAX_REGS],
    valid: [[u64; VEC_WORDS]; SIFT_VEXPR_MAX_REGS],
    nan: [[u64; VEC_WORDS]; SIFT_VEXPR_MAX_REGS],
    m: [CVMask; SIFT_VEXPR_MAX_MASKS],
    bufs: *mut u8,
    scratch: *mut u8,
    reg_bytes: usize,
    cxt: *mut HostMemCtx,
    batch_cxt: *mut HostMemCtx,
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
}
sift_pg_base::from_zeros!(CSiftVexprRun);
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
#[inline]
fn op_imm_scalars(op: &CSiftVecOp) -> (i64, usize, f64) {
    // SAFETY: `imm_i64`, `value`, and `imm_f64` are plain scalar union fields.
    unsafe { (op.imm.imm_i64, op.imm.value, op.imm.imm_f64) }
}
#[repr(C)]
pub(super) struct VexprExtReq {
    cxt: *mut sift_abi::HostMemCtx,
    batch_cxt: *mut *mut HostMemCtx,
    d: *mut c_void,
    valid: *mut u64,
    src_a: *const c_void,
    src_b: *const c_void,
    reg_a: *const c_void,
    reg_b: *const c_void,
    regs: *mut c_void,
    own: *mut bool,
    valid_all: *mut c_void,
    bufs: *mut u8,
    scratch: *mut u8,
    reg_bytes: usize,
    op: *const sift_abi::PgNode,
    act_v: *const u64,
    dst_v: *mut u64,
    dst_k: *mut u64,
    chk: *const u64,
    fail: *mut c_void,
    act: u32,
    n: u16,
}
impl CSiftVexprCtx {
    pub(super) fn reg_mut(&mut self, reg: usize) -> &mut CSiftVec {
        &mut self.regs[reg]
    }
    pub(super) fn batch_cxt(&self) -> *mut HostMemCtx {
        self.batch_cxt
    }
    pub(super) fn reset_batch_cxt(&mut self) -> Result<(), SiftError> {
        if !self.batch_cxt.is_null() {
            // SAFETY: `self.batch_cxt` is managed by this live context and C vector ops.
            unsafe { sift_pg_base::pg::mcxt::host_mcxt_reset(self.batch_cxt)? };
        }
        Ok(())
    }
    pub(super) fn build_ext_req(&mut self, op: &CSiftVecOp, run: &mut CSiftVexprRun, act: u32, n: u16) -> VexprExtReq {
        let (dst, oa) = (usize::from(op.dst), usize::from(op.a));
        let ob = if (op.flags & VEXPR_FLAG_CONST_B) != 0 { oa } else { usize::from(op.b) };
        VexprExtReq {
            cxt: self.cxt,
            batch_cxt: &raw mut self.batch_cxt,
            d: (&raw mut self.regs[dst]).cast(),
            valid: self.valid[dst].as_mut_ptr(),
            src_a: (&raw const run.src_a).cast(),
            src_b: (&raw const run.src_b).cast(),
            reg_a: (&raw const self.regs[oa]).cast(),
            reg_b: (&raw const self.regs[ob]).cast(),
            regs: self.regs.as_mut_ptr().cast(),
            own: self.own.as_mut_ptr(),
            valid_all: self.valid.as_mut_ptr().cast(),
            bufs: self.bufs,
            scratch: self.scratch,
            reg_bytes: self.reg_bytes,
            op: ptr::from_ref(op).cast(),
            act_v: self.m[usize::from(op.act)].v.as_ptr(),
            dst_v: self.m[dst].v.as_mut_ptr(),
            dst_k: self.m[dst].k.as_mut_ptr(),
            chk: run.chk.as_ptr(),
            fail: (&raw mut run.fail).cast(),
            act,
            n,
        }
    }
    #[inline]
    fn reg_buf(&self, reg: usize) -> *mut u8 {
        // SAFETY: `new_context`/`alloc_bufs` allocates `SIFT_VEXPR_MAX_REGS * self.reg_bytes` bytes.
        unsafe { self.bufs.add(reg * self.reg_bytes) }
    }
    #[inline]
    fn own_reg(&mut self, reg: usize, ty: u32, scale: i16, n: u16) -> Result<(), SiftError> {
        let data = self.reg_buf(reg);
        let valid_p = self.valid[reg].as_mut_ptr();
        self.regs[reg] = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                data,
                valid: valid_p,
                len: n,
                dense: true,
                r#type: ty,
                scale,
                ..Default::default()
            })
        }?;
        self.own[reg] = true;
        Ok(())
    }
    #[inline]
    fn reg_view(&self, reg: usize, n: usize) -> VecView<'_> {
        // SAFETY: `self.regs` holds valid vectors populated by `own_reg` or `step` for `n` rows.
        unsafe { VecView::with_len(&self.regs[reg], n) }
    }
    #[inline]
    fn own_view_mut(&mut self, reg: usize, n: usize) -> VecViewMut<'_> {
        // SAFETY: `own_reg` backed `self.regs[reg]` with an exclusive owned slice of `self.bufs`.
        unsafe { VecViewMut::with_len(&mut self.regs[reg], n) }
    }
    /// Copies `dst`'s buffer into `self.scratch` when `a` (or optional `b`) aliases `dst`.
    fn detach_alias(
        &mut self,
        a: &mut CSiftVec,
        mut b: Option<&mut CSiftVec>,
        dst: usize,
        bytes: usize,
    ) -> Result<(), SiftError> {
        let dst_buf = self.reg_buf(dst).cast_const();
        let alias_a = ptr::eq(a.data_mut_ptr().cast_const(), dst_buf);
        let alias_b = b.as_ref().is_some_and(|bv| ptr::eq(bv.data_mut_ptr().cast_const(), dst_buf));
        if alias_a || alias_b {
            // SAFETY: `dst_buf` and `self.scratch` are disjoint owned buffers of at least `self.reg_bytes`.
            unsafe { sift_pg_base::guard::copy_opt(dst_buf, self.scratch, bytes.min(self.reg_bytes)) };
            if alias_a {
                *a = unsafe { CSiftVec::from_parts(CSiftVecParts { data: self.scratch, ..a.parts() }) }?;
            }
            if alias_b && let Some(bv) = b.as_deref_mut() {
                *bv = unsafe { CSiftVec::from_parts(CSiftVecParts { data: self.scratch, ..bv.parts() }) }?;
            }
        }
        Ok(())
    }
    fn put_nan(
        &mut self,
        nw: usize,
        tail: u64,
        dst: usize,
        a: &VecView<'_>,
        m: Option<&[u64]>,
    ) -> Result<(), SiftError> {
        if a.nan().is_none() && (m.is_none() || self.regs[dst].nan_ptr().is_null()) {
            if m.is_none() {
                self.regs[dst].clear_nan();
            }
            return Ok(());
        }
        let d_copy = self.regs[dst];
        // SAFETY: `self.regs[dst]` holds valid metadata for `a.len()` rows.
        let d_view = unsafe { VecView::with_len(&d_copy, a.len()) };
        for w in 0..nw {
            let an = nword(nw, tail, a, w);
            self.nan[dst][w] = match m {
                None => an,
                Some(mw_s) => (nword(nw, tail, &d_view, w) & !mw_s[w]) | (an & mw_s[w]),
            };
        }
        self.regs[dst] =
            unsafe { CSiftVec::from_parts(CSiftVecParts { nan: self.nan[dst].as_ptr(), ..self.regs[dst].parts() }) }?;
        Ok(())
    }
    fn alloc_bufs(&mut self, reg_bytes: usize) -> Result<(), SiftError> {
        // SAFETY: `self.cxt` is the live context from `new_context`; `bufs`/`scratch` were allocated in it.
        unsafe {
            let bufs = allocate(self.cxt, reg_bytes * SIFT_VEXPR_MAX_REGS, 64, true)?.cast::<u8>();
            let scratch = match allocate(self.cxt, reg_bytes, 64, true) {
                Ok(p) => p.cast::<u8>(),
                Err(st) => {
                    sift_host_free(bufs);
                    return Err(st);
                }
            };
            if !self.bufs.is_null() {
                sift_host_free(self.bufs);
                sift_host_free(self.scratch);
            }
            self.bufs = bufs;
            self.scratch = scratch;
            self.reg_bytes = reg_bytes;
        }
        Ok(())
    }
    pub(super) fn begin(&mut self, prog: &CSiftVexprProg, active: &[u64], n: u16) -> Result<CSiftVexprRun, SiftError> {
        if prog.wide && self.reg_bytes < REG_BYTES_WIDE {
            self.alloc_bufs(REG_BYTES_WIDE)?;
        }
        let nw = usize::from(n).div_ceil(64);
        let tail = if n == 0 {
            0
        } else if (n & 63) == 0 {
            u64::MAX
        } else {
            (1u64 << (n & 63)) - 1
        };
        for (w, &act_w) in active.iter().enumerate().take(nw) {
            let mask_w = ones(nw, tail, w);
            self.m[0].v[w] = act_w & mask_w;
            self.m[0].k[w] = mask_w;
        }
        let mut run: CSiftVexprRun = FromZeros::new_zeroed();
        run.n = n;
        run.nw = nw;
        run.tail = tail;
        run.fail.row = i32::MAX;
        Ok(run)
    }
    pub(super) fn cmp_finish(&mut self, o: &CSiftVecOp, r: &CSiftVexprRun) {
        let n_u = usize::from(r.n);
        let bk = (o.flags & VEXPR_FLAG_CONST_B) != 0;
        let av_view = self.reg_view(o.a as usize, n_u);
        let bv_view = self.reg_view(if bk { o.a } else { o.b } as usize, n_u);
        let mut mv = self.m[o.dst as usize];
        for w in 0..r.nw {
            let (av, bv, an, bn) = (
                vword(r.nw, r.tail, &av_view, w),
                if bk { u64::MAX } else { vword(r.nw, r.tail, &bv_view, w) },
                nword(r.nw, r.tail, &av_view, w),
                if bk { 0 } else { nword(r.nw, r.tail, &bv_view, w) },
            );
            let known = av & bv;
            let nan = (an & (bv | bn)) | (bn & (av | an));
            mv.k[w] = known | nan;
            mv.v[w] = (mv.v[w] & known) | (nan_cmp(o.aux, an, bn) & nan);
            if (o.flags & VEXPR_FLAG_DISTINCT) != 0 {
                let ow = ones(r.nw, r.tail, w);
                mv.v[w] = ((av | an) | (bv | bn)) & !mv.v[w] & ow;
                mv.k[w] = ow;
            }
        }
        self.m[o.dst as usize] = mv;
    }
    pub(super) fn finish_out(&self, p: &CSiftVexprProg, out: &mut CSiftVexprOut) {
        let idx = p.out as usize;
        out.is_bool = p.out_is_bool;
        out.vec = if p.out_is_bool { ptr::null() } else { &self.regs[idx] };
        out.true_bits = if p.out_is_bool { self.m[idx].v.as_ptr() } else { ptr::null() };
        out.known_bits = if p.out_is_bool { self.m[idx].k.as_ptr() } else { ptr::null() };
    }
    pub(super) fn step(
        &mut self,
        prog: &CSiftVexprProg,
        input: &VexprInput<'_>,
        r: &mut CSiftVexprRun,
    ) -> Result<u32, SiftError> {
        let (n, n_usize, nw, tail) = (r.n, usize::from(r.n), r.nw, r.tail);
        while r.pc < prog.n_ops {
            let op = &prog.ops[r.pc as usize];
            r.pc += 1;
            let (dst, oa, ob, oc, act) =
                (op.dst as usize, op.a as usize, op.b as usize, op.c as usize, op.act as usize);
            let (ty, ty_to) = (u32::from(op.r#type), u32::from(op.type_to));
            match op.op {
                VEXPR_LOAD_COL => {
                    let src = input.col(op.aux as usize);
                    if ty == SVEC_STRVIEW && (src.ty() == SVEC_DICT32 || !src.dict_ptr().is_null()) {
                        self.own_reg(dst, SVEC_STRVIEW, 0, n)?;
                        r.src_a = src;
                        return Ok(VX_ACT_EXT_LOAD_STR_COL);
                    }
                    self.regs[dst] = src;
                    self.own[dst] = false;
                }
                VEXPR_LOAD_CONST => {
                    self.own_reg(dst, ty, op.scale, n)?;
                    if ty == SVEC_STRVIEW {
                        return Ok(VX_ACT_EXT_LOAD_STR_CONST);
                    }
                    self.regs[dst].all_valid = true;
                    self.regs[dst].clear_valid();
                    let (imm_i64, imm_val, imm_f64) = op_imm_scalars(op);
                    let mut dv = self.own_view_mut(dst, n_usize);
                    match ty {
                        SVEC_I32 => dv.i32s_mut().fill(imm_i64 as i32),
                        SVEC_I64 | SVEC_NUM64 => dv.i64s_mut().fill(imm_i64),
                        SVEC_NUM128 => dv.i128s_mut().fill(i128::from(imm_i64)),
                        SVEC_DATUM => dv.slice_mut::<usize>().fill(imm_val),
                        _ => dv.slice_mut::<f64>().fill(imm_f64),
                    }
                }
                VEXPR_LOAD_NULL | VEXPR_INIT_NULL => {
                    self.own_reg(dst, ty, op.scale, n)?;
                    self.valid[dst].fill(0);
                }
                VEXPR_COPY => {
                    if dst == oa && self.own[dst] {
                        continue;
                    }
                    let a = self.regs[oa];
                    self.own_reg(dst, ty, op.scale, n)?;
                    // SAFETY: `a` holds `n_usize` elements of `ty` and `regs[dst]` is an owned buffer.
                    let av = unsafe {
                        sift_pg_base::guard::copy_opt(
                            a.data_mut_ptr(),
                            self.regs[dst].data_mut_ptr(),
                            n_usize * esize(ty),
                        );
                        VecView::with_len(&a, n_usize)
                    };
                    self.regs[dst].all_valid = a.all_valid;
                    if a.all_valid {
                        self.regs[dst].clear_valid();
                    } else if let Some(av_w) = av.valid() {
                        self.valid[dst][..nw].copy_from_slice(&av_w[..nw]);
                    }
                    self.put_nan(nw, tail, dst, &av, None)?;
                }
                VEXPR_BLEND => {
                    if dst == oa {
                        continue;
                    }
                    let s = self.regs[oa];
                    // SAFETY: `s` holds `n_usize` elements and does not alias `regs[dst]` (`dst != oa`).
                    let sv_view = unsafe { VecView::with_len(&s, n_usize) };
                    let m_bits = self.m[oc].v;
                    self.put_nan(nw, tail, dst, &sv_view, Some(&m_bits[..nw]))?;
                    if self.regs[dst].all_valid {
                        self.regs[dst] = unsafe {
                            CSiftVec::from_parts(CSiftVecParts {
                                valid: self.valid[dst].as_mut_ptr(),
                                all_valid: false,
                                ..self.regs[dst].parts()
                            })
                        }?;
                        for w in 0..nw {
                            self.valid[dst][w] = ones(nw, tail, w);
                        }
                    }
                    for (w, &mw) in m_bits.iter().enumerate().take(nw) {
                        let sv = vword(nw, tail, &sv_view, w);
                        self.valid[dst][w] = (self.valid[dst][w] & !mw) | (sv & mw);
                    }
                    let mut d_view = self.own_view_mut(dst, n_usize);
                    let mask = &m_bits[..nw];
                    match ty {
                        SVEC_I32 => blend_lanes(d_view.i32s_mut(), sv_view.i32s(), mask),
                        SVEC_NUM128 | SVEC_STRVIEW => {
                            blend_lanes(d_view.slice_mut::<[u64; 2]>(), sv_view.wide_raws(), mask)
                        }
                        _ => blend_lanes(d_view.u64s_mut(), sv_view.u64s(), mask),
                    }
                }
                VEXPR_CAST => {
                    let mut a = self.regs[oa];
                    // SAFETY: `a` holds `n_usize` elements of `ty`; `detach_alias` copies to `scratch` if aliased.
                    let av = unsafe {
                        self.detach_alias(&mut a, None, dst, n_usize * esize(ty))?;
                        VecView::with_len(&a, n_usize)
                    };
                    let to_datum = ty_to == SVEC_DATUM;
                    let nan_valid = to_datum || ty_to == SVEC_F64;
                    self.own_reg(dst, ty_to, op.scale, n)?;
                    for w in 0..nw {
                        let vw = vword(nw, tail, &av, w);
                        let nw_b = if nan_valid { nword(nw, tail, &av, w) } else { 0 };
                        self.valid[dst][w] = vw | nw_b;
                    }
                    let all_v = a.all_valid && (!nan_valid || a.nan_ptr().is_null());
                    self.regs[dst].all_valid = all_v;
                    if all_v {
                        self.regs[dst].clear_valid();
                    }
                    if ty_to == SVEC_NUM128 {
                        self.regs[dst] = unsafe {
                            CSiftVec::from_parts(CSiftVecParts { nan: a.nan_ptr(), ..self.regs[dst].parts() })
                        }?;
                    }
                    if to_datum {
                        let act_v = self.m[act].v;
                        for (w, &aw) in act_v.iter().enumerate().take(nw) {
                            r.chk[w] = aw & (vword(nw, tail, &av, w) | nword(nw, tail, &av, w));
                        }
                        r.src_a = a;
                        return Ok(VX_ACT_EXT_CAST_DATUM);
                    }
                    let mut dv = self.own_view_mut(dst, n_usize);
                    exec_cast_values(ty, ty_to, &av, &mut dv, &av, op.aux, nw, tail);
                }
                VEXPR_RESCALE => {
                    let a = self.regs[oa];
                    self.own_reg(dst, ty, op.scale, n)?;
                    // SAFETY: `a` holds `n_usize` elements; copy into `dst` when buffers differ, then scale in-place.
                    unsafe {
                        let av = VecView::with_len(&a, n_usize);
                        for w in 0..nw {
                            self.valid[dst][w] = vword(nw, tail, &av, w);
                        }
                        if !ptr::eq(a.data_mut_ptr().cast_const(), self.regs[dst].data_mut_ptr().cast_const()) {
                            sift_pg_base::guard::copy_opt(
                                a.data_mut_ptr(),
                                self.regs[dst].data_mut_ptr(),
                                n_usize * esize(ty),
                            );
                        }
                    }
                    self.regs[dst].all_valid = a.all_valid;
                    if a.all_valid {
                        self.regs[dst].clear_valid();
                    }
                    self.regs[dst] =
                        unsafe { CSiftVec::from_parts(CSiftVecParts { nan: a.nan_ptr(), ..self.regs[dst].parts() }) }?;
                    let mut dv = self.own_view_mut(dst, n_usize);
                    if ty == SVEC_NUM64 {
                        let mul = pow10_i128(op.aux) as i64;
                        for d in dv.i64s_mut() {
                            *d = d.wrapping_mul(mul);
                        }
                    } else {
                        let mul = pow10_i128(op.aux);
                        for d in dv.i128s_mut() {
                            *d = d.wrapping_mul(mul);
                        }
                    }
                }
                VEXPR_ADD | VEXPR_SUB | VEXPR_MUL | VEXPR_DIV | VEXPR_MOD | VEXPR_NEG | VEXPR_ABS => {
                    let (mut a, bk, unary) =
                        (self.regs[oa], (op.flags & VEXPR_FLAG_CONST_B) != 0, op.op == VEXPR_NEG || op.op == VEXPR_ABS);
                    let has_b = !bk && !unary;
                    let mut b = if has_b { self.regs[ob] } else { a };
                    // SAFETY: `a` and optional `b` hold `n_usize` elements of `ty`.
                    let (av, bv) = unsafe {
                        self.detach_alias(&mut a, has_b.then_some(&mut b), dst, n_usize * esize(ty))?;
                        (VecView::with_len(&a, n_usize), VecView::with_len(&b, n_usize))
                    };
                    let (all_v, act_v) = (a.all_valid && (!has_b || b.all_valid), self.m[act].v);
                    self.own_reg(dst, ty, op.scale, n)?;
                    if !a.nan_ptr().is_null() || (has_b && !b.nan_ptr().is_null()) {
                        for w in 0..nw {
                            let an = nword(nw, tail, &av, w);
                            self.nan[dst][w] = if !has_b {
                                an
                            } else {
                                let bn = nword(nw, tail, &bv, w);
                                (an | bn) & (vword(nw, tail, &av, w) | an) & (vword(nw, tail, &bv, w) | bn)
                            };
                        }
                        self.regs[dst] = unsafe {
                            CSiftVec::from_parts(CSiftVecParts {
                                nan: self.nan[dst].as_ptr(),
                                ..self.regs[dst].parts()
                            })
                        }?;
                    }
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let res = vword(nw, tail, &av, w) & if !has_b { u64::MAX } else { vword(nw, tail, &bv, w) };
                        if !all_v {
                            self.valid[dst][w] = res;
                        }
                        r.chk[w] = aw & res;
                    }
                    self.regs[dst].all_valid = all_v;
                    if all_v {
                        self.regs[dst].clear_valid();
                    }
                    let (imm_i64, _, imm_f64) = op_imm_scalars(op);
                    let mut dv = self.own_view_mut(dst, n_usize);
                    let chk = &r.chk[..nw];
                    match ty {
                        SVEC_I32 if (op.flags & VEXPR_FLAG_INT2) != 0 => {
                            (r.src_a, r.src_b) = (a, b);
                            return Ok(VX_ACT_EXT_ARITH_I16);
                        }
                        SVEC_I32 => crate::vexpr::kern::run_arith(
                            arith_opcode_of(op.op),
                            dv.i32s_mut(),
                            av.i32s(),
                            has_b.then(|| bv.i32s()),
                            imm_i64 as i32,
                            chk,
                            Some(&mut r.fail),
                            sift_agg_vexpr::arith_i32,
                        ),
                        SVEC_I64 | SVEC_NUM64 => crate::vexpr::kern::run_arith(
                            arith_opcode_of(op.op),
                            dv.i64s_mut(),
                            av.i64s(),
                            has_b.then(|| bv.i64s()),
                            imm_i64,
                            chk,
                            Some(&mut r.fail),
                            sift_agg_vexpr::arith_i64,
                        ),
                        SVEC_NUM128 => exec_arith_i128(
                            op.op,
                            dv.i128s_mut(),
                            av.i128s(),
                            has_b.then(|| bv.i128s()),
                            i128::from(imm_i64),
                        ),
                        SVEC_DATUM => {
                            (r.src_a, r.src_b) = (a, b);
                            return Ok(VX_ACT_EXT_NUM_ARITH);
                        }
                        _ if (op.flags & VEXPR_FLAG_FLOAT4) != 0 && !unary => {
                            (r.src_a, r.src_b) = (a, b);
                            return Ok(VX_ACT_EXT_ARITH_F32);
                        }
                        _ => exec_arith_f64(
                            op.op,
                            dv.slice_mut::<f64>(),
                            av.f64s(),
                            has_b.then(|| bv.f64s()),
                            imm_f64,
                            chk,
                            &mut r.fail,
                        ),
                    }
                }
                VEXPR_CMP => {
                    if ty == SVEC_DATUM {
                        return Ok(VX_ACT_EXT_CMP_NUM);
                    }
                    if ty == SVEC_STRVIEW {
                        return Ok(VX_ACT_EXT_CMP_STR);
                    }
                    let bk = (op.flags & VEXPR_FLAG_CONST_B) != 0;
                    let av = self.reg_view(oa, n_usize);
                    let bv = self.reg_view(if bk { oa } else { ob }, n_usize);
                    let mut out_v = [0u64; VEC_WORDS];
                    exec_cmp_vec(ty, op.aux, &av, (!bk).then_some(&bv), op, &mut out_v);
                    self.m[dst].v = out_v;
                    self.cmp_finish(op, r);
                }
                VEXPR_IN => {
                    let in_v = self.regs[oa];
                    // SAFETY: `op.imm.set` is a live `CSiftInSet`; `in_v` holds `n_usize` elements.
                    let (set, in_view) =
                        unsafe { (&*op.imm.set.cast::<CSiftInSet>(), VecView::with_len(&in_v, n_usize)) };
                    let act_v = self.m[act].v;
                    let neg = (op.flags & VEXPR_FLAG_NOT_IN) != 0;
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let (valid, nan_w) = (aw & vword(nw, tail, &in_view, w), aw & nword(nw, tail, &in_view, w));
                        if set.empty {
                            self.m[dst].k[w] = aw;
                            self.m[dst].v[w] = if neg { aw } else { 0 };
                            continue;
                        }
                        let mut hit = if set.has_nan { nan_w } else { 0 };
                        let mut rows = valid;
                        while rows != 0 {
                            let bit = rows.trailing_zeros();
                            rows &= rows - 1;
                            if sift_in_set_has_row(set, &in_v, (64 * w as u32) + bit)? {
                                hit |= 1u64 << bit;
                            }
                        }
                        let k = if set.has_null { hit } else { valid | nan_w };
                        self.m[dst].k[w] = k;
                        self.m[dst].v[w] = if neg { k & !hit } else { hit };
                    }
                }
                VEXPR_IS_NULL | VEXPR_MASK_IN | VEXPR_MASK_CONST => {
                    let minp_opt = (op.op == VEXPR_MASK_IN).then(|| input.mask(op.aux as usize, nw));
                    let mut mv = self.m[dst];
                    let reg_view = (op.op == VEXPR_IS_NULL).then(|| self.reg_view(oa, n_usize));
                    for w in 0..nw {
                        let ow = ones(nw, tail, w);
                        if op.op == VEXPR_MASK_CONST {
                            mv.v[w] = if op.aux > 0 { ow } else { 0 };
                            mv.k[w] = if op.aux >= 0 { ow } else { 0 };
                        } else if let Some((valid_s, bits_s)) = minp_opt {
                            let known = valid_s.map_or(u64::MAX, |vs| vs[w]) & ow;
                            mv.k[w] = known;
                            mv.v[w] = bits_s[w] & known;
                        } else if let Some(rv) = reg_view {
                            let valid = vword(nw, tail, &rv, w) | nword(nw, tail, &rv, w);
                            mv.v[w] = if op.aux != 0 { valid } else { ow & !valid };
                            mv.k[w] = ow;
                        }
                    }
                    self.m[dst] = mv;
                }
                VEXPR_MASK_CMP | VEXPR_MASK_AND | VEXPR_MASK_OR | VEXPR_MASK_NOT => {
                    let (a, b) = (self.m[oa], if op.op == VEXPR_MASK_NOT { self.m[oa] } else { self.m[ob] });
                    for w in 0..nw {
                        match op.op {
                            VEXPR_MASK_AND => {
                                let v = a.v[w] & b.v[w];
                                self.m[dst].v[w] = v;
                                self.m[dst].k[w] = v | (a.k[w] & !a.v[w]) | (b.k[w] & !b.v[w]);
                            }
                            VEXPR_MASK_OR => {
                                let v = a.v[w] | b.v[w];
                                self.m[dst].v[w] = v;
                                self.m[dst].k[w] = v | (a.k[w] & b.k[w]);
                            }
                            VEXPR_MASK_CMP => {
                                let distinct = (op.flags & VEXPR_FLAG_DISTINCT) != 0;
                                let known = a.k[w] & b.k[w];
                                let diff = a.v[w] ^ b.v[w];
                                self.m[dst].v[w] = if distinct {
                                    (diff & known) | (a.k[w] ^ b.k[w])
                                } else {
                                    (if op.aux == SCMP_NE { diff } else { !diff }) & known
                                };
                                self.m[dst].k[w] = if distinct { ones(nw, tail, w) } else { known };
                            }
                            _ => {
                                self.m[dst].v[w] = a.k[w] & !a.v[w];
                                self.m[dst].k[w] = a.k[w];
                            }
                        }
                    }
                }
                VEXPR_MASK_BLEND => {
                    let (a, mb) = (self.m[oa], self.m[oc].v);
                    for (w, &mw) in mb.iter().enumerate().take(nw) {
                        self.m[dst].v[w] = (self.m[dst].v[w] & !mw) | (a.v[w] & mw);
                        self.m[dst].k[w] = (self.m[dst].k[w] & !mw) | (a.k[w] & mw);
                    }
                }
                VEXPR_MASK_UNKNOWN => {
                    self.m[dst].v[..nw].fill(0);
                    self.m[dst].k[..nw].fill(0);
                }
                VEXPR_MASK_ISNULL => {
                    let a = self.m[oa];
                    for w in 0..nw {
                        let ow = ones(nw, tail, w);
                        self.m[dst].v[w] = (if op.aux != 0 { a.k[w] } else { !a.k[w] }) & ow;
                        self.m[dst].k[w] = ow;
                    }
                }
                VEXPR_DATE_TRUNC | VEXPR_EXTRACT => {
                    let mut a = self.regs[oa];
                    // SAFETY: `a` holds `n_usize` elements of `ty`; copy to `scratch` if aliased with `dst`.
                    let av = unsafe {
                        self.detach_alias(&mut a, None, dst, n_usize * esize(ty))?;
                        VecView::with_len(&a, n_usize)
                    };
                    self.own_reg(dst, ty_to, op.scale, n)?;
                    r.src_a = a;
                    let act_v = self.m[act].v;
                    for (w, &aw) in act_v.iter().enumerate().take(nw) {
                        let vw = vword(nw, tail, &av, w);
                        self.valid[dst][w] = vw;
                        r.chk[w] = aw & vw;
                    }
                    self.regs[dst].all_valid = false;
                    return Ok(VX_ACT_CALENDAR);
                }
                VEXPR_STR_UNARY | VEXPR_STR_SUBSTR | VEXPR_STR_CONCAT | VEXPR_JSONB_TEXT | VEXPR_STR_MATCH => {
                    return Ok(VX_ACT_EXT_OP);
                }
                VEXPR_SKIP_IF_EMPTY => {
                    if self.m[oa].v[..nw].iter().all(|&w| w == 0) {
                        r.pc = (r.pc as i32 + op.aux) as u16;
                    }
                }
                _ => {
                    let a = self.m[oa];
                    let b = if op.op == VEXPR_ACT_COPY || op.op == VEXPR_ACT_NOTVALID { a } else { self.m[ob] };
                    let mut mv = self.m[dst];
                    let rb_view = (op.op == VEXPR_ACT_NOTVALID).then(|| self.reg_view(ob, n_usize));
                    for w in 0..nw {
                        let x = match op.op {
                            VEXPR_ACT_COPY => a.v[w],
                            VEXPR_ACT_AND => a.v[w] & b.v[w],
                            VEXPR_ACT_ANDN => a.v[w] & !b.v[w],
                            VEXPR_ACT_NOTFALSE => a.v[w] & (!b.k[w] | b.v[w]),
                            VEXPR_ACT_UNKNOWN => a.v[w] & !b.k[w],
                            _ => {
                                rb_view.map_or(0, |rbv| a.v[w] & !(vword(nw, tail, &rbv, w) | nword(nw, tail, &rbv, w)))
                            }
                        };
                        mv.v[w] = x;
                        mv.k[w] = ones(nw, tail, w);
                    }
                    self.m[dst] = mv;
                }
            }
        }
        if r.fail.row != i32::MAX {
            return Ok(VX_ACT_RAISE_FAIL);
        }
        if !prog.out_is_bool {
            let out_reg = self.reg_view(prog.out as usize, n_usize);
            for w in 0..nw {
                if (nword(nw, tail, &out_reg, w) & self.m[0].v[w] & fail_live(r.fail.row, w)) != 0 {
                    return Ok(VX_ACT_REFUSE_NAN);
                }
            }
        }
        Ok(VX_ACT_DONE)
    }
}
pub fn sift_rs_vexpr_ctx_new(cxt: McxtRef<'_>, out: &mut *mut CSiftVexprCtx, err: &mut SiftErrBuf) -> SiftStatus {
    match new_context(cxt) {
        Ok(ctx) => {
            *out = ctx;
            SiftStatus::Ok
        }
        Err(e) => unsafe { crate::guard::write_error(err, &e) },
    }
}
pub(crate) fn new_context(cxt: McxtRef<'_>) -> Result<*mut CSiftVexprCtx, SiftError> {
    let cxt_p = cxt.as_ptr();
    unsafe {
        let ctx = allocate(cxt_p, size_of::<CSiftVexprCtx>(), 64, true)?.cast::<CSiftVexprCtx>();
        (*ctx).cxt = cxt_p;
        (*ctx).alloc_bufs(REG_BYTES_NARROW).inspect_err(|_| sift_host_free(ctx))?;
        Ok(ctx)
    }
}
pub fn sift_rs_vexpr_ctx_free_mem(c: &mut CSiftVexprCtx) {
    unsafe {
        for p in [&mut c.bufs, &mut c.scratch] {
            if !p.is_null() {
                sift_host_free(*p);
                *p = ptr::null_mut();
            }
        }
        sift_host_free(ptr::from_mut(c));
    }
}
