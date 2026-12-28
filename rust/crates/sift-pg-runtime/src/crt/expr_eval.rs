use crate::guard::call_host;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::expr_eval::{
    CoalArgSpec, ExprEvalHost, VEC_LEN, VEC_WORDS, run_derive_row, run_pgexpr_derive,
    run_pgexpr_eval,
};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftVxOut;
pub use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
pub(crate) use sift_pg_agg_exec::shared::sys::crt_expr_eval::{
    CSiftAggStep, CSiftCoalesceArg, MAX_COLS,
};
use sift_pg_agg_exec::{
    CSiftBatchSel, CSiftVec, SVEC_DATUM, SVEC_DICT32, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_pg_agg_plan::plan::expr::coalesce::{
    sift_rs_coal_can_put_vec, sift_rs_coal_put_vec_native, sift_rs_pgexpr_derive_end,
    sift_rs_val_cache_extract_text, sift_rs_val_cache_finish_insert, sift_rs_val_cache_hash,
    sift_rs_val_cache_lookup, sift_rs_val_cache_note_frozen_miss, sift_rs_val_cache_prepare_insert,
};
use sift_pg_agg_plan::plan::expr::compile::pgexpr_resolve;
use sift_pg_agg_plan::plan::s1::exec::executor;
use sift_pg_base::host_result;
fn put_const_row(
    x: &CSiftAggPgExpr,
    out: *mut CSiftVxOut,
    val: u64,
    r: u16,
) -> Result<(), SiftError> {
    unsafe {
        if out.is_null() {
            return Ok(());
        }
        if x.res_native {
            let _ = executor::put_result(
                u64::from(x.restype),
                (*out).data.cast(),
                u64::from(r),
                val,
                ((x as *const CSiftAggPgExpr).cast_mut().cast::<c_void>()).cast(),
            )?;
        } else {
            *(*out).data.cast::<usize>().add(usize::from(r)) = val as usize;
        }
        Ok(())
    }
}
unsafe extern "C" {
    fn sift_pgexpr_eval_mask(
        x: *mut CSiftAggPgExpr,
        inputs: *const *const CSiftVec,
        result: *mut sift_abi::HostMemCtx,
        mask: *const u64,
        first: c_int,
        nw: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe fn eval_mask(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    result: *mut c_void,
    mask: &[u64],
    first: u16,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_pgexpr_eval_mask(
            x,
            inputs,
            result.cast(),
            mask.as_ptr(),
            first.into(),
            mask.len() as i32
        ))
    }
}
pub unsafe fn eval_one_row_pub(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    r: u16,
    rcx: u64,
    _to_cache: bool,
) -> Result<(u64, bool), SiftError> {
    unsafe { eval_mask(x, inputs, (rcx as *mut u8).cast(), &[1], r)? };
    Ok((x.vals[usize::from(r)] as u64, x.isnull[usize::from(r)]))
}
struct CExprHost<'a> {
    x: &'a mut CSiftAggPgExpr,
    inputs: &'a [*const CSiftVec],
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
    res_vec_type: u32,
    detoast_fb: bool,
}
impl CExprHost<'_> {
    #[inline]
    fn vec_ref(&self, idx: usize) -> &CSiftVec {
        unsafe { &*self.inputs[idx] }
    }
    #[inline]
    fn vec_bit(bits: *const u64, r: u16) -> bool {
        if bits.is_null() {
            return false;
        }
        let w = usize::from(r >> 6);
        let b = r & 63;
        unsafe { ((*bits.add(w)) >> b) & 1 != 0 }
    }
    fn eval_one_and_store(&mut self, r: u16) -> Result<(), SiftError> {
        let (v, isnull, _) = self.eval_one_row(r, false)?;
        self.set_eval_row(r, v, isnull);
        Ok(())
    }
    fn fetch_input0(&self, v0_ptr: *const CSiftVec, r: u16) -> Result<(u64, bool), SiftError> {
        let inp = self.x.inputs[0];
        let out = executor::vector_datum(
            v0_ptr.cast_mut().cast::<c_void>().cast(),
            u64::from(r),
            u64::from(inp.typid),
            inp.scale as u32 as u64,
        )?;
        Ok((out.0, out.1 != 0))
    }
}
impl ExprEvalHost for CExprHost<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = executor::ast_check_stack()?;
        Ok(())
    }
    fn eval_one_row(&mut self, r: u16, to_cache: bool) -> Result<(u64, bool, usize), SiftError> {
        unsafe {
            let rcx = if to_cache {
                ((*self.x.val_cache).cache_cx).cast::<c_void>()
            } else {
                (self.x.result_cx).cast::<c_void>()
            };
            let (res, isnull) = eval_one_row_pub(
                self.x,
                self.inputs.as_ptr(),
                r,
                (rcx) as usize as u64,
                to_cache,
            )?;
            let sz = if to_cache && !self.x.eval_byval && !isnull {
                executor::datum_size(res, 0, i64::from(self.x.eval_typlen as u16 as u64 as i16))?
                    as usize
            } else {
                0
            };
            Ok((res, isnull, sz))
        }
    }
    fn eval_rows_mask(&mut self, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        let result = self.x.result_cx;
        unsafe { eval_mask(self.x, self.inputs.as_ptr(), result.cast(), &mask[..nw], 0) }
    }
    fn set_eval_row(&mut self, r: u16, val: u64, isnull: bool) {
        let i = usize::from(r);
        self.x.vals[i] = val as usize;
        self.x.isnull[i] = isnull;
    }
    fn copy_eval_datum(&mut self, val: u64) -> Result<u64, SiftError> {
        let old = executor::switch((self.x.result_cx).cast());
        let d = executor::copy_datum(val, 0, i64::from(self.x.eval_typlen as u16 as u64 as i16))?;
        let _ = executor::switch(old);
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
            unsafe { *v.valid.add(w) }
        }
    }
    fn coal_eval_vec_row(&mut self, in_idx: usize, r: u16, nan: bool) -> Result<u64, SiftError> {
        let sv = self.inputs[in_idx];
        let inp = self.x.inputs[in_idx];
        if self.x.eval_byval {
            return Ok(executor::native_datum(
                sv.cast_mut().cast::<c_void>().cast(),
                u64::from(r),
                u64::from(inp.typid),
                inp.scale as u32 as u64,
            )?);
        }
        let old = executor::switch((self.x.result_cx).cast());
        let mut d = if nan {
            executor::numeric_nan()?
        } else {
            executor::native_datum(
                sv.cast_mut().cast::<c_void>().cast(),
                u64::from(r),
                u64::from(inp.typid),
                inp.scale as u32 as u64,
            )?
        };
        if self.vec_ref(in_idx).r#type == SVEC_DATUM {
            d = executor::copy_datum(d, 0, i64::from(self.x.eval_typlen as u16 as u64 as i16))?;
        }
        let _ = executor::switch(old);
        Ok(d)
    }
    fn coal_can_put_vec(&self, in_idx: usize) -> bool {
        let sv = self.inputs[in_idx];
        unsafe { sift_rs_coal_can_put_vec(self.x.res_native, self.x.restype, &*sv) }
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
        unsafe {
            let sv = self.vec_ref(in_idx);
            if sv.r#type == SVEC_DATUM {
                let mut bits = take;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as u16;
                    bits &= bits - 1;
                    let r = w * 64 + bit;
                    let val = (*sv.data.cast::<usize>().add(usize::from(r))) as u64;
                    put_const_row(self.x, self.out, val, r)?;
                }
                return Ok(());
            }
            if self.x.res_native && !self.out.is_null() {
                sift_rs_coal_put_vec_native(self.inputs[in_idx], take, w, (*self.out).data.cast());
            }
            Ok(())
        }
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
                unsafe { (*self.out).valid[w] |= vw };
            }
        }
        Ok(())
    }
    fn derive_end(&mut self, all_valid: bool) -> Result<(), SiftError> {
        unsafe {
            sift_rs_pgexpr_derive_end(
                sift_pg_agg_plan::plan::expr::coalesce::SiftRsPgexprDeriveEndArgs {
                    native: self.x.res_native,
                    restype: self.x.restype,
                    res_vec_type: self.res_vec_type,
                    res_typlen: self.x.res_typlen,
                    res_typbyval: self.x.res_typbyval,
                    bs: self.bs,
                    all_valid,
                    out: self.out,
                },
            );
        }
        Ok(())
    }
    fn reset_result_cx(&mut self) -> Result<(), SiftError> {
        if !self.x.result_cx.is_null() {
            let _ = executor::reset_context((self.x.result_cx).cast())?;
        }
        Ok(())
    }
    fn reset_econtext(&mut self) -> Result<(), SiftError> {
        let _ = executor::reset_expression_context((self.x.econtext).cast())?;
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
        unsafe { !self.x.val_cache.is_null() && (*self.x.val_cache).disabled }
    }
    fn teardown_val_cache(&mut self) -> Result<(), SiftError> {
        let vc = self.x.val_cache;
        if !vc.is_null() {
            let ccx = unsafe { ((*vc).cache_cx).cast::<c_void>() };
            let _ = executor::delete_context(ccx.cast())?;
            let _ = executor::free(vc.cast())?;
            self.x.val_cache = ptr::null_mut();
        }
        Ok(())
    }
    fn val_cache_step_row(&mut self, r: u16) -> Result<(), SiftError> {
        unsafe {
            let vc = self.x.val_cache;
            let vc_ref = &mut *vc;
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
            let mut sptr = ptr::null();
            let mut slen = 0u32;
            if vc_ref.is_text {
                let mut rc = sift_rs_val_cache_extract_text(&*v0_ptr, r, &mut sptr, &mut slen);
                if rc == 0 {
                    let pt_cx = executor::tuple_memory((self.x.econtext).cast());
                    let old = executor::switch(pt_cx);
                    let vd = self.fetch_input0(v0_ptr, r)?;
                    if !vd.1 {
                        let dt = executor::packed_bytes(vd.0)?;
                        sptr = (dt.0).cast();
                        slen = dt.1 as u32;
                        rc = if slen <= 256 { 2 } else { 1 };
                    } else {
                        rc = 1;
                    }
                    let _ = executor::switch(old);
                }
                if rc != 2 {
                    return self.eval_one_and_store(r);
                }
            } else if v0.r#type == SVEC_I32 {
                ikey = i64::from(*v0.data.cast::<i32>().add(usize::from(r)));
            } else if v0.r#type == SVEC_I64 {
                ikey = *v0.data.cast::<i64>().add(usize::from(r));
            } else {
                let inp = self.x.inputs[0];
                let d = self.fetch_input0(v0_ptr, r)?.0;
                ikey = match inp.typid {
                    21 => d as i16 as i64,
                    23 | 1082 => d as i32 as i64,
                    _ => d as i64,
                };
            }
            let hash = sift_rs_val_cache_hash(vc_ref.is_text, ikey, sptr, slen);
            let mut out_val = 0usize;
            let mut out_null = false;
            if sift_rs_val_cache_lookup(
                &mut *vc,
                hash,
                ikey,
                sptr,
                slen,
                &mut out_val,
                &mut out_null,
            ) {
                self.set_eval_row(r, out_val as u64, out_null);
                return Ok(());
            }
            if vc_ref.frozen {
                sift_rs_val_cache_note_frozen_miss(&mut *vc);
                return self.eval_one_and_store(r);
            }
            let mut kcopy = ptr::null();
            let mut extra = 0usize;
            let mut can_ins = false;
            call_host(|eb| {
                sift_rs_val_cache_prepare_insert(
                    vc,
                    sptr,
                    slen,
                    &mut kcopy,
                    &mut extra,
                    &mut can_ins,
                    eb,
                )
            })?;
            if !can_ins {
                return self.eval_one_and_store(r);
            }
            let (val, isnull, sz) = self.eval_one_row(r, true)?;
            if !self.x.eval_byval && !isnull {
                extra += sz;
            }
            sift_rs_val_cache_finish_insert(
                sift_pg_agg_plan::plan::expr::coalesce::SiftRsValCacheFinishInsertArgs {
                    vc,
                    hash,
                    ikey,
                    kcopy,
                    slen,
                    val: val as usize,
                    isnull,
                    extra,
                },
            );
            self.set_eval_row(r, val, isnull);
            Ok(())
        }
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
        Ok(executor::step_runs(
            ((&mut self.x.step as *mut CSiftAggStep).cast::<c_void>()).cast(),
            self.inputs[0].cast_mut().cast::<c_void>().cast(),
            self.bs.cast_mut().cast::<c_void>().cast(),
            heads_mask.as_mut_ptr().cast::<c_void>().cast(),
            head_of.as_mut_ptr().cast::<c_void>().cast(),
        )? as u16)
    }
    fn copy_eval_from_head(&mut self, dst: u16, src: u16) {
        let d = usize::from(dst);
        let s = usize::from(src);
        self.x.vals[d] = self.x.vals[s];
        self.x.isnull[d] = self.x.isnull[s];
    }
    fn zero_out_valid(&mut self) {
        if !self.out.is_null() {
            unsafe { (*self.out).valid.fill(0) };
        }
    }
    fn or_out_valid_word(&mut self, w: usize, bits: u64) {
        if !self.out.is_null() {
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
struct Coalesce {
    active: bool,
    all_simple: bool,
    args: Vec<CoalArgSpec>,
}
unsafe fn expr_host<'a>(
    x: *mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
    res_vec_type: u32,
) -> Result<(CExprHost<'a>, Coalesce), SiftError> {
    unsafe {
        let x = x
            .as_mut()
            .ok_or_else(|| SiftError::invalid("null SiftAggPgExpr"))?;
        let inputs = crate::guard::opt_slice(inputs, (x.nin.max(0) as usize).min(MAX_COLS));
        let detoast_fb = !x.val_cache.is_null()
            && !inputs.is_empty()
            && (*x.val_cache).is_text
            && !matches!((*inputs[0]).r#type, SVEC_STRVIEW | SVEC_DICT32);
        let coalesce = Coalesce {
            active: x.coal.active,
            all_simple: x.coal.all_simple,
            args: if x.coal.active {
                read_coal_args(x)
            } else {
                Vec::new()
            },
        };
        Ok((
            CExprHost {
                x,
                inputs,
                bs,
                out,
                res_vec_type,
                detoast_fb,
            },
            coalesce,
        ))
    }
}
pub unsafe fn expr_evaluate(
    x: *mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    res_vec_type: u32,
) -> Result<(), SiftError> {
    let (mut host, coal) = unsafe { expr_host(x, inputs, bs, ptr::null_mut(), res_vec_type)? };
    let b = unsafe { &*bs };
    run_pgexpr_eval(
        &mut host,
        coal.active,
        coal.all_simple,
        &coal.args,
        &b.mask,
        b.n_raw,
    )?;
    Ok(())
}
pub unsafe fn expr_derive(
    x: *mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
    res_vec_type: u32,
) -> Result<(), SiftError> {
    let (mut host, coal) = unsafe { expr_host(x, inputs, bs, out, res_vec_type)? };
    let b = unsafe { &*bs };
    run_pgexpr_derive(
        &mut host,
        coal.active,
        coal.all_simple,
        &coal.args,
        &b.mask,
        b.n_raw,
        b.all_active,
    )?;
    Ok(())
}
pub unsafe fn expr_derive_row(
    x: *mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    row: u16,
    out: *mut CSiftVxOut,
    all_valid: &mut bool,
    res_vec_type: u32,
) -> Result<(), SiftError> {
    let (mut host, coal) = unsafe { expr_host(x, inputs, ptr::null(), out, res_vec_type)? };
    run_derive_row(
        &mut host,
        coal.active,
        coal.all_simple,
        &coal.args,
        row,
        all_valid,
    )?;
    Ok(())
}
