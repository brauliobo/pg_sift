//! Rust evaluator driver for `src/agg/expr/pg.h`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::expr_eval` and `r3_apv_ffi::expr_coal_cache` primitives.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_col_am::expr_eval::{
    CoalArgSpec, ExprEvalHost, VEC_LEN, VEC_WORDS, run_coal_derive, run_coal_eval, run_derive_row,
    run_eval_rows, run_pgexpr_derive, run_pgexpr_eval,
};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftVxOut;
use crate::agg_exec_f2_ffi::{
    CSiftBatchSel, CSiftVec, SVEC_DATUM, SVEC_DICT32, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use crate::guard::host_try_uninit;
use crate::r3_apv_ffi::expr_coal_cache::{
    CSiftValCache, sift_rs_coal_can_put_vec, sift_rs_coal_put_vec_native,
    sift_rs_pgexpr_derive_end, sift_rs_val_cache_extract_text, sift_rs_val_cache_finish_insert,
    sift_rs_val_cache_hash, sift_rs_val_cache_lookup, sift_rs_val_cache_note_frozen_miss,
    sift_rs_val_cache_prepare_insert,
};
use crate::r3_apv_ffi::s1_expr::pgexpr_resolve;
use crate::r3_apv_ffi::s1_host::{s1_exec_6, s1_exec_q};

/// Invokes `s1_put_const` via flat PG leaf op 5 (`sub=4`) inside `res_cx` or `ecxt_per_tuple_memory`.
fn put_const_row(
    x: &CSiftAggPgExpr,
    out: *mut CSiftVxOut,
    val: u64,
    r: u16,
) -> Result<(), SiftError> {
    if out.is_null() {
        return Ok(());
    }
    if x.res_native {
        let _ = s1_exec_6(
            5,
            [
                u64::from(x.restype),
                // SAFETY: `out` checked non-null.
                unsafe { (*out).data as usize as u64 },
                u64::from(r),
                val,
                (x as *const CSiftAggPgExpr) as usize as u64,
                0,
            ],
            4,
            0,
        )?;
    } else {
        // SAFETY: `out` is valid and `r < VEC_LEN`.
        unsafe { *(*out).data.cast::<usize>().add(usize::from(r)) = val as usize };
    }
    Ok(())
}

pub(crate) const MAX_COLS: usize = 256;

pub(crate) use crate::f2_source::two_core::abi::CSiftAggPgIn;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftCoalesceArg {
    pub(crate) is_const: bool,
    pub(crate) constisnull: bool,
    pub(crate) in_idx: c_int,
    pub(crate) constval: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftCoalescePlan {
    pub(crate) active: bool,
    pub(crate) all_simple: bool,
    pub(crate) nargs: c_int,
    pub(crate) arg: [CSiftCoalesceArg; MAX_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftAggStep {
    pub(crate) us: i64,
    pub(crate) zone: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgExpr {
    pub(crate) cx: *mut c_void,
    pub(crate) result_cx: *mut c_void,
    pub(crate) restype: u32,
    pub(crate) res_of: u32,
    pub(crate) res_native: bool,
    pub(crate) eval_typlen: i16,
    pub(crate) eval_byval: bool,
    pub(crate) res_typlen: i16,
    pub(crate) res_typbyval: bool,
    pub(crate) state: *mut c_void,
    pub(crate) econtext: *mut c_void,
    pub(crate) slot: *mut c_void,
    pub(crate) nin: c_int,
    pub(crate) inputs: [CSiftAggPgIn; MAX_COLS],
    pub(crate) step: CSiftAggStep,
    pub(crate) val_cache: *mut CSiftValCache,
    pub(crate) coal: CSiftCoalescePlan,
    pub(crate) vals: [usize; VEC_LEN],
    pub(crate) isnull: [bool; VEC_LEN],
}

pub(crate) unsafe fn eval_one_row_pub(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    r: u16,
    rcx: u64,
    to_cache: bool,
) -> Result<(u64, bool), SiftError> {
    let nin = (x.nin.max(0) as usize).min(MAX_COLS);
    // SAFETY: caller provides `nin` input vector pointers.
    let in_slice = unsafe { crate::guard::opt_slice(inputs, nin) };
    let ec = x.econtext as usize as u64;
    let slot = x.slot as usize as u64;
    let pt_cx = s1_exec_q(3, ec, 0, 0, 0, 11)?[0];
    let old = s1_exec_q(1, pt_cx, 0, 0, 0, 7)?[0];
    let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
    for (i, &sv) in in_slice.iter().enumerate() {
        let inp = x.inputs[i];
        let vd = s1_exec_6(
            5,
            [
                sv as usize as u64,
                u64::from(r),
                u64::from(inp.typid),
                inp.scale as u32 as u64,
                0,
                0,
            ],
            2,
            0,
        )?;
        let _ = s1_exec_6(2, [slot, i as u64, vd[0], vd[1], 0, 0], 9, 0)?;
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    let ev = s1_exec_q(3, x.state as usize as u64, ec, 0, 0, 6)?;
    let mut res = ev[0];
    let isnull = ev[1] != 0;
    if !x.eval_byval && !isnull {
        let old2 = s1_exec_q(1, rcx, 0, 0, 0, 7)?[0];
        res = s1_exec_q(3, res, 0, x.eval_typlen as u16 as u64, 0, 8)?[0];
        let _ = s1_exec_q(1, old2, 0, 0, 0, 7)?;
    }
    let _ = s1_exec_q(3, ec, 0, 0, 0, 1)?;
    let _ = to_cache;
    Ok((res, isnull))
}

struct CExprHost<'a> {
    x: &'a mut CSiftAggPgExpr,
    inputs: &'a [*const CSiftVec],
    in_ptr: u64,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
    res_vec_type: u32,
    detoast_fb: bool,
}

impl CExprHost<'_> {
    #[inline]
    fn vec_ref(&self, idx: usize) -> &CSiftVec {
        // SAFETY: caller ensures `inputs[idx]` is a valid `CSiftVec` pointer.
        unsafe { &*self.inputs[idx] }
    }

    #[inline]
    fn vec_bit(bits: *const u64, r: u16) -> bool {
        if bits.is_null() {
            return false;
        }
        let w = usize::from(r >> 6);
        let b = r & 63;
        // SAFETY: `bits` covers `VEC_WORDS` words.
        unsafe { ((*bits.add(w)) >> b) & 1 != 0 }
    }

    fn eval_one_and_store(&mut self, r: u16) -> Result<(), SiftError> {
        let (v, isnull, _) = self.eval_one_row(r, false)?;
        self.set_eval_row(r, v, isnull);
        Ok(())
    }

    fn fetch_input0(&self, v0_ptr: *const CSiftVec, r: u16) -> Result<[u64; 4], SiftError> {
        let inp = self.x.inputs[0];
        let args = [
            v0_ptr as usize as u64,
            u64::from(r),
            u64::from(inp.typid),
            inp.scale as u32 as u64,
            0,
            0,
        ];
        s1_exec_6(5, args, 2, 0)
    }
}

impl ExprEvalHost for CExprHost<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
        Ok(())
    }
    fn eval_one_row(&mut self, r: u16, to_cache: bool) -> Result<(u64, bool, usize), SiftError> {
        let rcx = if to_cache {
            // SAFETY: `val_cache` is valid when `to_cache` is true.
            unsafe { (*self.x.val_cache).cache_cx as usize as u64 }
        } else {
            self.x.result_cx as usize as u64
        };
        // SAFETY: `self.inputs` is valid for `self.x.nin`.
        let (res, isnull) = unsafe {
            eval_one_row_pub(
                self.x,
                self.in_ptr as usize as *const *const CSiftVec,
                r,
                rcx,
                to_cache,
            )?
        };
        let sz = if to_cache && !self.x.eval_byval && !isnull {
            s1_exec_q(3, res, 0, self.x.eval_typlen as u16 as u64, 0, 9)?[0] as usize
        } else {
            0
        };
        Ok((res, isnull, sz))
    }
    fn eval_rows_mask(&mut self, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        for (w, &word) in mask.iter().take(nw).enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = (w * 64 + bit) as u16;
                self.eval_one_and_store(r)?;
            }
        }
        Ok(())
    }
    fn set_eval_row(&mut self, r: u16, val: u64, isnull: bool) {
        let i = usize::from(r);
        self.x.vals[i] = val as usize;
        self.x.isnull[i] = isnull;
    }
    fn copy_eval_datum(&mut self, val: u64) -> Result<u64, SiftError> {
        let old = s1_exec_q(1, self.x.result_cx as usize as u64, 0, 0, 0, 7)?[0];
        let d = s1_exec_q(3, val, 0, self.x.eval_typlen as u16 as u64, 0, 8)?[0];
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        Ok(d)
    }
    fn vec_valid_at(&self, in_idx: usize, r: u16) -> bool {
        let v = self.vec_ref(in_idx);
        v.all_valid || Self::vec_bit(v.valid, r)
    }
    fn vec_nan_at(&self, in_idx: usize, r: u16) -> bool {
        let v = self.vec_ref(in_idx);
        Self::vec_bit(v.nan, r)
    }
    fn vec_valid_word(&self, in_idx: usize, w: usize) -> u64 {
        let v = self.vec_ref(in_idx);
        if v.all_valid {
            u64::MAX
        } else if v.valid.is_null() {
            0
        } else {
            // SAFETY: `v.valid` covers `VEC_WORDS` words.
            unsafe { *v.valid.add(w) }
        }
    }
    fn coal_eval_vec_row(&mut self, in_idx: usize, r: u16, nan: bool) -> Result<u64, SiftError> {
        let sv = self.inputs[in_idx];
        let inp = self.x.inputs[in_idx];
        if self.x.eval_byval {
            return Ok(s1_exec_6(
                5,
                [
                    sv as usize as u64,
                    u64::from(r),
                    u64::from(inp.typid),
                    inp.scale as u32 as u64,
                    0,
                    0,
                ],
                3,
                0,
            )?[0]);
        }
        let old = s1_exec_q(1, self.x.result_cx as usize as u64, 0, 0, 0, 7)?[0];
        let mut d = if nan {
            s1_exec_q(5, 0, 0, 0, 0, 7)?[0]
        } else {
            s1_exec_6(
                5,
                [
                    sv as usize as u64,
                    u64::from(r),
                    u64::from(inp.typid),
                    inp.scale as u32 as u64,
                    0,
                    0,
                ],
                3,
                0,
            )?[0]
        };
        if self.vec_ref(in_idx).r#type == SVEC_DATUM {
            d = s1_exec_q(3, d, 0, self.x.eval_typlen as u16 as u64, 0, 8)?[0];
        }
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        Ok(d)
    }
    fn coal_can_put_vec(&self, in_idx: usize) -> bool {
        let sv = self.inputs[in_idx];
        // SAFETY: `sv` is a valid `CSiftVec` pointer.
        unsafe { sift_rs_coal_can_put_vec(self.x.res_native, self.x.restype, sv) }
    }
    fn coal_put_const_batch(&mut self, val: u64, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        for (w, &word) in mask.iter().take(nw).enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                put_const_row(self.x, self.out, val, (w * 64 + bit) as u16)?;
            }
        }
        Ok(())
    }
    fn coal_put_const_row(&mut self, val: u64, r: u16) -> Result<(), SiftError> {
        put_const_row(self.x, self.out, val, r)
    }
    fn coal_put_vec_word(&mut self, in_idx: usize, take: u64, w: u16) -> Result<(), SiftError> {
        let sv = self.vec_ref(in_idx);
        if sv.r#type == SVEC_DATUM {
            let mut bits = take;
            while bits != 0 {
                let bit = bits.trailing_zeros() as u16;
                bits &= bits - 1;
                let r = w * 64 + bit;
                // SAFETY: `sv.data` holds `usize` Datums for active rows.
                let val = unsafe { *sv.data.cast::<usize>().add(usize::from(r)) } as u64;
                put_const_row(self.x, self.out, val, r)?;
            }
            return Ok(());
        }
        if self.x.res_native && !self.out.is_null() {
            // SAFETY: `self.out` and `sv` are valid pointers for this batch.
            unsafe {
                sift_rs_coal_put_vec_native(self.inputs[in_idx], take, w, (*self.out).data);
            }
        }
        Ok(())
    }
    fn derive_put_mask(
        &mut self,
        mask: &[u64],
        nw: usize,
        all_valid: &mut bool,
    ) -> Result<(), SiftError> {
        for (w, &word) in mask.iter().take(nw).enumerate() {
            let mut bits = word;
            let mut vw = 0u64;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = (w * 64 + bit) as u16;
                if self.x.isnull[usize::from(r)] {
                    *all_valid = false;
                    continue;
                }
                vw |= 1u64 << bit;
                put_const_row(self.x, self.out, self.x.vals[usize::from(r)] as u64, r)?;
            }
            if !self.out.is_null() && vw != 0 {
                // SAFETY: `self.out` is valid and `w < VEC_WORDS`.
                unsafe { (*self.out).valid[w] |= vw };
            }
        }
        Ok(())
    }
    fn derive_end(&mut self, all_valid: bool) -> Result<(), SiftError> {
        // SAFETY: `self.bs` and `self.out` are valid pointers provided by caller.
        unsafe {
            sift_rs_pgexpr_derive_end(
                self.x.res_native,
                self.x.restype,
                self.res_vec_type,
                self.x.res_typlen,
                self.x.res_typbyval,
                self.bs,
                all_valid,
                self.out,
            );
        }
        Ok(())
    }
    fn reset_result_cx(&mut self) -> Result<(), SiftError> {
        if !self.x.result_cx.is_null() {
            let _ = s1_exec_q(1, self.x.result_cx as usize as u64, 0, 0, 0, 2)?;
        }
        Ok(())
    }
    fn reset_econtext(&mut self) -> Result<(), SiftError> {
        let _ = s1_exec_q(3, self.x.econtext as usize as u64, 0, 0, 0, 1)?;
        Ok(())
    }
    fn resolve(&mut self) -> Result<(), SiftError> {
        if self.x.res_of != self.x.restype {
            self.res_vec_type = pgexpr_resolve(self.x)?;
        }
        Ok(())
    }
    fn has_val_cache(&self) -> bool {
        !self.x.val_cache.is_null()
    }
    fn val_cache_disabled(&self) -> bool {
        // SAFETY: checked non-null.
        unsafe { !self.x.val_cache.is_null() && (*self.x.val_cache).disabled }
    }
    fn teardown_val_cache(&mut self) -> Result<(), SiftError> {
        let vc = self.x.val_cache;
        if !vc.is_null() {
            // SAFETY: `vc` is valid.
            let ccx = unsafe { (*vc).cache_cx as usize as u64 };
            let _ = s1_exec_q(1, ccx, vc as usize as u64, 0, 0, 3)?;
            self.x.val_cache = ptr::null_mut();
        }
        Ok(())
    }
    fn val_cache_step_row(&mut self, r: u16) -> Result<(), SiftError> {
        let vc = self.x.val_cache;
        // SAFETY: caller checks `has_val_cache()`.
        let vc_ref = unsafe { &mut *vc };
        if vc_ref.disabled {
            return self.eval_one_and_store(r);
        }
        if !self.vec_valid_at(0, r) {
            if !vc_ref.null_valid {
                let (v, isnull, sz) = self.eval_one_row(r, true)?;
                vc_ref.null_val = v as usize;
                vc_ref.null_isnull = isnull;
                vc_ref.null_valid = true;
                if !self.x.eval_byval && !isnull {
                    vc_ref.mem_bytes += sz;
                }
            }
            self.set_eval_row(r, vc_ref.null_val as u64, vc_ref.null_isnull);
            return Ok(());
        }
        let v0_ptr = self.inputs[0];
        let v0 = self.vec_ref(0);
        let mut ikey = 0i64;
        let mut sptr: *const u8 = ptr::null();
        let mut slen = 0u32;
        if vc_ref.is_text {
            // SAFETY: `v0_ptr` is valid for row `r`.
            let mut rc = unsafe { sift_rs_val_cache_extract_text(v0_ptr, r, &mut sptr, &mut slen) };
            if rc == 0 {
                let pt_cx = s1_exec_q(3, self.x.econtext as usize as u64, 0, 0, 0, 11)?[0];
                let old = s1_exec_q(1, pt_cx, 0, 0, 0, 7)?[0];
                let vd = self.fetch_input0(v0_ptr, r)?;
                if vd[1] == 0 {
                    let dt = s1_exec_q(3, vd[0], 0, 0, 0, 12)?;
                    sptr = dt[0] as usize as *const u8;
                    slen = dt[1] as u32;
                    rc = if slen <= 256 { 2 } else { 1 };
                } else {
                    rc = 1;
                }
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            }
            if rc != 2 {
                return self.eval_one_and_store(r);
            }
        } else if v0.r#type == SVEC_I32 {
            // SAFETY: `v0.data` holds `i32` values for active rows.
            ikey = i64::from(unsafe { *v0.data.cast::<i32>().add(usize::from(r)) });
        } else if v0.r#type == SVEC_I64 {
            // SAFETY: `v0.data` holds `i64` values for active rows.
            ikey = unsafe { *v0.data.cast::<i64>().add(usize::from(r)) };
        } else {
            let inp = self.x.inputs[0];
            let d = self.fetch_input0(v0_ptr, r)?[0];
            ikey = match inp.typid {
                21 => d as i16 as i64,
                23 | 1082 => d as i32 as i64,
                _ => d as i64,
            };
        }
        // SAFETY: `sptr` is valid for `slen` bytes when `vc_ref.is_text`.
        let hash = unsafe { sift_rs_val_cache_hash(vc_ref.is_text, ikey, sptr, slen) };
        let mut out_val = 0usize;
        let mut out_null = false;
        // SAFETY: `vc` and `sptr` are valid.
        if unsafe {
            sift_rs_val_cache_lookup(vc, hash, ikey, sptr, slen, &mut out_val, &mut out_null)
        } {
            self.set_eval_row(r, out_val as u64, out_null);
            return Ok(());
        }
        if vc_ref.frozen {
            // SAFETY: `vc` is valid.
            unsafe { sift_rs_val_cache_note_frozen_miss(vc) };
            return self.eval_one_and_store(r);
        }
        let mut kcopy: *const u8 = ptr::null();
        let mut extra = 0usize;
        let mut can_ins = false;
        host_try_uninit(|eb| {
            // SAFETY: `vc` and `sptr` are valid.
            unsafe {
                sift_rs_val_cache_prepare_insert(
                    vc,
                    sptr,
                    slen,
                    &mut kcopy,
                    &mut extra,
                    &mut can_ins,
                    eb,
                )
            }
        })?;
        if !can_ins {
            return self.eval_one_and_store(r);
        }
        let (val, isnull, sz) = self.eval_one_row(r, true)?;
        if !self.x.eval_byval && !isnull {
            extra += sz;
        }
        // SAFETY: `vc` and `kcopy` are valid.
        unsafe {
            sift_rs_val_cache_finish_insert(
                vc,
                hash,
                ikey,
                kcopy,
                slen,
                val as usize,
                isnull,
                extra,
            );
        }
        self.set_eval_row(r, val, isnull);
        Ok(())
    }
    fn val_cache_finish_batch(&mut self) -> Result<(), SiftError> {
        if self.detoast_fb {
            self.reset_econtext()?;
        }
        Ok(())
    }
    fn has_step(&self) -> bool {
        self.x.step.us != 0
    }
    fn step_runs(
        &mut self,
        heads_mask: &mut [u64; VEC_WORDS],
        head_of: &mut [u16; VEC_LEN],
    ) -> Result<u16, SiftError> {
        Ok(s1_exec_6(
            5,
            [
                (&mut self.x.step as *mut CSiftAggStep) as usize as u64,
                self.inputs[0] as usize as u64,
                self.bs as usize as u64,
                heads_mask.as_mut_ptr() as usize as u64,
                head_of.as_mut_ptr() as usize as u64,
                0,
            ],
            5,
            0,
        )?[0] as u16)
    }
    fn copy_eval_from_head(&mut self, dst: u16, src: u16) {
        let d = usize::from(dst);
        let s = usize::from(src);
        self.x.vals[d] = self.x.vals[s];
        self.x.isnull[d] = self.x.isnull[s];
    }
    fn zero_out_valid(&mut self) {
        if !self.out.is_null() {
            // SAFETY: `self.out` is valid.
            unsafe { (*self.out).valid.fill(0) };
        }
    }
    fn or_out_valid_word(&mut self, w: usize, bits: u64) {
        if !self.out.is_null() {
            // SAFETY: `self.out` is valid and `w < VEC_WORDS`.
            unsafe { (*self.out).valid[w] |= bits };
        }
    }
    fn eval_row_is_null(&self, r: u16) -> bool {
        self.x.isnull[usize::from(r)]
    }
    fn eval_row_val(&self, r: u16) -> u64 {
        self.x.vals[usize::from(r)] as u64
    }
    fn eval_byval(&self) -> bool {
        self.x.eval_byval
    }
}

