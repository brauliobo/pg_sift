use crate::abi::consts::{SIFT_AGG_JF8_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JPRES_VATT};
use crate::hooks::{pg_children_iter, pg_fields, pg_list};
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_node};
use crate::pg::{planner_list, u64_const};
use crate::plan::abi::unnest::CSiftAggInCol;
pub use crate::plan::consts::SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID;
use crate::plan::consts::SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM;
use crate::plan::consts::{
    IS_NULL_TEST, OR_EXPR, PARAM_EXTERN_WORD as PARAM_EXTERN, SIFT_AGG_JVIRT_VATT, TAG_BOOLEXPR, TAG_CONST,
    TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR,
};
use crate::plan::expr::analyze::{expr_collect_vars, expr_plan_ok};
use crate::plan::expr::compile::{pgexpr_exec, pgexpr_renumber};
use crate::plan::expr::eval::evaluate;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::host::join::ext::source_next;
use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch_keys::{
    apply_pgqual_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, finish_batch_sel, qual_eval_null_test,
    qual_like_exact_bytes, qual_private_strategy, source_take_rows_mask,
};
use crate::plan::qual::batch_pipe::{RustBq, S1QualPipeHost, bq_filter, bq_open};
use crate::plan::qual::jsonb::eval;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::S1Io;

use core::{
    ffi::{c_int, c_void},
    ptr,
};
use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT, SIFT_VEC_WORDS, SVEC_BOOL,
    SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{PgList, PgNode};
