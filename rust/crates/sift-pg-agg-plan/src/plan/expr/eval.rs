//! Evaluates PostgreSQL expressions over the rows of a batch.
use crate::plan::expr::compile::{derived_vector_type, pgexpr_resolve};
use crate::plan::s1::exec::executor;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::VAL_CACHE_MAX_KEY_LEN;
use sift_agg_vexpr::ext::{scatter_masked_slice, word_rows};
use sift_col_am::expr_eval::{
    CoalArgSpec, ExprEvalHost, VEC_LEN, VEC_WORDS, run_derive_row, run_pgexpr_derive, run_pgexpr_eval,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftVxOut;
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::value_cache::{ValueCache, ValueKey};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts, make_strview};
use sift_pg_base::abi::sift_types::SiftGranuleDict;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::borrow::PgRef;

sift_pg_base::pg_status! {
    fn sift_pgexpr_eval_mask(x: *mut CSiftAggPgExpr, inputs: *const *const CSiftVec, result: *mut sift_abi::HostMemCtx, mask: *const u64, first: c_int, nw: c_int);
}

struct Evaluation<'a> {
    x: &'a mut CSiftAggPgExpr,
    inputs: &'a [*const CSiftVec],
    sel: Option<&'a CSiftBatchSel>,
    out: Option<&'a mut CSiftVxOut>,
    res_vec_type: u32,
    detoasts_input: bool,
}
impl<'a> Evaluation<'a> {
    /// # Safety
    /// `inputs` points to one live vector for each input of `x`, each with values for every row that is evaluated.
    unsafe fn new(
        x: &'a mut CSiftAggPgExpr,
        inputs: *const *const CSiftVec,
        sel: Option<&'a CSiftBatchSel>,
        out: Option<&'a mut CSiftVxOut>,
        res_vec_type: u32,
    ) -> Self {
        // SAFETY: the caller passes one vector pointer for each input, and the cache lives as long as `x`.
        let (inputs, detoasts_input) = unsafe {
            let inputs = opt_slice(inputs, (x.nin.max(0) as usize).min(MAX_COLS));
            let native = |v: &*const CSiftVec| matches!((**v).ty(), SVEC_STRVIEW | SVEC_DICT32);
            let text = x.val_cache.as_ref().is_some_and(ValueCache::is_text);
            (inputs, text && inputs.first().is_some_and(|v| !native(v)))
        };
        Self { x, inputs, sel, out, res_vec_type, detoasts_input }
    }
    fn coalesce_args(&self) -> Vec<CoalArgSpec> {
        let plan = &self.x.coal;
        let n = if plan.active { plan.nargs.max(0) as usize } else { 0 };
        let spec = |a: &sift_pg_agg_abi::crt_expr_eval::CSiftCoalesceArg| CoalArgSpec {
            is_const: a.is_const,
            const_isnull: a.constisnull,
            in_idx: a.in_idx.max(0) as usize,
            const_val: a.constval as u64,
        };
        plan.arg[..n.min(MAX_COLS)].iter().map(spec).collect()
    }
    fn input(&self, idx: usize) -> &'a CSiftVec {
        // SAFETY: `new` requires a live vector behind every input pointer.
        unsafe { &*self.inputs[idx] }
    }
    fn cache(&mut self) -> Option<&mut ValueCache<'static>> {
        // SAFETY: the cache belongs to `x`, which is borrowed mutably.
        unsafe { self.x.val_cache.as_mut() }
    }
    fn typlen(&self) -> i64 {
        i64::from(self.x.eval_typlen)
    }
    fn eval_mask(
        &mut self,
        mask: &[u64],
        first: u16,
        cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    ) -> Result<(), SiftError> {
        if self.inputs.len() as c_int != self.x.nin {
            return Err(SiftError::invariant("expression input count does not match its vectors"));
        }
        let inputs = if self.inputs.is_empty() { ptr::null() } else { self.inputs.as_ptr() };
        let words = mask.len() as c_int;
        let cx_p = cx.map_or(ptr::null_mut(), PgRef::as_ptr);
        // SAFETY: `new` requires live inputs, and the mask selects rows of one batch.
        sift_pg_base::pg::pg_try(|eb| unsafe {
            sift_pgexpr_eval_mask(self.x, inputs, cx_p, mask.as_ptr(), first.into(), words, eb)
        })
    }
    fn eval_and_store(&mut self, r: u16) -> Result<(), SiftError> {
        // SAFETY: `self.x.result_cx` is null or a live PostgreSQL `MemoryContext`.
        let cx = unsafe { PgRef::from_raw(self.x.result_cx) };
        self.eval_mask(&[1], r, cx)
    }
    fn eval_for_cache(&mut self, r: u16) -> Result<(u64, bool, usize), SiftError> {
        // SAFETY: the cache context is live for the lifetime of `self.x`.
        let cx = self.cache().and_then(|c| unsafe { PgRef::from_raw(c.context().as_ptr()) });
        self.eval_mask(&[1], r, cx)?;
        let (val, isnull) = (self.eval_row_val(r), self.eval_row_is_null(r));
        let bytes = if self.x.eval_byval || isnull { 0 } else { executor::datum_size(val, 0, self.typlen())? as usize };
        Ok((val, isnull, bytes))
    }
    fn first_input_datum(&self, r: u16) -> Result<(u64, bool), SiftError> {
        let inp = self.x.inputs[0];
        let (val, isnull) = executor::vector_datum(
            unsafe { PgRef::from_raw(self.inputs[0].cast_mut().cast()) },
            u64::from(r),
            u64::from(inp.typid),
            u64::from(inp.scale as u32),
        )?;
        Ok((val, isnull != 0))
    }
    fn native_datum(&self, idx: usize, r: u16) -> Result<u64, SiftError> {
        let inp = self.x.inputs[idx];
        executor::native_datum(
            unsafe { PgRef::from_raw(self.inputs[idx].cast_mut().cast()) },
            u64::from(r),
            u64::from(inp.typid),
            u64::from(inp.scale as u32),
        )
    }
    /// The value of the one input at `r`, or `None` when it is too long to keep or its text cannot be read.
    fn cache_key(&self, text: bool, r: u16) -> Result<Option<ValueKey<'a>>, SiftError> {
        let (v, row) = (self.input(0), usize::from(r));
        if !text {
            // SAFETY: `new` requires values for every row that is evaluated.
            let val = match v.ty() {
                SVEC_I32 | SVEC_I64 => unsafe {
                    if v.ty() == SVEC_I32 {
                        i64::from(v.data_mut_ptr().cast::<i32>().add(row).read_unaligned())
                    } else {
                        v.data_mut_ptr().cast::<i64>().add(row).read_unaligned()
                    }
                },
                _ => {
                    let val = self.first_input_datum(r)?.0;
                    match self.x.inputs[0].typid {
                        INT2OID => i64::from(val as i16),
                        INT4OID | DATEOID => i64::from(val as i32),
                        _ => val as i64,
                    }
                }
            };
            return Ok(Some(ValueKey::Int(val)));
        }
        let bytes: &'a [u8] = match v.ty() {
            // SAFETY: as above; the bytes of a view and of a dictionary live as long as the vector.
            SVEC_STRVIEW | SVEC_DICT32 => unsafe {
                if v.ty() == SVEC_STRVIEW {
                    (*v.data_mut_ptr().cast::<CSiftStrView>().add(row)).as_bytes()
                } else {
                    let dict = &*v.dict_ptr().cast::<SiftGranuleDict>();
                    dict.value(v.data_mut_ptr().cast::<u32>().add(row).read_unaligned())
                }
            },
            _ => {
                let cx = executor::tuple_memory(unsafe { PgRef::from_raw(self.x.econtext.cast()) });
                // SAFETY: the per-tuple context of the expression is live until the batch ends.
                let _mcxt = unsafe { PgMcxtGuard::switch(cx.as_ptr()) };
                let (val, isnull) = self.first_input_datum(r)?;
                if isnull {
                    return Ok(None);
                }
                let packed = executor::packed_bytes(val)?;
                // SAFETY: `packed_bytes` returns `len` bytes in the per-tuple context.
                unsafe { opt_slice(packed.data.cast(), packed.len as usize) }
            }
        };
        Ok((bytes.len() <= VAL_CACHE_MAX_KEY_LEN).then_some(ValueKey::Text(bytes)))
    }
    fn put_row(&mut self, val: u64, r: u16) -> Result<(), SiftError> {
        let Some(out) = self.out.as_deref_mut() else {
            return Ok(());
        };
        if self.x.res_native {
            let expr = ptr::from_mut::<CSiftAggPgExpr>(self.x).cast();
            return executor::put_result(
                self.x.restype.into(),
                unsafe { PgRef::from_raw(out.data.cast()) },
                r.into(),
                val,
                unsafe { PgRef::from_raw(expr) },
            );
        }
        // SAFETY: the output buffer holds a datum for every row of a batch.
        unsafe { out.data.cast::<usize>().add(usize::from(r)).write(val as usize) };
        Ok(())
    }
}
fn vec_bit(v: &CSiftVec, is_nan: bool, r: u16) -> bool {
    let bits = if is_nan { v.nan_ptr() } else { v.valid_mut_ptr() };
    // SAFETY: a bitmap of a vector is null or has a bit for each row of a batch.
    !bits.is_null() && unsafe { *bits.add(usize::from(r / 64)) } >> (r % 64) & 1 != 0
}
fn rows_of(mask: &[u64]) -> impl Iterator<Item = u16> + '_ {
    mask.iter().enumerate().flat_map(|(w, &word)| word_rows(w, word)).map(|r| r as u16)
}
impl ExprEvalHost for Evaluation<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        executor::ast_check_stack()?;
        Ok(())
    }
    fn eval_one_row(&mut self, r: u16, to_cache: bool) -> Result<(u64, bool, usize), SiftError> {
        if to_cache {
            return self.eval_for_cache(r);
        }
        self.eval_and_store(r)?;
        Ok((self.eval_row_val(r), self.eval_row_is_null(r), 0))
    }
    fn eval_rows_mask(&mut self, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        // SAFETY: `self.x.result_cx` is null or a live PostgreSQL `MemoryContext`.
        let cx = unsafe { PgRef::from_raw(self.x.result_cx) };
        self.eval_mask(&mask[..nw], 0, cx)
    }
    fn set_eval_row(&mut self, r: u16, val: u64, isnull: bool) {
        self.x.vals[usize::from(r)] = val as usize;
        self.x.isnull[usize::from(r)] = isnull;
    }
    fn copy_eval_datum(&mut self, val: u64) -> Result<u64, SiftError> {
        // SAFETY: the result context lives as long as the expression.
        let _mcxt = unsafe { PgMcxtGuard::switch(self.x.result_cx.cast()) };
        executor::copy_datum(val, 0, self.typlen())
    }
    fn vec_valid_at(&self, in_idx: usize, r: u16) -> bool {
        let v = self.input(in_idx);
        v.all_valid || vec_bit(v, false, r)
    }
    fn vec_nan_at(&self, in_idx: usize, r: u16) -> bool {
        vec_bit(self.input(in_idx), true, r)
    }
    fn vec_valid_word(&self, in_idx: usize, w: usize) -> u64 {
        let v = self.input(in_idx);
        if v.all_valid {
            u64::MAX
        } else if v.valid_mut_ptr().is_null() {
            0
        } else {
            // SAFETY: the bitmap has a bit for each row of a batch.
            unsafe { *v.valid_mut_ptr().add(w) }
        }
    }
    fn coal_eval_vec_row(&mut self, in_idx: usize, r: u16, nan: bool) -> Result<u64, SiftError> {
        if self.x.eval_byval {
            return self.native_datum(in_idx, r);
        }
        // SAFETY: the result context lives as long as the expression.
        let _mcxt = unsafe { PgMcxtGuard::switch(self.x.result_cx.cast()) };
        let val = if nan { executor::numeric_nan()? } else { self.native_datum(in_idx, r)? };
        if self.input(in_idx).ty() == SVEC_DATUM {
            return executor::copy_datum(val, 0, self.typlen());
        }
        Ok(val)
    }
    fn coal_can_put_vec(&self, in_idx: usize) -> bool {
        let v = self.input(in_idx);
        let copied =
            matches!(v.ty(), SVEC_STRVIEW | SVEC_DICT32 | SVEC_F64 | SVEC_I64 | SVEC_I32 | SVEC_BOOL | SVEC_DATUM);
        v.nan_ptr().is_null()
            && if self.x.res_native { copied } else { v.ty() == SVEC_DATUM && v.typid == self.x.restype }
    }
    fn coal_put_const_batch(&mut self, val: u64, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        rows_of(&mask[..nw]).try_for_each(|r| self.put_row(val, r))
    }
    fn coal_put_const_row(&mut self, val: u64, r: u16) -> Result<(), SiftError> {
        self.put_row(val, r)
    }
    fn coal_put_vec_word(&mut self, in_idx: usize, take: u64, w: u16) -> Result<(), SiftError> {
        let v = self.input(in_idx);
        if v.ty() == SVEC_DATUM {
            return word_rows(usize::from(w), take).try_for_each(|r| {
                // SAFETY: `new` requires values for every row that is evaluated.
                let val = unsafe { v.data_mut_ptr().cast::<usize>().add(r).read_unaligned() };
                self.put_row(val as u64, r as u16)
            });
        }
        if self.x.res_native
            && let Some(out) = self.out.as_deref_mut()
        {
            // SAFETY: the output buffer has room for the widest value of every row of a batch.
            unsafe { copy_rows(v, take, w, out.data) };
        }
        Ok(())
    }
    fn derive_put_mask(&mut self, mask: &[u64], nw: usize, all_valid: &mut bool) -> Result<(), SiftError> {
        for r in rows_of(&mask[..nw]) {
            if self.eval_row_is_null(r) {
                *all_valid = false;
                continue;
            }
            self.put_row(self.eval_row_val(r), r)?;
            self.or_out_valid_word(usize::from(r / 64), 1u64 << (r % 64));
        }
        Ok(())
    }
    fn derive_end(&mut self, all_valid: bool) -> Result<(), SiftError> {
        if let (Some(sel), Some(out)) = (self.sel, self.out.as_deref_mut()) {
            publish_result(self.x, self.res_vec_type, sel, all_valid, out)?;
        }
        Ok(())
    }
    fn reset_result_cx(&mut self) -> Result<(), SiftError> {
        if !self.x.result_cx.is_null() {
            executor::reset_context(self.x.result_cx.cast())?;
        }
        Ok(())
    }
    fn reset_econtext(&mut self) -> Result<(), SiftError> {
        executor::reset_expression_context(self.x.econtext.cast())?;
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
        // SAFETY: the cache belongs to `x`.
        unsafe { self.x.val_cache.as_ref() }.is_some_and(ValueCache::is_disabled)
    }
    fn teardown_val_cache(&mut self) -> Result<(), SiftError> {
        if let Some(cx) = self.cache().map(|c| c.context().as_ptr()) {
            executor::delete_context(cx.cast())?;
            executor::free(self.x.val_cache.cast())?;
            self.x.val_cache = ptr::null_mut();
        }
        Ok(())
    }
    fn val_cache_step_row(&mut self, r: u16) -> Result<(), SiftError> {
        let valid = self.vec_valid_at(0, r);
        let Some(cache) = self.cache().filter(|c| !c.is_disabled()) else {
            return self.eval_and_store(r);
        };
        let text = cache.is_text();
        if !valid {
            let (val, isnull) = match cache.null_result() {
                Some(known) => known,
                None => {
                    let (val, isnull, bytes) = self.eval_for_cache(r)?;
                    if let Some(cache) = self.cache() {
                        cache.set_null_result(val, isnull, bytes);
                    }
                    (val, isnull)
                }
            };
            self.set_eval_row(r, val, isnull);
            return Ok(());
        }
        let Some(key) = self.cache_key(text, r)? else {
            return self.eval_and_store(r);
        };
        let Some(cache) = self.cache() else {
            return self.eval_and_store(r);
        };
        if let Some((val, isnull)) = cache.find(&key) {
            self.set_eval_row(r, val, isnull);
            return Ok(());
        }
        let Some(reserved) = cache.reserve(&key)? else {
            return self.eval_and_store(r);
        };
        let (val, isnull, bytes) = self.eval_for_cache(r)?;
        if let Some(cache) = self.cache() {
            cache.insert(reserved, val, isnull, bytes);
        }
        Ok(())
    }
    fn val_cache_finish_batch(&mut self) -> Result<(), SiftError> {
        if self.detoasts_input {
            self.reset_econtext()?;
        }
        Ok(())
    }
    fn has_step(&self) -> bool {
        self.x.step.us != 0
    }
    fn step_runs(&mut self, heads_mask: &mut [u64; VEC_WORDS], head_of: &mut [u16; VEC_LEN]) -> Result<u16, SiftError> {
        use sift_pg_agg_exec::views::{SelView, VecView};
        let sel = SelView::new(self.sel.ok_or_else(|| SiftError::invariant("step grouping needs a batch selection"))?);
        // SAFETY: the calendar expression's timestamp vector covers the whole input batch.
        let input = unsafe { VecView::with_len(self.input(0), sel.n_raw()) };
        crate::plan::host::exec::bridge::step_runs(&self.x.step, input, sel, heads_mask, head_of)
    }
    fn copy_eval_from_head(&mut self, dst: u16, src: u16) {
        self.set_eval_row(dst, self.eval_row_val(src), self.eval_row_is_null(src));
    }
    fn zero_out_valid(&mut self) {
        if let Some(out) = self.out.as_deref_mut() {
            out.valid.fill(0);
        }
    }
    fn or_out_valid_word(&mut self, w: usize, bits: u64) {
        if let Some(out) = self.out.as_deref_mut() {
            out.valid[w] |= bits;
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
/// # Safety
/// `v` and `out` hold a value of their type for each row of word `w` selected by `take`.
unsafe fn copy_rows(v: &CSiftVec, take: u64, w: u16, out: *mut u8) {
    let first = usize::from(w) * 64;
    let rows = first + 64 - take.leading_zeros() as usize;
    unsafe fn copy<S: Copy, D>(
        v: &CSiftVec,
        out: *mut u8,
        (first, rows, take): (usize, usize, u64),
        conv: impl FnMut(S) -> D,
    ) {
        let values: *const S = v.data_mut_ptr().cast();
        // SAFETY: the caller of `copy_rows` guarantees `rows` values on both sides.
        let (src, dst) = unsafe { (opt_slice(values, rows), opt_slice_mut(out.cast(), rows)) };
        scatter_masked_slice(src, dst, first, take, conv);
    }
    let rows = (first, rows, take);
    // SAFETY: the type tag of the vector names the type of its values.
    unsafe {
        match v.ty() {
            SVEC_STRVIEW => copy::<CSiftStrView, _>(v, out, rows, |x| x),
            SVEC_DICT32 => {
                let dict = &*v.dict_ptr().cast::<SiftGranuleDict>();
                copy::<u32, _>(v, out, rows, |code| make_strview(dict.value(code)));
            }
            SVEC_F64 => copy::<f64, _>(v, out, rows, |x| x),
            SVEC_I32 => copy::<i32, _>(v, out, rows, i64::from),
            SVEC_BOOL => copy::<u8, _>(v, out, rows, i64::from),
            SVEC_I64 => copy::<i64, _>(v, out, rows, |x| x),
            _ => {}
        }
    }
}
/// Describes the values and the validity bits of `out` as the vector that holds the result of `x`.
pub(super) fn publish_result(
    x: &CSiftAggPgExpr,
    res_vec_type: u32,
    sel: &CSiftBatchSel,
    all_valid: bool,
    out: &mut CSiftVxOut,
) -> Result<(), SiftError> {
    let native = x.res_native;
    let r#type = if native { res_vec_type } else { SVEC_DATUM };
    // SAFETY: `out.data` and `out.valid` are initialized for `sel.n_raw` lanes by the caller.
    out.vec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: out.data,
            valid: out.valid.as_mut_ptr(),
            sel: ptr::null_mut(),
            len: sel.n_raw,
            all_valid,
            dense: true,
            r#type,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: if native { 0 } else { x.restype },
            typlen: x.res_typlen,
            typbyval: x.res_typbyval,
        })?
    };
    Ok(())
}
/// Leaves the value of row `r` in `x`.
/// # Safety
/// `inputs` points to one live vector for each input of `x`, each with a value for row `r`.
pub unsafe fn eval_one(x: &mut CSiftAggPgExpr, inputs: *const *const CSiftVec, r: u16) -> Result<(), SiftError> {
    // SAFETY: passed on to the caller.
    unsafe { Evaluation::new(x, inputs, None, None, SVEC_DATUM) }.eval_and_store(r)
}
/// Leaves the values of the selected rows in `x`.
/// # Safety
/// `inputs` points to one live vector for each input of `x`, each with values for the selected rows.
pub unsafe fn evaluate(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    sel: &CSiftBatchSel,
) -> Result<(), SiftError> {
    let vec_type = derived_vector_type(x)?;
    // SAFETY: passed on to the caller.
    let mut run = unsafe { Evaluation::new(x, inputs, Some(sel), None, vec_type) };
    let (args, plan) = (run.coalesce_args(), &run.x.coal);
    let (active, simple) = (plan.active, plan.all_simple);
    run_pgexpr_eval(&mut run, active, simple, &args, &sel.mask, sel.n_raw)
}
/// Writes the values of the selected rows to `out`.
/// # Safety
/// As for `evaluate`, and the buffer of `out` has room for a result of every row of a batch.
pub unsafe fn derive(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    sel: &CSiftBatchSel,
    out: &mut CSiftVxOut,
) -> Result<(), SiftError> {
    let vec_type = derived_vector_type(x)?;
    // SAFETY: passed on to the caller.
    let mut run = unsafe { Evaluation::new(x, inputs, Some(sel), Some(out), vec_type) };
    let (args, plan) = (run.coalesce_args(), &run.x.coal);
    let (active, simple) = (plan.active, plan.all_simple);
    run_pgexpr_derive(&mut run, active, simple, &args, &sel.mask, sel.n_raw, sel.all_active)
}
/// Writes the value of row `r` to `out`, and clears `all_valid` when it is null.
/// # Safety
/// As for `eval_one`, and the buffer of `out` has room for a result of every row of a batch.
pub unsafe fn derive_row(
    x: &mut CSiftAggPgExpr,
    inputs: *const *const CSiftVec,
    r: u16,
    out: &mut CSiftVxOut,
    all_valid: &mut bool,
) -> Result<(), SiftError> {
    let vec_type = derived_vector_type(x)?;
    // SAFETY: passed on to the caller.
    let mut run = unsafe { Evaluation::new(x, inputs, None, Some(out), vec_type) };
    let (args, plan) = (run.coalesce_args(), &run.x.coal);
    let (active, simple) = (plan.active, plan.all_simple);
    run_derive_row(&mut run, active, simple, &args, r, all_valid)
}