fn read_coal_args(x: &CSiftAggPgExpr) -> Vec<CoalArgSpec> {
    let n = (x.coal.nargs.max(0) as usize).min(MAX_COLS);
    let mut v = Vec::with_capacity(n);
    for a in &x.coal.arg[..n] {
        v.push(CoalArgSpec {
            is_const: a.is_const,
            const_isnull: a.constisnull,
            in_idx: a.in_idx.max(0) as usize,
            const_val: a.constval as u64,
        });
    }
    v
}

/// Unified Rust dispatcher for `sift_agg_{coal_eval,pgexpr_eval_rows,pgexpr_eval,coal_derive,pgexpr_derive_row,pgexpr_derive}`.
///
/// # Safety
/// All non-null pointers must uphold `SiftAggPgExpr` / `SiftVec` / `SiftBatchSel` / `SiftVxOut` C-ABI contracts.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn expr_eval_dispatch(
    mode: c_int,
    x: *mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
    mask_override: *const u64,
    row_or_nw: u16,
    all_valid_io: *mut bool,
    res_vec_type: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid `SiftAggPgExpr`.
    let x_ref = unsafe { x.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: "null SiftAggPgExpr".into(),
    })?;
    let nin = (x_ref.nin.max(0) as usize).min(MAX_COLS);
    // SAFETY: caller passes `nin` input vector pointers when `nin > 0`.
    let in_slice = unsafe { crate::guard::opt_slice(inputs, nin) };
    let detoast_fb = if !x_ref.val_cache.is_null() && !in_slice.is_empty() {
        // SAFETY: `val_cache` and `in_slice[0]` are valid.
        unsafe {
            (*x_ref.val_cache).is_text
                && (*in_slice[0]).r#type != SVEC_STRVIEW
                && (*in_slice[0]).r#type != SVEC_DICT32
        }
    } else {
        false
    };
    let coal_active = x_ref.coal.active;
    let coal_all_simple = x_ref.coal.all_simple;
    let coal_args = if coal_active {
        read_coal_args(x_ref)
    } else {
        Vec::new()
    };
    let mut host = CExprHost {
        x: x_ref,
        inputs: in_slice,
        in_ptr: inputs as usize as u64,
        bs,
        out,
        res_vec_type,
        detoast_fb,
    };
    // SAFETY: `bs` is valid for every mode that reads it (1-4 and 6).
    let batch = || unsafe { &*bs };
    match mode {
        1 => run_coal_eval(
            &mut host,
            &coal_args,
            coal_all_simple,
            &batch().mask,
            batch().n_raw,
        )?,
        2 => run_eval_rows(
            &mut host,
            coal_active,
            coal_all_simple,
            &coal_args,
            &batch().mask,
            batch().n_raw,
        )?,
        3 => run_pgexpr_eval(
            &mut host,
            coal_active,
            coal_all_simple,
            &coal_args,
            &batch().mask,
            batch().n_raw,
        )?,
        4 => {
            let b = batch();
            run_coal_derive(
                &mut host,
                coal_all_simple,
                &coal_args,
                &b.mask,
                b.n_raw,
                b.all_active,
            )?;
        }
        5 => {
            // SAFETY: `all_valid_io` is valid for mode 5 (`derive_row`).
            let av = unsafe { all_valid_io.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
                msg: "null all_valid".into(),
            })?;
            run_derive_row(
                &mut host,
                coal_active,
                coal_all_simple,
                &coal_args,
                row_or_nw,
                av,
            )?;
        }
        6 => {
            let b = batch();
            run_pgexpr_derive(
                &mut host,
                coal_active,
                coal_all_simple,
                &coal_args,
                &b.mask,
                b.n_raw,
                b.all_active,
            )?;
        }
        7 => {
            // SAFETY: `mask_override` and `all_valid_io` are valid for mode 7 (`derive_put`).
            let m = unsafe { crate::guard::opt_slice(mask_override, usize::from(row_or_nw)) };
            // SAFETY: `all_valid_io` is valid.
            let av = unsafe { all_valid_io.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
                msg: "null all_valid".into(),
            })?;
            host.derive_put_mask(m, usize::from(row_or_nw), av)?;
        }
        _ => {}
    }
    Ok(())
}
