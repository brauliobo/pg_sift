use crate::guard;
use crate::hooks::{pg_fields, pg_list};
use crate::pg::NodeOpt;
use crate::plan::consts::SIFT_VEC_PAD;
use crate::plan::expr::compile::pgexpr_exec;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch::{
    RustPgQual, SIFT_AGG_BQ_RELID, bq_machine_eligible, bq_machine_runs, bq_plan_ok, bq_step, bq_text_slot,
    eval_null_test, pgqual_filter, pgqual_open, sq_text_clause,
};
use crate::plan::qual::batch_keys::{
    apply_bq_text_qual, bq_propagate_step_mask, finish_batch_sel, qual_narrow_i64_to_i32, sift_rs_qual_promote_op_ok,
    sift_rs_qual_promote_saop_ok,
};
use crate::plan::s1::ast;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::PgNode;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DICT32, SVEC_I32};
use sift_col_am::qual_pipeline::{QualPipeHost, run_bq_open};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_filter_eval;
use sift_pg_agg_abi::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec, CSiftVecParts};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[derive(Debug)]
pub struct RustBqText<'cx> {
    pub slot: c_int,
    pub clause_index: c_int,
    pub qual: PgRef<'cx, PgNode>,
}
#[derive(Debug)]
pub struct RustBqStep<'cx> {
    pub program: NodeOpt<'cx>,
    pub pg: Option<RustPgQual>,
    pub slot: c_int,
    pub step: PgRef<'cx, PgNode>,
}
#[derive(Debug)]
pub struct RustBq<'cx> {
    pub program: NodeOpt<'cx>,
    pub steps: Vec<RustBqStep<'cx>>,
    pub pg: Option<RustPgQual>,
    pub pgx: Option<RustPgQual>,
    pub texts: Vec<RustBqText<'cx>>,
    pub first_unsafe: c_int,
    pub end_unsafe: c_int,
    vexpr_ctx: NodeOpt<'cx>,
    pub input: Box<CSiftAggInput>,
    pub src: Vec<NonNull<CSiftVec>>,
    pub col: Vec<CSiftVec>,
    pub narrow: Vec<*mut i32>,
}
impl RustBq<'_> {
    fn input_ptr(&mut self) -> NonNull<CSiftAggInput> {
        NonNull::from(&mut *self.input)
    }
}
unsafe extern "C" fn drop_bq(p: *mut c_void) {
    // SAFETY: `p` was created via `Box::into_raw` in `bq_open`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RustBq<'_>>()) };
}
#[derive(Debug)]
pub struct S1QualPipeHost<'a> {
    pub cx: NodeOpt<'a>,
    pub bq: *mut RustBq<'a>,
    pub prepared: Option<PgRef<'a, CSiftAggPgExpr>>,
    pub index: NodeOpt<'a>,
    pub spec: *mut CSiftAggSpec,
    pub allow_ext_where: bool,
    pub root: NodeOpt<'a>,
    pub relid: u64,
    pub params: NodeOpt<'a>,
    pub split_in: NodeOpt<'a>,
    pub split_out: NodeOpt<'a>,
}
impl<'a> S1QualPipeHost<'a> {
    pub fn new(cx: NodeOpt<'a>) -> Self {
        Self {
            cx,
            bq: ptr::null_mut(),
            prepared: None,
            index: None,
            spec: ptr::null_mut(),
            allow_ext_where: false,
            root: None,
            relid: 0,
            params: None,
            split_in: None,
            split_out: None,
        }
    }
    fn context(&self) -> Result<PgRef<'a, PgNode>, SiftError> {
        self.cx.ok_or_else(|| SiftError::invalid("sift: null batch qual context"))
    }
}
impl QualPipeHost for S1QualPipeHost<'_> {
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = native_ast::null_test(nt as *const _);
        Ok(((f & 0xff) as u8, ((f >> 8) & 1) != 0, native_ast::null_arg(nt as *const _)))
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
        Ok(((p & 0xffff) as u16, ((p >> 16) & 0xffff) as i16, pg_fields::var_type(v as *const _) as u32))
    }
    fn bq_add_text(&self, clause: u64, clause_idx: i32) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is live for the duration of `run_bq_open`.
        let bq = unsafe { &mut *self.bq };
        let raw = crate::plan::s1::qual::context_zero(self.cx.as_ptr())?;
        // SAFETY: `context_zero` allocated the qual in the context of the filter.
        let qual = unsafe { PgRef::from_raw(raw) }.ok_or_else(|| SiftError::invariant("no text qual"))?;
        let sl = bq_text_slot(&mut bq.input, clause, Some(qual))?;
        if sl < 0 {
            let _ = crate::plan::host::pg::free(raw)?;
            return Ok(false);
        }
        bq.texts.push(RustBqText { slot: sl, clause_index: clause_idx, qual });
        Ok(true)
    }
    fn bq_add_step(&self, clause: u64) -> Result<(), SiftError> {
        let cx = self.context()?;
        // SAFETY: `self.bq` is live for the duration of `run_bq_open`.
        let bq = unsafe { &mut *self.bq };
        let ql = ast::single_item_list(clause)?;
        let input = bq.input_ptr().as_ptr().cast();
        let out = crate::plan::s1::qual::qual_context_zero(cx.as_ptr(), crate::pg::node_ptr(clause), input)?;
        // SAFETY: the list was just made in the context of the filter.
        let list: PgListRef<'_, PgNode> = unsafe { PgListRef::from_raw(crate::pg::u64_const(ql)) };
        let slot = out.1 as i64 as i32;
        let program = if bq_machine_eligible(clause)? {
            let words = crate::plan::s1::qual::compile_machine(cx.as_ptr(), ql, input.expose_provenance() as u64)?;
            // SAFETY: the program was just made in the context of the filter.
            unsafe { PgRef::from_raw(crate::pg::node_ptr(words)) }
        } else {
            None
        };
        let pg = if program.is_none() { Some(pgqual_open(cx, list, &mut bq.input, None)?) } else { None };
        let _ = ast::free_list(crate::pg::node_ptr(ql))?;
        if slot < 0 {
            return Err(SiftError::invalid("the scan decodes the column of a calendar step"));
        }
        // SAFETY: the step was just made in the context of the filter.
        let step = unsafe { PgRef::from_raw(crate::pg::node_ptr(out.0)) };
        let step = step.ok_or_else(|| SiftError::invariant("no calendar step"))?;
        bq.steps.push(RustBqStep { program, pg, slot, step });
        Ok(())
    }
    fn bq_machine_runs_one(&self, clause: u64) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is live during `run_bq_open`.
        bq_machine_runs(unsafe { &(*self.bq).input }, clause)
    }
    fn bq_machine_open_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is live during `run_bq_open`.
        let bq = unsafe { &mut *self.bq };
        let trial = crate::plan::host::pg::small_context(self.cx.as_ptr(), c"sift batch qual program".as_ptr().cast())?;
        let ql = pg_list(clauses)?;
        let input = bq.input_ptr().as_ptr().expose_provenance() as u64;
        let words = crate::plan::s1::qual::compile_machine(trial, ql, input)?;
        // SAFETY: the program lies in `trial`, which stays a child of the context of the filter.
        let program = unsafe { PgRef::from_raw(crate::pg::node_ptr(words)) };
        if program.is_some() {
            bq.program = program;
            Ok(true)
        } else {
            let _ = crate::plan::host::pg::delete_context(trial)?;
            Ok(false)
        }
    }
    fn bq_machine_probe_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is live during `run_bq_open`.
        let input = unsafe { (*self.bq).input_ptr() }.as_ptr().expose_provenance() as u64;
        let tr = crate::plan::host::pg::small_context(self.cx.as_ptr(), c"sift batch qual probe".as_ptr().cast())?;
        let ok = crate::plan::s1::qual::machine_eligible(tr, pg_list(clauses)?, input, 0)? != 0;
        let _ = crate::plan::host::pg::delete_context(tr)?;
        Ok(ok)
    }
    fn bq_finish_open(&self, pg: &[u64], needs_exec: &[u64]) -> Result<(), SiftError> {
        let cx = self.context()?;
        // SAFETY: `self.bq` is live during `run_bq_open`.
        let bq = unsafe { &mut *self.bq };
        let list = |clauses: &[u64]| -> Result<PgListRef<'_, PgNode>, SiftError> {
            let words = pg_list(clauses)?;
            // SAFETY: the list was just made in the current context.
            Ok(unsafe { PgListRef::from_raw(crate::pg::u64_const(words)) })
        };
        if !pg.is_empty() {
            bq.pg = Some(pgqual_open(cx, list(pg)?, &mut bq.input, None)?);
        }
        if !needs_exec.is_empty() {
            let prep =
                self.prepared.ok_or_else(|| SiftError::invalid("missing prepared batch quals needing executor"))?;
            bq.pgx = Some(pgqual_open(cx, list(needs_exec)?, &mut bq.input, Some(prep))?);
        }
        Ok(())
    }
    fn bq_index_lookup(&self, varattno: i16, opno: u32) -> Result<Option<(i16, u32, i32, bool)>, SiftError> {
        let hdr = crate::plan::s1::qual::index_key_columns(self.index.as_ptr())?;
        if hdr.0 == 0 {
            return Ok(None);
        }
        let nkeys = hdr.1 as usize;
        let amsa = hdr.2 != 0;
        let keys = unsafe { guard::opt_slice(crate::pg::u64_const::<i16>(hdr.0), nkeys) };
        for (i, &katt) in keys.iter().enumerate() {
            if katt == varattno {
                let p =
                    crate::plan::s1::qual::index_expression_operator(self.index.as_ptr(), u64::from(opno), i as i64)?;
                return Ok(Some(((i + 1) as i16, (p >> 32) as u32, (p & 0xffff) as i16 as i32, amsa)));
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
                    // SAFETY: the context is current and the list was just made in it.
                    let (cur_cx, ql) =
                        (McxtRef::from_raw(cur_cx.cast()), PgListRef::from_raw(crate::pg::u64_const(ql)));
                    if !crate::plan::qual::clause::bind_clause(
                        crate::plan::qual::clause::ParamSource::None { canon: None },
                        cur_cx,
                        ql,
                        spec,
                        &mut sc,
                    )? {
                        return Ok(false);
                    }
                    let cp = ast::copy_list(ext.r#where.cast())?;
                    ext.r#where = (ast::append(cp, crate::pg::node_ptr(iq))?).cast();
                    return Ok(true);
                }
            }
            let cp = ast::copy_list(spec.indexqual.cast())?;
            spec.indexqual = (ast::append(cp, crate::pg::node_ptr(iq))?).cast();
            Ok(true)
        }
    }
    fn split_check_clause(&self, clause: u64) -> Result<i32, SiftError> {
        // SAFETY: the clause is one of the quals that are being split.
        let is_txt = sq_text_clause(
            crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(clause))),
            self.relid,
        )?;
        if !is_txt {
            let ql = crate::pg::node_ptr(ast::single_item_list(clause)?);
            if crate::plan::s1::qual::split_machine_clause(
                self.cx.as_ptr(),
                ql,
                self.split_in.as_ptr(),
                self.params.as_ptr(),
                self.relid,
            )? != 0
            {
                return Ok(1);
            }
        }
        if is_txt {
            let batch = native_ast::copy(clause as *const _)?;
            let batch_p = crate::pg::node_ptr(batch);
            let _ = crate::plan::s1::qual::change_vars(batch_p, self.relid, SIFT_AGG_BQ_RELID)?;
            // SAFETY: `self.split_in` points to live `CSiftAggInput` during `run_split_quals`.
            if self.root.is_none() || bq_plan_ok(self.root, unsafe { &*self.split_in.as_ptr().cast() }, batch)? {
                let _ = crate::plan::s1::qual::append(self.split_out.as_ptr(), batch_p)?;
                return Ok(2);
            }
        }
        Ok(0)
    }
    fn split_add_text_and_compile(&self, machine: &[u64], _texts: &[u64]) -> Result<bool, SiftError> {
        let ml = crate::pg::node_ptr(pg_list(machine)?);
        Ok(crate::plan::s1::qual::compile_split_quals(
            self.cx.as_ptr(),
            ml,
            self.split_in.as_ptr(),
            u64_p(self.params.as_ptr()),
            self.relid,
            self.split_out.as_ptr(),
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
        Ok((native_ast::bool_kind(b as *const _), native_ast::bool_args(b as *const _)))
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
        eval_null_test(
            crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(nt))),
            None,
        )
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
    fn build_promoted_op(&self, op: u64, opno: u32, var: u64, att: i16, rhs: u64) -> Result<u64, SiftError> {
        Ok((crate::plan::s1::qual::type_base(
            crate::pg::node_ptr(op),
            u64::from(opno),
            crate::pg::node_ptr(var),
            crate::pg::node_ptr(rhs),
            i64::from(att),
        )?) as usize as u64)
    }
    fn build_promoted_saop(&self, sa: u64, var: u64, att: i16, rhs: u64) -> Result<u64, SiftError> {
        Ok((crate::plan::s1::qual::qual_type_base(
            crate::pg::node_ptr(sa),
            crate::pg::node_ptr(var),
            crate::pg::node_ptr(rhs),
            i64::from(att),
        )?) as usize as u64)
    }
}
fn vexpr_filter_call(
    ctx: NodeOpt<'_>,
    vx_ptr: NodeOpt<'_>,
    cols: &[CSiftVec],
    in_mask: &[u64; SIFT_VEC_WORDS],
    out_mask: &mut [u64; SIFT_VEC_WORDS],
    n_raw: u16,
) -> Result<u16, SiftError> {
    Ok(crate::plan::s1::qual::filter_batch(
        ctx,
        vx_ptr,
        cols.as_ptr() as *mut PgNode,
        in_mask.as_ptr() as *mut PgNode,
        out_mask.as_mut_ptr().cast(),
        u64::from(n_raw),
    )? as u16)
}
pub fn bq_open<'a>(
    cx: PgRef<'a, PgNode>,
    quals: u64,
    inp: &CSiftAggInput,
    column: impl Fn(
        &sift_pg_agg_exec::shared::plan::abi_unnest::CSiftAggInCol,
    ) -> Result<Option<NonNull<CSiftVec>>, SiftError>,
    prepared: Option<PgRef<'a, CSiftAggPgExpr>>,
    ordered: bool,
) -> Result<NonNull<RustBq<'a>>, SiftError> {
    let cx_p = cx.as_ptr();
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast()) };
    let bq_raw = Box::into_raw(Box::new(RustBq {
        program: None,
        steps: Vec::new(),
        pg: None,
        pgx: None,
        texts: Vec::new(),
        first_unsafe: 0,
        end_unsafe: 0,
        vexpr_ctx: None,
        input: Box::new(*inp),
        src: Vec::new(),
        col: Vec::new(),
        narrow: Vec::new(),
    }));
    crate::plan::host::pg::register_drop(cx_p, bq_raw.cast(), drop_bq)?;
    let host = S1QualPipeHost { bq: bq_raw, prepared, ..S1QualPipeHost::new(Some(cx)) };
    run_bq_open(&host, quals, ordered)?;
    // SAFETY: `bq_raw` was just allocated and the host no longer uses it.
    let bq = unsafe { &mut *bq_raw };
    let words = crate::plan::s1::qual::vexpr_ctx_new(cx_p)?;
    // SAFETY: the expression context was just made in the context of the filter.
    bq.vexpr_ctx = unsafe { PgRef::from_raw(words) };
    let ncols = bq.input.ncols as usize;
    bq.src.reserve(ncols);
    bq.col.resize(ncols, FromZeros::new_zeroed());
    bq.narrow.resize(ncols, ptr::null_mut());
    for i in 0..ncols {
        let Some(ci) = column(&bq.input.col[i])? else {
            return Err(SiftError::invalid("the scan decodes the columns of its batch quals"));
        };
        bq.src.push(ci);
        if bq.input.col[i].r#type == SVEC_I32 {
            let bytes = (SIFT_VEC_LEN * size_of::<i32>() + SIFT_VEC_PAD) as u64;
            bq.narrow[i] = crate::plan::host::pg::aligned(cx_p, bytes, 64, 0)?.cast();
        }
    }
    Ok(NonNull::from(bq))
}
pub fn bq_filter(bq: &mut RustBq<'_>, bs: &mut CSiftBatchSel) -> Result<(), SiftError> {
    if bs.n_active == 0 {
        return Ok(());
    }
    // SAFETY: `bq`'s vector pointers and narrow scratch buffers are live for this scan.
    unsafe {
        if bq.program.is_some() {
            let mut out = [0u64; SIFT_VEC_WORDS];
            let inp_ref = &*bq.input;
            for i in 0..bq.src.len() {
                let sv = bq.src[i].as_ref();
                let ctype = inp_ref.col[i].r#type;
                let cscale = inp_ref.col[i].scale;
                let mut parts = sv.parts();
                if sv.ty() != SVEC_DICT32 {
                    parts.r#type = ctype;
                }
                parts.scale = cscale;
                if ctype == SVEC_I32 && sv.ty() != SVEC_I32 {
                    let n = usize::from(bs.n_raw);
                    if n > 0 {
                        let (src_s, dst_s) = (
                            {
                                let ptr: *const i64 = sv.data_mut_ptr().cast();
                                crate::guard::opt_slice(ptr, n)
                            },
                            crate::guard::opt_slice_mut(bq.narrow[i], n),
                        );
                        qual_narrow_i64_to_i32(src_s, dst_s);
                    }
                    parts.data = bq.narrow[i].cast();
                }
                bq.col[i] = CSiftVec::from_parts(parts)?;
            }
            let left = vexpr_filter_call(bq.vexpr_ctx, bq.program, &bq.col, &bs.mask, &mut out, bs.n_raw)?;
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
            use sift_pg_agg_exec::views::{SelView, VecView};
            let selection = SelView::new(bs);
            let nw = selection.words();
            let input = VecView::with_len(bq.src[st.slot as usize].as_ref(), selection.n_raw());
            let active = crate::plan::host::exec::bridge::step_runs(
                &*st.step.as_ptr().cast(),
                input,
                selection,
                &mut heads.mask,
                &mut head_of,
            )?;
            heads.n_raw = bs.n_raw;
            finish_batch_sel(&mut heads, active);
            if let Some(pg) = &st.pg {
                pgqual_filter(pg, &mut heads, &bq.src)?;
                pass = heads.mask;
            } else {
                let sl = st.slot as usize;
                let ctype = bq.input.col[sl].r#type;
                bq.col[sl] = CSiftVec::from_parts(CSiftVecParts { r#type: ctype, ..bq.src[sl].as_ref().parts() })?;
                let _ = vexpr_filter_call(bq.vexpr_ctx, st.program, &bq.col, &heads.mask, &mut pass, bs.n_raw)?;
            }
            let n = usize::from(bs.n_raw);
            let left =
                if n == 0 { 0 } else { bq_propagate_step_mask(&mut bs.mask, bs.n_raw, &head_of[..n], &pass[..nw]) };
            finish_batch_sel(bs, left);
        }
        for t in &bq.texts {
            if bs.n_active == 0 {
                break;
            }
            apply_bq_text_qual(Some(t.qual), bq.src[t.slot as usize].as_ref(), bs);
        }
        for pg in bq.pg.iter().chain(&bq.pgx) {
            pgqual_filter(pg, bs, &bq.src)?;
        }
        Ok(())
    }
}