use sift_col_am::qual_pipeline::{run_plan_optional, run_specialize_optional, run_split_quals};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::Node;
const SIFT_BQ_VX: i32 = 1;
struct RustQualSource<'cx> {
    bq: *mut RustBq<'cx>,
    inp: CSiftAggInput,
    held: [CSiftVec; MAX_COLS],
    sel: CSiftBatchSel,
    mask: [u64; SIFT_VEC_WORDS],
}
unsafe extern "C" fn drop_qual_source(p: *mut c_void) {
    // SAFETY: `p` was created via `Box::into_raw` in `source_over_quals`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RustQualSource<'_>>()) };
}
#[inline]
fn agg_class_of(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}
#[inline]
fn result_vec_type_of(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID | DATEOID => SVEC_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => SVEC_I64,
        FLOAT4OID | FLOAT8OID => SVEC_F64,
        BOOLOID => SVEC_BOOL,
        TEXTOID | VARCHAROID => SVEC_STRVIEW,
        _ => SVEC_DATUM,
    }
}
#[derive(Debug)]
pub struct RustPgQual<'pg> {
    x: PgRef<'pg, CSiftAggPgExpr>,
    slots: Vec<usize>,
    input_width: usize,
}
fn add_input_col(inp: &mut CSiftAggInput, att: i16, typid: u32, vec_ty: u32, scale: i16) -> c_int {
    let idx = inp.ncols as usize;
    inp.col[idx] = CSiftAggInCol { attno: att, typid, r#type: vec_ty, scale, ..CSiftAggInCol::default() };
    inp.ncols += 1;
    idx as c_int
}
fn pgqual_add_col(inp: &mut CSiftAggInput, var: PgRef<'_, sys::Var>) -> Result<c_int, SiftError> {
    let varattno = var.varattno() as i16;
    let vartype = u32::from(var.vartype());
    let vatt = i32::from(varattno);
    if vatt >= SIFT_AGG_JVIRT_VATT {
        if let Some(k) = find_input_col(inp, varattno) {
            return Ok(k);
        }
        if (inp.ncols as usize) >= inp.col.len() {
            return Ok(-1);
        }
        return Ok(add_input_col(inp, varattno, vartype, result_vec_type_of(vartype), 0));
    }
    let ks =
        if inp.is_table || inp.nkeys <= 0 { &[][..] } else { &inp.keys[..(inp.nkeys as usize).min(inp.keys.len())] };
    let pos = bq_input_pos(inp.is_table, inp.nkeys, ks, varattno);
    if pos < 0 {
        return Ok(-1);
    }
    let att = (pos + 1) as i16;
    if let Some(k) = find_input_col(inp, att) {
        return Ok(k);
    }
    if (inp.ncols as usize) >= inp.col.len() {
        return Ok(-1);
    }
    let cls0 = agg_class_of(vartype);
    let datum = vartype == NUMERICOID || cls0 == SAGG_C_NONE;
    let cls = if datum { SAGG_C_DATUM } else { cls0 };
    if crate::plan::s1::qual::store_ops_for_oid(
        unsafe { PgRef::from_raw((inp as *mut CSiftAggInput).cast()) },
        u64::from(vartype),
        u64::from(cls),
        i64::from(att),
    )? == 0
    {
        return Ok(-1);
    }
    let (vty, sc) = if datum { (SVEC_DATUM, SIFT_AGG_SCALE_DATUM) } else { (result_vec_type_of(vartype), 0) };
    Ok(add_input_col(inp, att, vartype, vty, sc))
}
fn pgqual_open_expr<'pg>(
    cx: PgRef<'pg, PgNode>,
    ps: NodeOpt<'_>,
    e: PgRef<'_, PgNode>,
    vars: PgListRef<'_, sys::Var>,
) -> Result<PgRef<'pg, CSiftAggPgExpr>, SiftError> {
    let mut pin = vec![CSiftAggPgIn { typid: 0, scale: 0 }; vars.len().max(1)];
    for (slot, v) in pin.iter_mut().zip(vars.iter().flatten()) {
        let vt = u32::from(v.vartype());
        let sc = if vt == NUMERICOID {
            crate::plan::s1::qual::type_scale(u64::from(vt), v.vartypmod() as u32 as u64)? as i32
        } else {
            0
        };
        *slot = CSiftAggPgIn { typid: vt, scale: sc };
    }
    let renum = pgexpr_renumber(Some(e), SIFT_AGG_BQ_RELID, 0, vars)?;
    crate::plan::expr::compile::pgexpr_open(cx, ps, unsafe { PgRef::from_raw(node_ptr(renum)) }, &pin[..vars.len()])
}
fn pgqual_conj<'a>(quals: PgListRef<'a, PgNode>) -> Result<(PgRef<'a, PgNode>, PgListRef<'a, sys::Var>), SiftError> {
    let cp = ast::copy_list(quals.as_ptr().cast())?.cast::<PgList>();
    let e = native_ast::explicit(cp.cast_const())?;
    let (vars, ok) = expr_collect_vars(e, SIFT_AGG_BQ_RELID as u32, 0)?;
    if !ok {
        return Err(SiftError::invalid("the batch quals of the aggregate scan read too many columns"));
    }
    // SAFETY: `explicit` just made the conjunction and `expr_collect_vars` the list of its `Var` nodes.
    let (expr, vars) = unsafe { (PgRef::from_raw(node_ptr(e)), PgListRef::from_raw(u64_const(vars))) };
    Ok((expr.ok_or_else(|| SiftError::invariant("no batch qual conjunction"))?, vars))
}
pub fn pgqual_open<'pg>(
    cx: PgRef<'pg, PgNode>,
    quals: PgListRef<'_, PgNode>,
    inp: &mut CSiftAggInput,
    prepared: Option<PgRef<'pg, CSiftAggPgExpr>>,
) -> Result<RustPgQual<'pg>, SiftError> {
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast()) };
    let (e, vars) = pgqual_conj(quals)?;
    let mut slots = Vec::with_capacity(vars.len());
    for v in vars.iter().flatten() {
        let sl = pgqual_add_col(inp, v)?;
        if sl < 0 {
            return Err(SiftError::invalid("the scan decodes the columns of its batch quals"));
        }
        slots.push(sl as usize);
    }
    let x = match prepared {
        Some(p) => p,
        None => pgqual_open_expr(cx, None, e, vars)?,
    };
    let input_width = slots.iter().max().map_or(0, |slot| slot + 1);
    Ok(RustPgQual { x, slots, input_width })
}
pub fn pgqual_filter(q: &RustPgQual<'_>, bs: &mut CSiftBatchSel, src: &[PgRef<'_, CSiftVec>]) -> Result<(), SiftError> {
    if bs.n_active == 0 {
        return Ok(());
    }
    let columns = &src[..q.input_width];
    let mut inputs;
    let inputs = if let Some(&first) = columns.first() {
        inputs = [first; MAX_COLS];
        for (i, &slot) in q.slots.iter().enumerate() {
            inputs[i] = columns[slot];
        }
        &inputs[..q.slots.len()]
    } else {
        &[]
    };
    // SAFETY: `q.x` is owned by `q` and `inputs` covers `q.x.nin` live vectors.
    let expr = unsafe {
        let expr = &mut *q.x.as_ptr();
        evaluate(expr, inputs, bs)?;
        expr
    };
    apply_pgqual_bool_mask(bs, &expr.isnull, &expr.vals);
    Ok(())
}
pub fn pgqual_plan_ok(root: NodeOpt<'_>, inp: &CSiftAggInput, clause: u64) -> Result<bool, SiftError> {
    if (native_ast::expr_type(clause as *const _)? as u32) != BOOLOID {
        return Ok(false);
    }
    if !expr_plan_ok(u64_p(root.as_ptr()), clause, true)? {
        return Ok(false);
    }
    let (vars, vok) = expr_collect_vars(clause, SIFT_AGG_BQ_RELID as u32, 0)?;
    if !vok {
        return Ok(false);
    }
    let mut sc = *inp;
    // SAFETY: `expr_collect_vars` just made the list of `Var` nodes.
    let vars: PgListRef<'_, sys::Var> = unsafe { PgListRef::from_raw(u64_const(vars)) };
    for v in vars.iter().flatten() {
        if pgqual_add_col(&mut sc, v)? < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn tree_reads_numeric(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_fields::tag(planner_node(&node_ptr(n))) == TAG_VAR
            && (pg_fields::var_type(planner_node(&node_ptr(n))) as u32) == NUMERICOID
            && (native_ast::typmod(n as *const _)? as i32) >= 0
        {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}
fn tree_reads_raising(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_fields::tag(planner_node(&node_ptr(n))) == TAG_VAR {
            let att = ((pg_fields::var_info(planner_node(&node_ptr(n))) >> 16) & 0xffff) as i16;
            if vatt_raises(i32::from(att)) {
                return Ok(true);
            }
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}
pub fn bq_machine_runs(inp: &CSiftAggInput, clause: u64) -> Result<bool, SiftError> {
    if !bq_machine_eligible(clause)? {
        return Ok(false);
    }
    let ql = ast::single_item_list(clause)?;
    Ok(crate::plan::s1::qual::machine_eligible(None, ql, u64_p(inp as *const CSiftAggInput), 0)? != 0)
}
pub fn bq_step(clause: u64) -> Result<i64, SiftError> {
    if pgexpr_exec(clause)? {
        return Ok(0);
    }
    crate::plan::s1::qual::qual_text_qual_of(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(clause))))
}
pub fn bq_plan_ok(root: NodeOpt<'_>, inp: &CSiftAggInput, clause: u64) -> Result<bool, SiftError> {
    let mut sc = *inp;
    let has_t = bq_text_slot(&mut sc, clause, None)? >= 0;
    Ok(has_t || bq_machine_runs(inp, clause)? || pgqual_plan_ok(root, inp, clause)?)
}
pub fn bq_clause_stage_impl(inp: &CSiftAggInput, clause: u64) -> Result<c_int, SiftError> {
    let mut sc = *inp;
    let has_t = bq_text_slot(&mut sc, clause, None)? >= 0;
    let step_pos = !has_t && bq_step(clause)? > 0;
    let has_pgx = !has_t && !step_pos && pgexpr_exec(clause)?;
    let mach = !has_t && !step_pos && !has_pgx && bq_machine_runs(inp, clause)?;
    Ok(bq_clause_stage(has_t, step_pos, has_pgx, mach))
}
fn null_test_arg<'a>(n: NodeOpt<'a>) -> Result<Option<(u64, NodeOpt<'a>)>, SiftError> {
    if n.is_none() || pg_fields::tag(planner_node(&n.as_ptr().cast())) != TAG_NULLTEST {
        return Ok(None);
    }
    let nf = native_ast::null_test(n.as_ptr());
    if ((nf >> 8) & 1) != 0 {
        return Ok(None);
    }
    let arg = pg_fields::strip(planner_node(&node_ptr(native_ast::null_arg(n.as_ptr())))).as_ptr();
    // SAFETY: the argument is a part of the node.
    Ok(Some((nf & 0xff, unsafe { PgRef::from_raw(arg) })))
}
pub fn eval_null_test(guard: NodeOpt<'_>, params: NodeOpt<'_>) -> Result<Option<bool>, SiftError> {
    let Some((tt, arg)) = null_test_arg(guard)? else {
        return Ok(None);
    };
    let arg = arg.as_ptr().cast_const();
    let tag = pg_fields::tag(planner_node(&arg.cast_mut().cast()));
    if tag == TAG_CONST {
        let isnull = (pg_fields::const_info(planner_node(&arg.cast_mut().cast())) >> 32) != 0;
        return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, isnull)));
    }
    if tag == TAG_PARAM && (native_ast::param(arg) & 0xff) == PARAM_EXTERN {
        let res = ast::param_or_const_value(u64_p(arg), 0, u64_p(params.as_ptr()), 0)?;
        if res.0 == 1 {
            return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, res.2 != 0)));
        }
    }
    Ok(None)
}
pub fn sq_text_clause(clause: NodeOpt<'_>, relid: u64) -> Result<bool, SiftError> {
    let vars = ast::var_clause(clause.as_ptr().cast(), 0)?.cast::<PgList>();
    if vars.is_null()
        || (native_ast::volatile(clause.as_ptr().cast_const())? != 0)
        || crate::plan::s1::qual::node_has_param(clause)? != 0
    {
        return Ok(false);
    }
    for i in 0..(planner_list(&vars.cast()).len() as i64) {
        let v = opt_abi(planner_list(&vars.cast()).get((i) as usize)).as_ptr().cast_const();
        let vp = pg_fields::var_info(planner_node(&v.cast_mut().cast()));
        let vno = vp & 0xffff;
        let vls = (vp >> 32) & 0xffff;
        let vt = pg_fields::var_type(planner_node(&v.cast_mut().cast())) as u32;
        if vno != relid || vls != 0 || (vt != TEXTOID && vt != VARCHAROID) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn bq_uncast<'a>(quals: PgListRef<'a, Node>) -> Result<NodeOpt<'a>, SiftError> {
    let n = quals.len();
    let mut kept = Vec::new();
    for q in quals.iter().flatten() {
        let q_u = u64_p(q.as_ptr().cast::<PgNode>());
        if !tree_reads_raising(q_u)? {
            kept.push(q_u);
        }
    }
    if kept.len() == n {
        return Ok(None);
    }
    let words = pg_list(&kept)?;
    // SAFETY: the list was just made of the quals, in the context of the planner.
    Ok(unsafe { PgRef::from_raw(node_ptr(words)) })
}
pub fn pgqual_prepare<'pg>(
    cx: PgRef<'pg, PgNode>,
    ps: NodeOpt<'_>,
    quals: PgListRef<'_, Node>,
    ordered: bool,
) -> Result<Option<PgRef<'pg, CSiftAggPgExpr>>, SiftError> {
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast()) };
    let mut xq = Vec::new();
    for cl in quals.iter().flatten() {
        let cl_u = u64_p(cl.as_ptr().cast::<PgNode>());
        if pgexpr_exec(cl_u)? {
            xq.push(cl_u);
        }
    }
    let mut x = None;
    if !xq.is_empty() {
        let target = if ordered { quals.as_ptr().cast() } else { node_ptr(pg_list(&xq)?) };
        // SAFETY: the quals of the caller, or the list just made of them.
        let target = unsafe { PgListRef::from_raw(target.cast()) };
        let (e, vars) = pgqual_conj(target)?;
        x = Some(pgqual_open_expr(cx, ps, e, vars)?);
    }
    Ok(x)
}
pub fn bq_plan_stage_rs(root: NodeOpt<'_>, inp: &CSiftAggInput, clause_u: u64) -> Result<c_int, SiftError> {
    let mut sc = *inp;
    let has_text = bq_text_slot(&mut sc, clause_u, None)? >= 0;
    let has_pgx = !has_text && pgexpr_exec(clause_u)?;
    let step_pos = !has_text && !has_pgx && bq_step(clause_u)? > 0;
    let mach = !has_text && !has_pgx && bq_machine_runs(inp, clause_u)?;
    let pg_ok = !has_text && !mach && pgqual_plan_ok(root, inp, clause_u)?;
    Ok(bq_plan_stage(has_text, has_pgx, pg_ok, step_pos, mach))
}
pub fn bq_vx_stable(inp: &CSiftAggInput, quals: PgListRef<'_, Node>) -> Result<bool, SiftError> {
    let mut mach = Vec::new();
    for cl in quals.iter().flatten() {
        let cl_u = u64_p(cl.as_ptr().cast::<PgNode>());
        if bq_clause_stage_impl(inp, cl_u)? == SIFT_BQ_VX {
            mach.push(cl_u);
        }
    }
    if mach.is_empty() {
        return Ok(true);
    }
    sift_pg_base::pg::mcxt::with_current(|cx| {
        let probe = sift_pg_base::pg::PgMemCtx::small(cx, c"sift batch qual stage probe")?;
        let memory = unsafe { PgRef::from_raw(probe.mcxt().as_ptr().cast()) };
        Ok(crate::plan::s1::qual::machine_eligible(memory, pg_list(&mach)?, u64_p(inp as *const CSiftAggInput), 1)?
            != 0)
    })
}
pub fn bq_runs_pg(inp: &CSiftAggInput, clause_u: u64) -> Result<bool, SiftError> {
    let mut sc = *inp;
    let has_t = bq_text_slot(&mut sc, clause_u, None)? >= 0;
    Ok(!has_t && (pgexpr_exec(clause_u)? || !bq_machine_runs(inp, clause_u)?))
}
pub fn bq_pg_clauses<'a>(ix: NodeOpt<'_>, vqual: PgListRef<'a, Node>) -> Result<PgListRef<'a, Node>, SiftError> {
    if vqual.is_empty() {
        return Ok(PgListRef::NIL);
    }
    let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
    let _ = crate::plan::s1::qual::input_init_info(ix, (&raw mut inp).cast())?;
    let mut pg = Vec::new();
    for clause in vqual.iter() {
        let c_u = u64_p(clause.as_ptr());
        if bq_runs_pg(&inp, c_u)? {
            pg.push(c_u);
        }
    }
    Ok(unsafe { PgListRef::from_raw(u64_const(pg_list(&pg)?)) })
}
fn bq_open_with<'a>(
    cx: PgRef<'a, PgNode>,
    quals: u64,
    inp: &CSiftAggInput,
    col_fn: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: NodeOpt<'_>,
    prep: Option<PgRef<'a, CSiftAggPgExpr>>,
    ordered: bool,
) -> Result<PgRef<'a, RustBq<'a>>, SiftError> {
    bq_open(
        cx,
        quals,
        inp,
        |col| unsafe { sift_pg_base::pg::pg_try_call(|| PgRef::from_raw(col_fn(arg.as_ptr().cast(), col).cast_mut())) },
        prep,
        ordered,
    )
}
pub fn bq_open_rs<'a>(
    cx: PgRef<'a, PgNode>,
    quals: u64,
    inp: &CSiftAggInput,
    col_fn: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: NodeOpt<'_>,
    ex: Option<&CSiftAggExec>,
    ordered: bool,
) -> Result<PgRef<'a, RustBq<'a>>, SiftError> {
    // SAFETY: `ex.qual` is a live prepared `CSiftAggPgExpr` (or null) owned by `ex`.
    let prep = ex.and_then(|e| unsafe { PgRef::from_raw(e.qual.cast()) });
    bq_open_with(cx, quals, inp, col_fn, arg, prep, ordered)
}
pub fn bq_open_uncast_rs<'a>(
    cx: PgRef<'a, PgNode>,
    quals: PgListRef<'_, Node>,
    inp: &CSiftAggInput,
    col_fn: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: NodeOpt<'_>,
    ex: Option<&CSiftAggExec>,
    ordered: bool,
) -> Result<Option<PgRef<'a, RustBq<'a>>>, SiftError> {
    let Some(uncast) = bq_uncast(quals)? else {
        return Ok(None);
    };
    // SAFETY: `ex.qual_uncast` is a live prepared `CSiftAggPgExpr` (or null) owned by `ex`.
    let prep = ex.and_then(|e| unsafe { PgRef::from_raw(e.qual_uncast.cast()) });
    let bq = bq_open_with(cx, u64_p(uncast.as_ptr()), inp, col_fn, arg, prep, ordered)?;
    let _ = ast::free_list(Some(uncast))?;
    Ok(Some(bq))
}
pub fn bq_limit_text_pruning(bq: &mut RustBq<'_>, safe_prefix: c_int, nquals: c_int) {
    bq.first_unsafe = safe_prefix;
    bq.end_unsafe = nquals;
}
pub fn bq_text<'a>(bq: &RustBq<'a>, next: &mut c_int) -> Option<(PgRef<'a, PgNode>, i16)> {
    while let Some(t) = bq.texts.get(*next as usize) {
        *next += 1;
        if t.clause_index < bq.first_unsafe || t.clause_index >= bq.end_unsafe {
            return Some((t.qual, bq.input.col[t.slot as usize].attno));
        }
    }
    None
}
pub fn qual_private_strategy_rs(opno: u32, opfamily: u32) -> Result<c_int, SiftError> {
    let neg = native_ast::negator(opno)? as u32;
    Ok(if neg != 0 {
        let st = native_ast::strategy(neg, opfamily)? as i32;
        qual_private_strategy(st)
    } else {
        0
    })
}
pub fn qual_like_exact(pattern: PgRef<'_, PgNode>) -> Result<bool, SiftError> {
    let pat = pattern.as_ptr();
    let ci = pg_fields::const_info(planner_node(&pat.cast()));
    if (ci >> 32) != 0 || ast::pg_layout()? == 0 {
        return Ok(false);
    }
    let cv = ast::const_value(Some(pattern))?;
    let dt = executor::packed_bytes(cv)?;
    // SAFETY: `packed_bytes` returns `dt.len` contiguous bytes at `dt.data`.
    let bytes = unsafe { crate::guard::opt_slice(dt.data.cast::<u8>(), dt.len as usize) };
    Ok(qual_like_exact_bytes(bytes))
}
pub fn qual_scankeys<'a>(
    ps: NodeOpt<'a>,
    jsonqual: PgListRef<'_, Node>,
    index: NodeOpt<'_>,
    quals: PgListRef<'_, Node>,
    extra: c_int,
) -> Result<(NodeOpt<'a>, c_int, NodeOpt<'a>, c_int), SiftError> {
    let (mut std_l, mut own_l) = (Vec::new(), Vec::new());
    for clause in quals.iter() {
        let q = clause.as_ptr().cast::<PgNode>();
        if pg_fields::tag(planner_node(&q.cast())) == TAG_OPEXPR {
            let opno = pg_fields::operator(crate::pg::planner_operator(&q.cast())) as u32;
            let a0 = opt_abi(
                planner_list(&pg_fields::op_args(crate::pg::planner_operator(&q.cast())).as_ptr().cast()).get(0),
            )
            .as_ptr();
            let vatt = ((pg_fields::var_info(planner_node(&a0.cast())) >> 16) & 0xffff) as i16;
            if crate::plan::s1::qual::operator_strategy(index, u64::from(opno), i64::from(vatt))? == 0 {
                own_l.push(opt_abi(clause));
                continue;
            }
        }
        std_l.push(u64_p(q));
    }
    let njq = jsonqual.len() as i64;
    let cap_extra = own_l.len() as i64 + njq + i64::from(extra);
    let built = crate::plan::s1::qual::build_scan_keys(
        ps,
        index,
        unsafe { PgRef::from_raw(node_ptr(pg_list(&std_l)?)) },
        cap_extra as u64,
        own_l.len() as u64,
    )?;
    let (dst_keys, dst_rt, old_sk) = (built.0, built.1, built.3);
    let mut at = (built.2 & 0xffff_ffff) as i32;
    let mut nrt = (built.2 >> 32) as i32;
    for i in 0..nrt {
        let _ = crate::plan::s1::qual::set_indexruntimekeyinfo_scan_key(dst_rt, i as u64, dst_keys, old_sk)?;
    }
    for &op in &own_l {
        let added =
            crate::plan::s1::qual::op_args(u64_p(ps.as_ptr()), index, op, dst_keys, dst_rt, nrt as u64, i64::from(at))?;
        at += 1;
        if added != 0 {
            nrt += 1;
        }
    }
    let (keys, rt) = unsafe { (PgRef::from_raw(node_ptr(dst_keys)), PgRef::from_raw(node_ptr(dst_rt))) };
    let reloid = crate::plan::s1::qual::relation_info(index)?;
    eval::json_append_scankeys(jsonqual, reloid as u32, false, keys, &mut at)?;
    Ok((keys, at, rt, nrt))
}
pub fn qual_optional_param<'a>(cl: NodeOpt<'a>) -> Result<(NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    if pg_fields::tag(planner_node(&cl.as_ptr().cast())) != TAG_BOOLEXPR
        || native_ast::bool_kind(cl.as_ptr()) != OR_EXPR
    {
        return Ok((None, None));
    }
    // SAFETY: the arguments of a live `BoolExpr` are a list of its expressions.
    let args: PgListRef<'a, PgNode> = unsafe { PgListRef::from_raw(u64_const(native_ast::bool_args(cl.as_ptr()))) };
    if args.len() != 2 {
        return Ok((None, None));
    }
    let (a, b) = (args.get(0), args.get(1));
    let is_p = |x: NodeOpt<'a>| -> Result<bool, SiftError> {
        Ok(matches!(
            null_test_arg(x)?,
            Some((_, arg))
                if pg_fields::tag(planner_node(&arg.as_ptr().cast())) == TAG_PARAM
                    && (native_ast::param(arg.as_ptr()) & 0xff) == PARAM_EXTERN
        ))
    };
    if is_p(a)? {
        Ok((b, a))
    } else if is_p(b)? {
        Ok((a, b))
    } else {
        Ok((None, None))
    }
}
pub fn qual_plan_optional<'a>(
    spec: &CSiftAggSpec,
    index: NodeOpt<'a>,
) -> Result<Option<(NodeOpt<'a>, NodeOpt<'a>, c_int)>, SiftError> {
    if index.is_none() {
        return Ok(None);
    }
    let host = S1QualPipeHost { index, ..S1QualPipeHost::new(None) };
    let Some((extra, out, pn)) = run_plan_optional(&host, u64_p(spec.vqual), spec.vqual_prune_n)? else {
        return Ok(None);
    };
    let cp = ast::copy_list(spec.indexqual.cast())?;
    let iq = ast::concat(cp, node_ptr(pg_list(&extra)?))?;
    let vq = node_ptr(pg_list(&out)?);
    // SAFETY: both lists were just made in the context of the planner.
    let (iq, vq) = unsafe { (PgRef::from_raw(iq), PgRef::from_raw(vq)) };
    Ok(Some((iq, vq, pn as c_int)))
}
pub fn qual_specialize_optional(
    spec: &mut CSiftAggSpec,
    index: NodeOpt<'_>,
    allow_ext_where: bool,
) -> Result<bool, SiftError> {
    let (vqual_u, prune_n) = (u64_p(spec.vqual), spec.vqual_prune_n);
    let host = S1QualPipeHost { index, spec: spec as *mut CSiftAggSpec, allow_ext_where, ..S1QualPipeHost::new(None) };
    if let Some((out, pn)) = run_specialize_optional(&host, vqual_u, prune_n, index.is_some())? {
        spec.vqual = node_ptr(pg_list(&out)?).cast();
        spec.vqual_prune_n = pn;
        return Ok(true);
    }
    Ok(false)
}
pub fn split_quals(
    cx: NodeOpt<'_>,
    root: NodeOpt<'_>,
    quals: PgListRef<'_, Node>,
    relid: u32,
    params: NodeOpt<'_>,
    split_in: NodeOpt<'_>,
    split_out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let _ = crate::plan::s1::qual::set_aggsplitquals_text_fields(split_out)?;
    let host = S1QualPipeHost { root, relid: u64::from(relid), params, split_in, split_out, ..S1QualPipeHost::new(cx) };
    run_split_quals(&host, u64_p(quals.as_ptr()))
}
pub fn split_quals_columns(in_ptr: NodeOpt<'_>, sq: NodeOpt<'_>) -> Result<(), SiftError> {
    for clause in crate::plan::s1::qual::aggsplitquals_text(sq).iter().flatten() {
        let tq = clause.as_ptr();
        let vars = ast::var_clause(tq, 0)?.cast::<PgList>();
        for j in 0..(planner_list(&vars.cast()).len() as i64) {
            let v = opt_abi(planner_list(&vars.cast()).get((j) as usize)).as_ptr();
            if (crate::plan::s1::qual::input_add_text(in_ptr, unsafe { PgRef::from_raw(v) })? as i64 as i32) < 0 {
                return Err(SiftError::invalid("the source decodes the text columns of its quals"));
            }
        }
    }
    Ok(())
}
pub fn source_over_quals<'a>(
    cx: PgRef<'a, PgNode>,
    inner: NodeOpt<'a>,
    inp: &CSiftAggInput,
    sq: NodeOpt<'_>,
) -> Result<NodeOpt<'a>, SiftError> {
    let txt = crate::plan::s1::qual::aggsplitquals_text(sq);
    if txt.is_empty() {
        return Ok(inner);
    }
    let rs_raw = Box::into_raw(Box::new(RustQualSource::<'_> {
        bq: ptr::null_mut(),
        inp: *inp,
        held: sift_pg_base::zero::FromZeros::new_zeroed(),
        sel: sift_pg_base::zero::FromZeros::new_zeroed(),
        mask: [0u64; SIFT_VEC_WORDS],
    }));
    crate::plan::host::pg::register_drop(cx.as_ptr(), rs_raw.cast(), drop_qual_source)?;
    // SAFETY: `rs_raw` was just allocated by `Box::into_raw` and is uniquely accessible here.
    let (wrapped, rs) = unsafe {
        (crate::plan::s1::qual::wrap_filtered_source(Some(cx), inner, PgRef::from_raw(rs_raw.cast()))?, &mut *rs_raw)
    };
    let held_column = |col: &sift_pg_agg_exec::shared::plan::abi_unnest::CSiftAggInCol| {
        Ok(rs.inp.col[..rs.inp.ncols as usize]
            .iter()
            .position(|c| c.attno == col.attno)
            .and_then(|i| unsafe { PgRef::from_raw(&rs.held[i]) }))
    };
    rs.bq = bq_open(cx, u64_p(txt.as_ptr()), &rs.inp, held_column, None, false)?.as_ptr();
    Ok(wrapped)
}
pub fn residual_next_entry(r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: `S1Io` pointers are live filtered-source handles passed from the C scan driver.
    unsafe {
        if !{
            source_next(PgRef::from_raw(crate::pg::u64_ptr(r.subject)), PgRef::from_raw(crate::pg::u64_ptr(r.context)))
        }? {
            r.out[0] = 0;
            return Ok(());
        }
        let rs = &mut *crate::pg::u64_ptr::<RustQualSource<'_>>(r.input);
        let out = &mut *crate::pg::u64_ptr::<CSiftAggBatchHead>(r.context);
        let ncols = rs.inp.ncols as usize;
        rs.held[..ncols].copy_from_slice(sift_pg_base::guard::opt_slice(out.col, ncols));
        let n = out.n;
        let words = usize::from(n).div_ceil(64);
        rs.sel.n_raw = n;
        let sm = if out.mask.is_null() || words == 0 { None } else { Some(crate::guard::opt_slice(out.mask, words)) };
        let active = source_take_rows_mask(n, sm, &mut rs.sel.mask);
        finish_batch_sel(&mut rs.sel, active);
        bq_filter(&mut *rs.bq, &mut rs.sel)?;
        rs.mask[..words].copy_from_slice(&rs.sel.mask[..words]);
        out.mask = rs.mask.as_ptr();
        r.out[0] = 1;
    }
    Ok(())
}
#[repr(C)]
struct CSiftAggBatchHead {
    n: u16,
    col: *const CSiftVec,
    masks: *const c_void,
    mask: *const u64,
}
fn vatt_raises(att: i32) -> bool {
    (att >= SIFT_AGG_JF8_VATT && att < SIFT_AGG_JPRES_VATT) || att >= SIFT_AGG_JINT_VATT
}
fn find_input_col(inp: &CSiftAggInput, att: i16) -> Option<c_int> {
    (0..(inp.ncols as usize)).find(|&k| inp.col[k].attno == att).map(|k| k as c_int)
}
pub fn bq_machine_eligible(clause: u64) -> Result<bool, SiftError> {
    Ok(!(native_ast::mutable(clause as *const _)? != 0) && !pgexpr_exec(clause)? && !tree_reads_numeric(clause)?)
}
pub fn bq_text_slot(inp: &mut CSiftAggInput, clause: u64, tq_out: NodeOpt<'_>) -> Result<c_int, SiftError> {
    crate::plan::s1::qual::text_qual_of(inp, opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(clause))), tq_out)
}
