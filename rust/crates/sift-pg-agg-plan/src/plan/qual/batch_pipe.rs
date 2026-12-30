use crate::guard;
use crate::hooks::{pg_fields, pg_list};
use crate::plan::consts::SIFT_VEC_PAD;
use crate::plan::expr::compile::pgexpr_exec;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::qual::batch::{
    RustPgQual, SIFT_AGG_BQ_RELID, bq_machine_eligible, bq_machine_runs, bq_plan_ok, bq_step,
    bq_text_slot, eval_null_test, pgqual_filter, pgqual_open, sq_text_clause,
};
use crate::plan::qual::batch_keys::{
    apply_bq_text_qual, bq_propagate_step_mask, finish_batch_sel, qual_narrow_i64_to_i32,
    sift_rs_qual_promote_op_ok, sift_rs_qual_promote_saop_ok,
};
use crate::plan::s1::ast;
use crate::plan::s1::host::{S1Io, handle};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::agg::{SVEC_DICT32, SVEC_I32};
use sift_col_am::qual_pipeline::{QualPipeHost, run_bq_open};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_filter_eval;
use sift_pg_agg_abi::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[derive(Debug)]
pub struct RustBqText {
    pub slot: c_int,
    pub clause_index: c_int,
    pub q_ptr: u64,
}
#[derive(Debug)]
pub struct RustBqStep {
    pub vx_ptr: u64,
    pub pg: *mut RustPgQual,
    pub slot: c_int,
    pub step_ptr: u64,
}
#[derive(Debug)]
pub struct RustBq {
    pub vx_ptr: u64,
    pub has_vx: bool,
    pub steps: Vec<RustBqStep>,
    pub pg: *mut RustPgQual,
    pub pgx: *mut RustPgQual,
    pub texts: Vec<RustBqText>,
    pub first_unsafe: c_int,
    pub end_unsafe: c_int,
    pub vexpr_ctx: u64,
    pub in_ptr: u64,
    pub src: Vec<*const CSiftVec>,
    pub col: Vec<CSiftVec>,
    pub narrow: Vec<*mut i32>,
}
unsafe extern "C" fn drop_bq(p: *mut c_void) {
    if !p.is_null() {
        let _ = unsafe { Box::from_raw(p.cast::<RustBq>()) };
    }
}
#[derive(Debug)]
pub struct S1QualPipeHost {
    pub cx: u64,
    pub bq: *mut RustBq,
    pub prepared: *mut CSiftAggPgExpr,
    pub index: u64,
    pub spec: *mut CSiftAggSpec,
    pub allow_ext_where: bool,
    pub root: u64,
    pub relid: u64,
    pub params: u64,
    pub split_in: u64,
    pub split_out: u64,
}
impl QualPipeHost for S1QualPipeHost {
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = native_ast::null_test(nt as *const _);
        Ok((
            (f & 0xff) as u8,
            ((f >> 8) & 1) != 0,
            native_ast::null_arg(nt as *const _),
        ))
    }
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64, u32), SiftError> {
        let p = native_ast::scalar_op(sa as *const _);
        Ok((
            (p & 0xffff_ffff) as u32,
            (p >> 32) != 0,
            native_ast::scalar_args(sa as *const _),
            native_ast::scalar_collation(sa as *const _) as u32,
        ))
    }
    fn var_info(&self, v: u64) -> Result<(u16, i16, u32), SiftError> {
        let p = pg_fields::var_info(v as *const _);
        Ok((
            (p & 0xffff) as u16,
            ((p >> 16) & 0xffff) as i16,
            pg_fields::var_type(v as *const _) as u32,
        ))
    }
    fn bq_add_text(&self, clause: u64, clause_idx: i32) -> Result<bool, SiftError> {
        let bq = unsafe { &mut *self.bq };
        let tq_ptr =
            crate::plan::s1::qual::context_zero(self.cx as usize as *mut sift_abi::PgNode)?;
        let sl = bq_text_slot(bq.in_ptr as usize as *mut sift_abi::PgNode, clause, tq_ptr)?;
        if sl < 0 {
            let _ = crate::plan::host::pg::free(tq_ptr)?;
            return Ok(false);
        }
        bq.texts.push(RustBqText {
            slot: sl,
            clause_index: clause_idx,
            q_ptr: (tq_ptr) as usize as u64,
        });
        Ok(true)
    }
    fn bq_add_step(&self, clause: u64) -> Result<(), SiftError> {
        let bq = unsafe { &mut *self.bq };
        let ql = ast::single_item_list(clause)?;
        let out = crate::plan::s1::qual::qual_context_zero(
            self.cx as usize as *mut sift_abi::PgNode,
            clause as usize as *mut sift_abi::PgNode,
            bq.in_ptr as usize as *mut sift_abi::PgNode,
        )?;
        let step_ptr = out.0;
        let slot = out.1 as i64 as i32;
        let vx_ptr = if bq_machine_eligible(clause)? {
            crate::plan::s1::qual::compile_machine(
                self.cx as usize as *mut sift_abi::PgNode,
                ql,
                bq.in_ptr,
            )?
        } else {
            0
        };
        let pg = if vx_ptr == 0 {
            pgqual_open(self.cx, ql, bq.in_ptr, ptr::null_mut())?
        } else {
            ptr::null_mut()
        };
        let _ = ast::free_list(ql as usize as *mut sift_abi::PgNode)?;
        if slot < 0 {
            return Err(SiftError::invalid(
                "the scan decodes the column of a calendar step",
            ));
        }
        bq.steps.push(RustBqStep {
            vx_ptr,
            pg,
            slot,
            step_ptr,
        });
        Ok(())
    }
    fn bq_machine_runs_one(&self, clause: u64) -> Result<bool, SiftError> {
        bq_machine_runs(unsafe { (*self.bq).in_ptr }, clause)
    }
    fn bq_machine_open_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        let bq = unsafe { &mut *self.bq };
        let trial = crate::plan::host::pg::small_context(
            self.cx as usize as *mut sift_abi::PgNode,
            c"sift batch qual program".as_ptr().cast_mut().cast(),
        )?;
        let ql = pg_list(clauses)?;
        let vx = crate::plan::s1::qual::compile_machine(trial, ql, bq.in_ptr)?;
        if vx != 0 {
            bq.vx_ptr = vx;
            bq.has_vx = true;
            Ok(true)
        } else {
            let _ = crate::plan::host::pg::delete_context(trial as usize as *mut sift_abi::PgNode)?;
            Ok(false)
        }
    }
    fn bq_machine_probe_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        let in_ptr = unsafe { (*self.bq).in_ptr };
        let tr = crate::plan::host::pg::small_context(
            self.cx as usize as *mut sift_abi::PgNode,
            c"sift batch qual probe".as_ptr().cast_mut().cast(),
        )?;
        let ok = crate::plan::s1::qual::machine_eligible(tr, pg_list(clauses)?, in_ptr, 0)? != 0;
        let _ = crate::plan::host::pg::delete_context(tr as usize as *mut sift_abi::PgNode)?;
        Ok(ok)
    }
    fn bq_finish_open(&self, pg: &[u64], needs_exec: &[u64]) -> Result<(), SiftError> {
        let bq = unsafe { &mut *self.bq };
        if !pg.is_empty() {
            bq.pg = pgqual_open(self.cx, pg_list(pg)?, bq.in_ptr, ptr::null_mut())?;
        }
        if !needs_exec.is_empty() {
            if self.prepared.is_null() {
                return Err(SiftError::invalid(
                    "missing prepared batch quals needing executor",
                ));
            }
            bq.pgx = pgqual_open(self.cx, pg_list(needs_exec)?, bq.in_ptr, self.prepared)?;
        }
        Ok(())
    }
    fn bq_index_lookup(
        &self,
        varattno: i16,
        opno: u32,
    ) -> Result<Option<(i16, u32, i32, bool)>, SiftError> {
        let hdr =
            crate::plan::s1::qual::index_key_columns(self.index as usize as *mut sift_abi::PgNode)?;
        if hdr.0 == 0 {
            return Ok(None);
        }
        let nkeys = hdr.1 as usize;
        let amsa = hdr.2 != 0;
        let keys = unsafe { guard::opt_slice(hdr.0 as usize as *const i16, nkeys) };
        for (i, &katt) in keys.iter().enumerate() {
            if katt == varattno {
                let p = crate::plan::s1::qual::index_expression_operator(
                    self.index as usize as *mut sift_abi::PgNode,
                    u64::from(opno),
                    i as i64,
                )?;
                return Ok(Some((
                    (i + 1) as i16,
                    (p >> 32) as u32,
                    (p & 0xffff) as i16 as i32,
                    amsa,
                )));
            }
        }
        Ok(None)
    }
    fn try_spec_install_iq(&self, iq: u64) -> Result<bool, SiftError> {
        unsafe {
            let spec = &mut *self.spec;
            if !spec.ext.is_null() {
                let ext = &mut *spec.ext;
                if ext.unnest {
                    if !self.allow_ext_where {
                        return Ok(false);
                    }
                    let ql = ast::single_item_list(iq)?;
                    let mut sc: core_filter_eval::CSiftClause = FromZeros::new_zeroed();
                    let cur_cx = crate::plan::s1::exec::executor::current_context();
                    let mut fio = S1Io::handles([
                        handle(cur_cx),
                        ptr::null(),
                        handle(self.spec),
                        handle((&raw mut sc)),
                    ])
                    .word(1, ql);
                    crate::plan::qual::clause::bind_clause(
                        crate::plan::qual::clause::ParamSource::None,
                        &mut fio,
                    )?;
                    if fio.out[0] == 0 {
                        return Ok(false);
                    }
                    let cp = ast::copy_list(ext.r#where.cast())?;
                    ext.r#where = (ast::append(cp, iq as usize as *mut sift_abi::PgNode)?).cast();
                    return Ok(true);
                }
            }
            let cp = ast::copy_list(spec.indexqual.cast())?;
            spec.indexqual = (ast::append(cp, iq as usize as *mut sift_abi::PgNode)?).cast();
            Ok(true)
        }
    }
    fn split_check_clause(&self, clause: u64) -> Result<i32, SiftError> {
        let is_txt = sq_text_clause(clause as usize as *mut sift_abi::PgNode, self.relid)?;
        if !is_txt {
            let ql = ast::single_item_list(clause)? as usize as *mut sift_abi::PgNode;
            if crate::plan::s1::qual::split_machine_clause(
                self.cx as usize as *mut sift_abi::PgNode,
                ql,
                self.split_in as usize as *mut sift_abi::PgNode,
                self.params as usize as *mut sift_abi::PgNode,
                self.relid,
            )? != 0
            {
                return Ok(1);
            }
        }
        if is_txt {
            let batch = native_ast::copy(clause as *const _)?;
            let _ = crate::plan::s1::qual::change_vars(
                batch as usize as *mut sift_abi::PgNode,
                self.relid,
                SIFT_AGG_BQ_RELID,
            )?;
            if self.root == 0 || bq_plan_ok(self.root, self.split_in, batch)? {
                let _ = crate::plan::s1::qual::append(
                    self.split_out as usize as *mut sift_abi::PgNode,
                    batch as usize as *mut sift_abi::PgNode,
                )?;
                return Ok(2);
            }
        }
        Ok(0)
    }
    fn split_add_text_and_compile(
        &self,
        machine: &[u64],
        _texts: &[u64],
    ) -> Result<bool, SiftError> {
        let ml = pg_list(machine)? as usize as *mut sift_abi::PgNode;
        Ok(crate::plan::s1::qual::compile_split_quals(
            self.cx as usize as *mut sift_abi::PgNode,
            ml,
            self.split_in as usize as *mut sift_abi::PgNode,
            self.params,
            self.relid,
            self.split_out as usize as *mut sift_abi::PgNode,
        )? != 0)
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_fields::length(l as *const _) as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(l as *const _, i as i64))
    }
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(n as *const _))
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::strip(n as *const _))
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(native_ast::expr_type(e as *const _)? as u32)
    }
    fn base_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(native_ast::base_type(u32::from(t))? as u32)
    }
    fn elem_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(native_ast::element_type(u32::from(t))? as u32)
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((
            native_ast::bool_kind(b as *const _),
            native_ast::bool_args(b as *const _),
        ))
    }
    fn param_kind(&self, p: u64) -> Result<u8, SiftError> {
        Ok((native_ast::param(p as *const _) & 0xff) as u8)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_fields::operator(op as *const _) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
            pg_fields::op_collation(op as *const _) as u32,
        ))
    }
    fn commutator(&self, opno: u32) -> Result<u32, SiftError> {
        Ok(native_ast::commutator(u32::from(opno))? as u32)
    }
    fn text_bytes_eq(&self, coll: u32) -> Result<bool, SiftError> {
        native_ast::byte_equal(u32::from(coll)).map(|value| value != 0)
    }
    fn agg_class(&self, t: u32) -> Result<i32, SiftError> {
        Ok(native_ast::type_class(u32::from(t))? as i32)
    }
    fn bq_has_exec(&self, clause: u64) -> Result<bool, SiftError> {
        pgexpr_exec(clause)
    }
    fn bq_is_step(&self, clause: u64) -> Result<bool, SiftError> {
        Ok(bq_step(clause)? > 0)
    }
    fn bq_machine_eligible(&self, clause: u64) -> Result<bool, SiftError> {
        bq_machine_eligible(clause)
    }
    fn eval_const_nulltest(&self, nt: u64) -> Result<Option<bool>, SiftError> {
        eval_null_test(nt, 0)
    }
    fn promote_op_ok(&self, strat: i32, ct: u32, cls: i32, teq: bool) -> bool {
        sift_rs_qual_promote_op_ok(strat, ct, cls as u32, teq)
    }
    fn promote_saop_ok(
        &self,
        use_or: bool,
        amsearcharray: bool,
        ct: u32,
        et: u32,
        cls: i32,
        strat: i32,
        teq: bool,
    ) -> bool {
        sift_rs_qual_promote_saop_ok(use_or, amsearcharray, ct, et, cls as u32, strat, teq)
    }
    fn build_promoted_op(
        &self,
        op: u64,
        opno: u32,
        var: u64,
        att: i16,
        rhs: u64,
    ) -> Result<u64, SiftError> {
        Ok((crate::plan::s1::qual::type_base(
            op as usize as *mut sift_abi::PgNode,
            u64::from(opno),
            var as usize as *mut sift_abi::PgNode,
            rhs as usize as *mut sift_abi::PgNode,
            i64::from(att),
        )?) as usize as u64)
    }
    fn build_promoted_saop(&self, sa: u64, var: u64, att: i16, rhs: u64) -> Result<u64, SiftError> {
        Ok((crate::plan::s1::qual::qual_type_base(
            sa as usize as *mut sift_abi::PgNode,
            var as usize as *mut sift_abi::PgNode,
            rhs as usize as *mut sift_abi::PgNode,
            i64::from(att),
        )?) as usize as u64)
    }
}
fn vexpr_filter_call(
    ctx: u64,
    vx_ptr: u64,
    cols: &[CSiftVec],
    in_mask: &[u64; SIFT_VEC_WORDS],
    out_mask: &mut [u64; SIFT_VEC_WORDS],
    n_raw: u16,
) -> Result<u16, SiftError> {
    Ok(crate::plan::s1::qual::filter_batch(
        ctx as usize as *mut sift_abi::PgNode,
        vx_ptr as usize as *mut sift_abi::PgNode,
        cols.as_ptr().cast_mut().cast(),
        in_mask.as_ptr().cast_mut().cast(),
        out_mask.as_mut_ptr().cast(),
        u64::from(n_raw),
    )? as u16)
}
pub fn bq_open(
    cx: *mut sift_abi::PgNode,
    quals: u64,
    in_ptr: *mut sift_abi::PgNode,
    col_fn: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    prepared: *mut CSiftAggPgExpr,
    ordered: bool,
) -> Result<*mut RustBq, SiftError> {
    unsafe {
        let old = crate::plan::host::pg::switch(cx);
        let in_copy = crate::plan::host::pg::context_alloc(cx, size_of::<CSiftAggInput>() as u64)?;
        *in_copy.cast::<CSiftAggInput>() = *in_ptr.cast::<CSiftAggInput>();
        let bq_raw = Box::into_raw(Box::new(RustBq {
            vx_ptr: 0,
            has_vx: false,
            steps: Vec::new(),
            pg: ptr::null_mut(),
            pgx: ptr::null_mut(),
            texts: Vec::new(),
            first_unsafe: 0,
            end_unsafe: 0,
            vexpr_ctx: 0,
            in_ptr: (in_copy) as usize as u64,
            src: Vec::new(),
            col: Vec::new(),
            narrow: Vec::new(),
        }));
        let host = S1QualPipeHost {
            cx: (cx) as usize as u64,
            bq: bq_raw,
            prepared,
            index: 0,
            spec: ptr::null_mut(),
            allow_ext_where: false,
            root: 0,
            relid: 0,
            params: 0,
            split_in: 0,
            split_out: 0,
        };
        run_bq_open(&host, quals, ordered)?;
        let bq = &mut *bq_raw;
        bq.vexpr_ctx = (crate::plan::s1::qual::vexpr_ctx_new(cx)?) as usize as u64;
        let inp_ref = &*in_copy.cast::<CSiftAggInput>();
        let ncols = inp_ref.ncols as usize;
        bq.src.resize(ncols, ptr::null());
        bq.col.resize(ncols, FromZeros::new_zeroed());
        bq.narrow.resize(ncols, ptr::null_mut());
        for i in 0..ncols {
            let ci = crate::plan::s1::qual::pipe_column(in_copy, i as u64, col_fn, arg)?;
            if ci.is_null() {
                let _ = crate::plan::host::pg::switch(old);
                return Err(SiftError::invalid(
                    "the scan decodes the columns of its batch quals",
                ));
            }
            bq.src[i] = ci.cast();
            if inp_ref.col[i].r#type == SVEC_I32 {
                let bytes = (SIFT_VEC_LEN * size_of::<i32>() + SIFT_VEC_PAD) as u64;
                bq.narrow[i] = crate::plan::host::pg::aligned(cx, bytes, 64, 0)?.cast();
            }
        }
        crate::plan::qual::batch::register_owned_drop(
            cx,
            old,
            bq_raw.cast(),
            (drop_bq as *const ()).cast_mut().cast(),
        )?;
        Ok(bq_raw)
    }
}
pub fn bq_filter(bq_ptr: *mut RustBq, bs_ptr: *mut CSiftBatchSel) -> Result<(), SiftError> {
    unsafe {
        let (bq, bs) = (&mut *bq_ptr, &mut *bs_ptr);
        if bs.n_active == 0 {
            return Ok(());
        }
        if bq.has_vx {
            let mut out = [0u64; SIFT_VEC_WORDS];
            let inp_ref = &*(bq.in_ptr as usize as *const CSiftAggInput);
            for i in 0..bq.src.len() {
                let sv = &*bq.src[i];
                let ctype = inp_ref.col[i].r#type;
                let cscale = inp_ref.col[i].scale;
                bq.col[i] = *sv;
                if sv.r#type != SVEC_DICT32 {
                    bq.col[i].r#type = ctype;
                }
                bq.col[i].scale = cscale;
                if ctype == SVEC_I32 && sv.r#type != SVEC_I32 {
                    let n = usize::from(bs.n_raw);
                    if n > 0 {
                        let (src_s, dst_s) = (
                            {
                                let ptr: *const i64 = sv.data.cast();
                                crate::guard::opt_slice(ptr, n)
                            },
                            crate::guard::opt_slice_mut(bq.narrow[i], n),
                        );
                        qual_narrow_i64_to_i32(src_s, dst_s);
                    }
                    bq.col[i].data = bq.narrow[i].cast();
                }
            }
            let left = vexpr_filter_call(
                bq.vexpr_ctx,
                bq.vx_ptr,
                &bq.col,
                &bs.mask,
                &mut out,
                bs.n_raw,
            )?;
            let words = usize::from(bs.n_raw).div_ceil(64);
            bs.mask[..words].copy_from_slice(&out[..words]);
            finish_batch_sel(bs, left);
        }
        for st in &bq.steps {
            if bs.n_active == 0 {
                break;
            }
            let mut heads: CSiftBatchSel = FromZeros::new_zeroed();
            let mut head_of = [0u16; SIFT_VEC_LEN];
            let mut pass = [0u64; SIFT_VEC_WORDS];
            let _ = crate::plan::s1::exec::executor::step_runs(
                st.step_ptr as usize as *mut sift_abi::PgNode,
                bq.src[st.slot as usize].cast_mut().cast(),
                (bs as *const CSiftBatchSel).cast_mut().cast(),
                (&raw mut heads.mask).cast(),
                head_of.as_mut_ptr().cast(),
            )?;
            heads.n_raw = bs.n_raw;
            let nw = usize::from(bs.n_raw).div_ceil(64);
            heads.n_active = heads.mask[..nw].iter().map(|w| w.count_ones() as u16).sum();
            heads.all_active = heads.n_active == heads.n_raw;
            if !st.pg.is_null() {
                pgqual_filter(st.pg, &mut heads, bq.src.as_ptr())?;
                pass = heads.mask;
            } else {
                let sl = st.slot as usize;
                let ctype = { (*(bq.in_ptr as usize as *const CSiftAggInput)).col[sl].r#type };
                bq.col[sl] = *bq.src[sl];
                bq.col[sl].r#type = ctype;
                let _ = vexpr_filter_call(
                    bq.vexpr_ctx,
                    st.vx_ptr,
                    &bq.col,
                    &heads.mask,
                    &mut pass,
                    bs.n_raw,
                )?;
            }
            let n = usize::from(bs.n_raw);
            let left = if n == 0 {
                0
            } else {
                bq_propagate_step_mask(&mut bs.mask, bs.n_raw, &head_of[..n], &pass[..nw])
            };
            finish_batch_sel(bs, left);
        }
        for t in &bq.texts {
            if bs.n_active == 0 {
                break;
            }
            apply_bq_text_qual(
                t.q_ptr as usize as *const sift_abi::PgNode,
                &*bq.src[t.slot as usize],
                bs,
            );
        }
        if !bq.pg.is_null() {
            pgqual_filter(bq.pg, bs, bq.src.as_ptr())?;
        }
        if !bq.pgx.is_null() {
            pgqual_filter(bq.pgx, bs, bq.src.as_ptr())?;
        }
        Ok(())
    }
}
