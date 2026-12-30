use crate::abi::consts::{SIFT_AGG_JF8_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JPRES_VATT};
use crate::hooks::{expr_collect_vars, expr_evaluate, expr_plan_ok, pg_list};
use crate::hooks::{pg_children_iter, pg_fields};
use crate::plan::abi::unnest::CSiftAggInCol;
pub use crate::plan::consts::SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID;
use crate::plan::consts::SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM;
use crate::plan::consts::{
    IS_NULL_TEST, OR_EXPR, PARAM_EXTERN_WORD as PARAM_EXTERN, SIFT_AGG_JVIRT_VATT, TAG_BOOLEXPR,
    TAG_CONST, TAG_NULLTEST, TAG_OPEXPR,
};
use crate::plan::consts::{TAG_PARAM, TAG_VAR};
use crate::plan::expr::compile::{pgexpr_exec, pgexpr_renumber};
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::join::pg::{u64_p, u64_pm};
use crate::plan::qual::batch_keys::{
    apply_pgqual_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, finish_batch_sel,
    qual_eval_null_test, qual_like_exact_bytes, qual_private_strategy, source_take_rows_mask,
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
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    SIFT_VEC_WORDS,
};
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
    TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{PgList, PgNode};
use sift_col_am::qual_pipeline::{run_plan_optional, run_specialize_optional, run_split_quals};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
use sift_pg_core::sys::crt::host_cb as native_ast;
const SIFT_BQ_VX: i32 = 1;
struct RustQualSource {
    bq: *mut RustBq,
    inp: CSiftAggInput,
    held: [CSiftVec; MAX_COLS],
    sel: CSiftBatchSel,
    mask: [u64; SIFT_VEC_WORDS],
}
unsafe extern "C" fn drop_qual_source(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RustQualSource>()) };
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
pub struct RustPgQual {
    x: *mut CSiftAggPgExpr,
    slots: Vec<usize>,
    input_width: usize,
}
unsafe extern "C" fn drop_pgqual(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RustPgQual>()) };
}
fn add_input_col(inp: &mut CSiftAggInput, att: i16, typid: u32, vec_ty: u32, scale: i16) -> c_int {
    let idx = inp.ncols as usize;
    inp.col[idx] = CSiftAggInCol {
        attno: att,
        typid,
        r#type: vec_ty,
        scale,
        ..CSiftAggInCol::default()
    };
    inp.ncols += 1;
    idx as c_int
}
fn pgqual_add_col(in_ptr: *mut PgNode, var: *mut PgNode) -> Result<c_int, SiftError> {
    let vp = pg_fields::var_info(var.cast_const());
    let varattno = ((vp >> 16) & 0xffff) as i16;
    let vartype = pg_fields::var_type(var.cast_const()) as u32;
    let inp = unsafe { &mut *in_ptr.cast::<CSiftAggInput>() };
    let vatt = i32::from(varattno);
    if vatt >= SIFT_AGG_JVIRT_VATT {
        if let Some(k) = find_input_col(inp, varattno) {
            return Ok(k);
        }
        if (inp.ncols as usize) >= inp.col.len() {
            return Ok(-1);
        }
        return Ok(add_input_col(
            inp,
            varattno,
            vartype,
            result_vec_type_of(vartype),
            0,
        ));
    }
    let ks = if inp.is_table || inp.nkeys <= 0 {
        &[][..]
    } else {
        &inp.keys[..(inp.nkeys as usize).min(inp.keys.len())]
    };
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
        in_ptr,
        u64::from(vartype),
        u64::from(cls),
        i64::from(att),
    )? == 0
    {
        return Ok(-1);
    }
    let (vty, sc) = if datum {
        (SVEC_DATUM, SIFT_AGG_SCALE_DATUM)
    } else {
        (result_vec_type_of(vartype), 0)
    };
    Ok(add_input_col(inp, att, vartype, vty, sc))
}
fn pgqual_open_expr(
    cx: *mut PgNode,
    ps: *mut PgNode,
    e: *mut PgNode,
    vars: *mut PgList,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    let iter = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vars.cast()) };
    let n = iter.len();
    let mut pin = vec![CSiftAggPgIn { typid: 0, scale: 0 }; n.max(1)];
    for (slot, v) in pin.iter_mut().zip(iter) {
        let vt = pg_fields::var_type(v.cast_const()) as u32;
        let sc = if vt == NUMERICOID {
            let vm = native_ast::typmod(v.cast_const())? as i32;
            crate::plan::s1::qual::type_scale(u64::from(vt), vm as u32 as u64)? as i32
        } else {
            0
        };
        *slot = CSiftAggPgIn {
            typid: vt,
            scale: sc,
        };
    }
    let renum = pgexpr_renumber(e, SIFT_AGG_BQ_RELID, 0, vars.cast())?;
    crate::plan::expr::compile::pgexpr_open(
        cx,
        ps,
        crate::pg::node_ptr(renum),
        n as c_int,
        pin.as_ptr(),
    )
}
fn pgqual_conj(quals: *mut PgNode) -> Result<(*mut PgList, *mut PgList), SiftError> {
    let cp = ast::copy_list(quals)?.cast::<PgList>();
    let e = native_ast::explicit(cp.cast_const())?;
    let (vars, ok) = expr_collect_vars(e, SIFT_AGG_BQ_RELID as u32, 0)?;
    if !ok {
        return Err(SiftError::invalid(
            "the batch quals of the aggregate scan read too many columns",
        ));
    }
    Ok((
        crate::pg::u64_ptr::<PgList>(e),
        crate::pg::u64_ptr::<PgList>(vars),
    ))
}
pub fn pgqual_open(
    cx: *mut PgNode,
    quals: *mut PgNode,
    in_ptr: *mut PgNode,
    prepared: *mut CSiftAggPgExpr,
) -> Result<*mut RustPgQual, SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let (e, vars) = pgqual_conj(quals)?;
    let iter = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vars.cast()) };
    let mut slots = Vec::with_capacity(iter.len());
    for v in iter {
        let sl = pgqual_add_col(in_ptr, v.cast())?;
        if sl < 0 {
            return Err(SiftError::invalid(
                "the scan decodes the columns of its batch quals",
            ));
        }
        slots.push(sl as usize);
    }
    let x = if !prepared.is_null() {
        prepared
    } else {
        pgqual_open_expr(cx, ptr::null_mut(), e.cast(), vars)?
    };
    let input_width = slots.iter().max().map_or(0, |slot| slot + 1);
    let raw = Box::into_raw(Box::new(RustPgQual {
        x,
        slots,
        input_width,
    }));
    let _ = crate::plan::host::pg::own(cx, raw.cast(), (drop_pgqual as *const ()).cast())?;
    Ok(raw)
}
pub fn pgqual_filter(
    q_ptr: *mut RustPgQual,
    bs_ptr: *mut CSiftBatchSel,
    src: *const *const CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let (q, bs) = (&*q_ptr, &mut *bs_ptr);
        if bs.n_active == 0 {
            return Ok(());
        }
        let mut inputs = [ptr::null::<CSiftVec>(); MAX_COLS];
        let columns = sift_pg_base::guard::opt_slice(src, q.input_width);
        for (i, &sl) in q.slots.iter().enumerate() {
            inputs[i] = columns[sl];
        }
        let expr = &*q.x;
        let (res_native, restype) = (expr.res_native, expr.restype);
        let rvt = if res_native {
            ast::type_native(u64::from(restype))?.1 as u32
        } else {
            SVEC_DATUM
        };
        expr_evaluate(q.x, inputs.as_ptr(), bs, rvt)?;
        let expr = &*q.x;
        apply_pgqual_bool_mask(bs, expr.isnull.as_ptr(), expr.vals.as_ptr());
        Ok(())
    }
}
pub fn pgqual_plan_ok(
    root: *mut PgNode,
    in_ptr: *const CSiftAggInput,
    clause: u64,
) -> Result<bool, SiftError> {
    unsafe {
        if (native_ast::expr_type(clause as *const _)? as u32) != BOOLOID {
            return Ok(false);
        }
        if !expr_plan_ok(u64_pm(root), clause, true)? {
            return Ok(false);
        }
        let (vars, vok) = expr_collect_vars(clause, SIFT_AGG_BQ_RELID as u32, 0)?;
        if !vok {
            return Ok(false);
        }
        let mut sc = *in_ptr;
        let sc_ptr = (&raw mut sc).cast::<PgNode>();
        let mut ok = true;
        for v in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vars as *const _) {
            if pgqual_add_col(sc_ptr, v.cast())? < 0 {
                ok = false;
                break;
            }
        }
        Ok(ok)
    }
}
fn tree_reads_numeric(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_fields::tag(n as *const _) == TAG_VAR
            && (pg_fields::var_type(n as *const _) as u32) == NUMERICOID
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
        if pg_fields::tag(n as *const _) == TAG_VAR {
            let att = ((pg_fields::var_info(n as *const _) >> 16) & 0xffff) as i16;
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
pub fn bq_machine_runs(in_ptr: *const CSiftAggInput, clause: u64) -> Result<bool, SiftError> {
    if !bq_machine_eligible(clause)? {
        return Ok(false);
    }
    let ql = ast::single_item_list(clause)?;
    Ok(crate::plan::s1::qual::machine_eligible(ptr::null_mut(), ql, u64_p(in_ptr), 0)? != 0)
}
pub fn bq_step(clause: u64) -> Result<i64, SiftError> {
    if pgexpr_exec(clause)? {
        return Ok(0);
    }
    Ok(crate::plan::s1::qual::qual_text_qual_of(crate::pg::node_ptr(clause))? as i64)
}
pub fn bq_plan_ok(
    root: *mut PgNode,
    in_ptr: *const CSiftAggInput,
    clause: u64,
) -> Result<bool, SiftError> {
    let mut sc = unsafe { *in_ptr };
    let has_t = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
    Ok(has_t || bq_machine_runs(in_ptr, clause)? || pgqual_plan_ok(root, in_ptr, clause)?)
}
pub fn bq_clause_stage_impl(in_ptr: *const CSiftAggInput, clause: u64) -> Result<c_int, SiftError> {
    let mut sc = unsafe { *in_ptr };
    let has_t = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
    let step_pos = !has_t && bq_step(clause)? > 0;
    let has_pgx = !has_t && !step_pos && pgexpr_exec(clause)?;
    let mach = !has_t && !step_pos && !has_pgx && bq_machine_runs(in_ptr, clause)?;
    Ok(bq_clause_stage(has_t, step_pos, has_pgx, mach))
}
fn null_test_arg(n: *const PgNode) -> Result<Option<(u64, *const PgNode)>, SiftError> {
    if n.is_null() || pg_fields::tag(n) != TAG_NULLTEST {
        return Ok(None);
    }
    let nf = native_ast::null_test(n);
    if ((nf >> 8) & 1) != 0 {
        return Ok(None);
    }
    let arg = pg_fields::strip(native_ast::null_arg(n) as *const _);
    Ok(Some((nf & 0xff, arg.cast_const())))
}
pub fn eval_null_test(
    guard: *const PgNode,
    params: *mut PgNode,
) -> Result<Option<bool>, SiftError> {
    let Some((tt, arg)) = null_test_arg(guard)? else {
        return Ok(None);
    };
    let tag = pg_fields::tag(arg);
    if tag == TAG_CONST {
        let isnull = (pg_fields::const_info(arg) >> 32) != 0;
        return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, isnull)));
    }
    if tag == TAG_PARAM && (native_ast::param(arg) & 0xff) == PARAM_EXTERN {
        let res = ast::param_or_const_value(u64_p(arg), 0, u64_pm(params), 0)?;
        if res.0 == 1 {
            return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, res.2 != 0)));
        }
    }
    Ok(None)
}
pub fn sq_text_clause(clause: *mut PgNode, relid: u64) -> Result<bool, SiftError> {
    let vars = ast::var_clause(clause.cast(), 0)?.cast::<PgList>();
    if vars.is_null()
        || (native_ast::volatile(clause.cast_const())? != 0)
        || crate::plan::s1::qual::node_has_param(clause.cast())? != 0
    {
        return Ok(false);
    }
    for v in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vars.cast()) } {
        let vp = pg_fields::var_info(v.cast_const());
        let vno = vp & 0xffff;
        let vls = (vp >> 32) & 0xffff;
        let vt = pg_fields::var_type(v.cast_const()) as u32;
        if vno != relid || vls != 0 || (vt != TEXTOID && vt != VARCHAROID) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn bq_uncast(quals: *const PgList) -> Result<*mut PgNode, SiftError> {
    let iter = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(quals.cast()) };
    let n = iter.len();
    let mut kept = Vec::new();
    for q in iter {
        let q_u = u64_pm(q);
        if !tree_reads_raising(q_u)? {
            kept.push(q_u);
        }
    }
    if kept.len() < n {
        Ok(crate::pg::node_ptr(pg_list(&kept)?))
    } else {
        Ok(ptr::null_mut())
    }
}
pub fn pgqual_prepare(
    cx: *mut PgNode,
    ps: *mut PgNode,
    quals: *const PgList,
    ordered: bool,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let mut xq = Vec::new();
    for cl in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(quals.cast()) } {
        let cl_u = u64_pm(cl);
        if pgexpr_exec(cl_u)? {
            xq.push(cl_u);
        }
    }
    let mut x = ptr::null_mut();
    if !xq.is_empty() {
        let target = if ordered {
            quals as *mut sift_abi::PgNode
        } else {
            crate::pg::node_ptr(pg_list(&xq)?)
        };
        let (e, vars) = pgqual_conj(target)?;
        x = pgqual_open_expr(cx, ps, e.cast(), vars)?;
    }
    Ok(x)
}
pub fn bq_plan_stage_rs(
    root: *mut PgNode,
    in_ptr: *const CSiftAggInput,
    clause: *const PgNode,
) -> Result<c_int, SiftError> {
    let clause_u = u64_p(clause);
    let mut sc = unsafe { *in_ptr };
    let has_text = bq_text_slot((&raw mut sc).cast(), clause_u, ptr::null_mut())? >= 0;
    let has_pgx = !has_text && pgexpr_exec(clause_u)?;
    let step_pos = !has_text && !has_pgx && bq_step(clause_u)? > 0;
    let mach = !has_text && !has_pgx && bq_machine_runs(in_ptr, clause_u)?;
    let pg_ok = !has_text && !mach && pgqual_plan_ok(root, in_ptr, clause_u)?;
    Ok(bq_plan_stage(has_text, has_pgx, pg_ok, step_pos, mach))
}
pub fn bq_vx_stable(in_ptr: *const CSiftAggInput, quals: *const PgList) -> Result<bool, SiftError> {
    let mut mach = Vec::new();
    for cl in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(quals.cast()) } {
        let cl_u = u64_pm(cl);
        if bq_clause_stage_impl(in_ptr, cl_u)? == SIFT_BQ_VX {
            mach.push(cl_u);
        }
    }
    if mach.is_empty() {
        return Ok(true);
    }
    let cur = executor::current_context();
    let tr =
        crate::plan::host::pg::small_context(cur, c"sift batch qual stage probe".as_ptr().cast())?;
    let ok = crate::plan::s1::qual::machine_eligible(tr, pg_list(&mach)?, u64_p(in_ptr), 1)? != 0;
    let _ = crate::plan::host::pg::delete_context(tr)?;
    Ok(ok)
}
pub fn bq_runs_pg(in_ptr: *const CSiftAggInput, clause: *const PgNode) -> Result<bool, SiftError> {
    let clause_u = u64_p(clause);
    let mut sc = unsafe { *in_ptr };
    let has_t = bq_text_slot((&raw mut sc).cast(), clause_u, ptr::null_mut())? >= 0;
    Ok(!has_t && (pgexpr_exec(clause_u)? || !bq_machine_runs(in_ptr, clause_u)?))
}
pub fn bq_pg_clauses(ix: *const PgNode, vqual: *const PgList) -> Result<*mut PgNode, SiftError> {
    if vqual.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
    let _ = crate::plan::s1::qual::input_init_info(ix.cast_mut(), (&raw mut inp).cast())?;
    let mut pg = Vec::new();
    for c in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vqual.cast()) } {
        let c_u = u64_pm(c);
        let mut sc = inp;
        let has_t = bq_text_slot((&raw mut sc).cast(), c_u, ptr::null_mut())? >= 0;
        if !has_t && (pgexpr_exec(c_u)? || !bq_machine_runs(&raw const inp, c_u)?) {
            pg.push(c_u);
        }
    }
    Ok(crate::pg::node_ptr(pg_list(&pg)?))
}
pub fn bq_open_rs(
    cx: *mut PgNode,
    quals: *const PgNode,
    in_ptr: *const PgNode,
    col_fn: *const PgNode,
    arg: *mut PgNode,
    ex: *const CSiftAggExec,
    ordered: bool,
) -> Result<*mut RustBq, SiftError> {
    let prep = if !ex.is_null() {
        unsafe { (&*ex).qual.cast() }
    } else {
        ptr::null_mut()
    };
    bq_open(
        cx,
        u64_p(quals),
        in_ptr.cast_mut(),
        col_fn.cast_mut(),
        arg,
        prep,
        ordered,
    )
}
pub fn bq_open_uncast_rs(
    cx: *mut PgNode,
    quals: *const PgList,
    in_ptr: *const PgNode,
    col_fn: *const PgNode,
    arg: *mut PgNode,
    ex: *const CSiftAggExec,
    ordered: bool,
) -> Result<*mut RustBq, SiftError> {
    let u = bq_uncast(quals)?;
    if u.is_null() {
        return Ok(ptr::null_mut());
    }
    let prep = if !ex.is_null() {
        unsafe { (&*ex).qual_uncast.cast() }
    } else {
        ptr::null_mut()
    };
    let bq = bq_open(
        cx,
        u64_pm(u),
        in_ptr.cast_mut(),
        col_fn.cast_mut(),
        arg,
        prep,
        ordered,
    )?;
    let _ = ast::free_list(u)?;
    Ok(bq)
}
pub fn bq_limit_text_pruning(bq: *mut RustBq, safe_prefix: c_int, nquals: c_int) {
    unsafe {
        let bq = &mut *bq;
        bq.first_unsafe = safe_prefix;
        bq.end_unsafe = nquals;
    }
}
pub fn bq_text(bq: *const RustBq, next: *mut c_int, attno: *mut i16) -> *const PgNode {
    if bq.is_null() {
        return ptr::null();
    }
    unsafe {
        let (bq, next) = (&*bq, &mut *next);
        while let Some(t) = bq.texts.get(*next as usize) {
            *next += 1;
            if t.clause_index < bq.first_unsafe || t.clause_index >= bq.end_unsafe {
                let att = (&*bq.in_ptr).col[t.slot as usize].attno;
                core::ptr::write_unaligned(attno, att);
                return t.q_ptr.cast_const();
            }
        }
    }
    ptr::null()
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
pub fn qual_like_exact(pattern: *const PgNode) -> Result<bool, SiftError> {
    unsafe {
        let ci = pg_fields::const_info(pattern);
        if (ci >> 32) != 0 || ast::pg_layout()? == 0 {
            return Ok(false);
        }
        let cv = ast::const_value(pattern.cast_mut())?;
        let dt = executor::packed_bytes(cv)?;
        let bytes = crate::guard::opt_slice(dt.0.cast::<u8>().cast_const(), dt.1 as usize);
        Ok(qual_like_exact_bytes(bytes))
    }
}
#[allow(clippy::too_many_arguments)]
pub fn qual_scankeys(
    ps: *mut PgNode,
    jsonqual: *mut PgList,
    index: *mut PgNode,
    quals: *mut PgList,
    extra: c_int,
    keys_out: *mut *mut PgNode,
    nkeys_out: *mut c_int,
    rtkeys_out: *mut *mut PgNode,
    nrt_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let (mut std_l, mut own_l) = (Vec::new(), Vec::new());
        for q in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(quals.cast()) {
            if pg_fields::tag(q.cast_const()) == TAG_OPEXPR {
                let opno = pg_fields::operator(q.cast_const()) as u32;
                let a0 = pg_fields::nth((pg_fields::op_args(q.cast_const())).cast_const(), 0)
                    .cast::<PgNode>();
                let vatt = ((pg_fields::var_info(a0.cast_const()) >> 16) & 0xffff) as i16;
                if crate::plan::s1::qual::operator_strategy(
                    index,
                    u64::from(opno),
                    i64::from(vatt),
                )? == 0
                {
                    own_l.push(q);
                    continue;
                }
            }
            std_l.push(u64_pm(q));
        }
        let njq = pg_fields::length(jsonqual.cast_const()) as i64;
        let cap_extra = own_l.len() as i64 + njq + i64::from(extra);
        let built = crate::plan::s1::qual::build_scan_keys(
            ps,
            index,
            crate::pg::node_ptr(pg_list(&std_l)?),
            cap_extra as u64,
            own_l.len() as u64,
        )?;
        let (dst_keys, dst_rt, old_sk) = (built.0, built.1, built.3);
        let mut at = (built.2 & 0xffff_ffff) as i32;
        let mut nrt = (built.2 >> 32) as i32;
        for i in 0..nrt {
            let _ = crate::plan::s1::qual::set_indexruntimekeyinfo_scan_key(
                dst_rt, i as u64, dst_keys, old_sk,
            )?;
        }
        for &op in &own_l {
            let added = crate::plan::s1::qual::op_args(
                u64_pm(ps),
                index,
                op,
                dst_keys,
                dst_rt,
                nrt as u64,
                i64::from(at),
            )?;
            at += 1;
            if added != 0 {
                nrt += 1;
            }
        }
        *keys_out = crate::pg::node_ptr(dst_keys);
        *nkeys_out = at;
        *rtkeys_out = crate::pg::node_ptr(dst_rt);
        *nrt_out = nrt;
        let reloid = crate::plan::s1::qual::relation_info(index)?;
        eval::json_append_scankeys(
            jsonqual,
            reloid as u32,
            false,
            crate::pg::node_ptr(dst_keys),
            nkeys_out,
        )?;
    }
    Ok(())
}
pub fn qual_optional_param(cl: *const PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    if pg_fields::tag(cl) != TAG_BOOLEXPR || native_ast::bool_kind(cl) != OR_EXPR {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    let args = crate::pg::u64_ptr::<PgList>(native_ast::bool_args(cl));
    if pg_fields::length(args.cast_const()) != 2 {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    let (a, b) = (
        pg_fields::nth(args.cast_const(), 0),
        pg_fields::nth(args.cast_const(), 1),
    );
    let is_p = |x: *mut PgNode| -> Result<bool, SiftError> {
        Ok(matches!(
            null_test_arg(x.cast_const())?,
            Some((_, arg))
                if pg_fields::tag(arg) == TAG_PARAM
                    && (native_ast::param(arg) & 0xff) == PARAM_EXTERN
        ))
    };
    if is_p(a)? {
        Ok((b, a))
    } else if is_p(b)? {
        Ok((a, b))
    } else {
        Ok((ptr::null_mut(), ptr::null_mut()))
    }
}
pub fn qual_plan_optional(
    spec: *const CSiftAggSpec,
    index: *mut PgNode,
) -> Result<Option<(*mut PgNode, *mut PgNode, c_int)>, SiftError> {
    if index.is_null() {
        return Ok(None);
    }
    unsafe {
        let spec = &*spec;
        let host = S1QualPipeHost {
            cx: ptr::null_mut(),
            bq: ptr::null_mut(),
            prepared: ptr::null_mut(),
            index,
            spec: ptr::null_mut(),
            allow_ext_where: false,
            root: ptr::null_mut(),
            relid: 0,
            params: ptr::null_mut(),
            split_in: ptr::null_mut(),
            split_out: ptr::null_mut(),
        };
        let Some((extra, out, pn)) =
            run_plan_optional(&host, u64_pm(spec.vqual), spec.vqual_prune_n)?
        else {
            return Ok(None);
        };
        let cp = ast::copy_list(spec.indexqual.cast())?;
        let iq = ast::concat(cp, crate::pg::node_ptr(pg_list(&extra)?))?;
        let vq = crate::pg::node_ptr(pg_list(&out)?);
        Ok(Some((iq, vq, pn as c_int)))
    }
}
pub fn qual_specialize_optional(
    spec_ptr: *mut CSiftAggSpec,
    index: *mut PgNode,
    allow_ext_where: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let spec = &mut *spec_ptr;
        let host = S1QualPipeHost {
            cx: ptr::null_mut(),
            bq: ptr::null_mut(),
            prepared: ptr::null_mut(),
            index,
            spec: spec_ptr,
            allow_ext_where,
            root: ptr::null_mut(),
            relid: 0,
            params: ptr::null_mut(),
            split_in: ptr::null_mut(),
            split_out: ptr::null_mut(),
        };
        if let Some((out, pn)) = run_specialize_optional(
            &host,
            u64_pm(spec.vqual),
            spec.vqual_prune_n,
            !index.is_null(),
        )? {
            spec.vqual = crate::pg::node_ptr(pg_list(&out)?).cast();
            spec.vqual_prune_n = pn;
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn split_quals(
    cx: *mut PgNode,
    root: *mut PgNode,
    quals: *const PgList,
    relid: u32,
    params: *mut PgNode,
    split_in: *mut PgNode,
    split_out: *mut PgNode,
) -> Result<bool, SiftError> {
    let _ = crate::plan::s1::qual::set_aggsplitquals_text_fields(split_out)?;
    let host = S1QualPipeHost {
        cx,
        bq: ptr::null_mut(),
        prepared: ptr::null_mut(),
        index: ptr::null_mut(),
        spec: ptr::null_mut(),
        allow_ext_where: false,
        root,
        relid: u64::from(relid),
        params,
        split_in,
        split_out,
    };
    run_split_quals(&host, u64_p(quals))
}
pub fn split_quals_columns(in_ptr: *mut PgNode, sq: *const PgNode) -> Result<(), SiftError> {
    let txt = crate::plan::s1::qual::aggsplitquals_text(u64_p(sq))?.cast::<PgList>();
    for tq in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(txt.cast()) } {
        let vars = ast::var_clause(tq, 0)?.cast::<PgList>();
        for v in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(vars.cast()) } {
            if (crate::plan::s1::qual::input_add_text(in_ptr, v)? as i64 as i32) < 0 {
                return Err(SiftError::invalid(
                    "the source decodes the text columns of its quals",
                ));
            }
        }
    }
    Ok(())
}
pub fn source_over_quals(
    cx: *mut PgNode,
    inner: *mut PgNode,
    in_ptr: *const CSiftAggInput,
    sq: *const PgNode,
) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let txt = crate::plan::s1::qual::aggsplitquals_text(u64_p(sq))?;
        if txt.is_null() {
            return Ok(inner);
        }
        let rs_raw = Box::into_raw(Box::new(RustQualSource {
            bq: ptr::null_mut(),
            inp: *in_ptr,
            held: sift_pg_base::zero::FromZeros::new_zeroed(),
            sel: sift_pg_base::zero::FromZeros::new_zeroed(),
            mask: [0u64; SIFT_VEC_WORDS],
        }));
        let _ =
            crate::plan::host::pg::own(cx, rs_raw.cast(), (drop_qual_source as *const ()).cast())?;
        let wrapped = crate::plan::s1::qual::wrap_filtered_source(cx, inner, rs_raw.cast())?;
        let rs = &mut *rs_raw;
        let bq = bq_open(
            cx,
            u64_pm(txt),
            (&raw mut rs.inp).cast(),
            wrapped.1,
            rs_raw.cast(),
            ptr::null_mut(),
            false,
        )?;
        rs.bq = bq;
        Ok(wrapped.0)
    }
}
pub fn residual_next_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        if crate::plan::s1::qual::join_exec(
            crate::pg::node_ptr(r.subject),
            crate::pg::node_ptr(r.context),
        )? == 0
        {
            r.out[0] = 0;
            return Ok(());
        }
        let rs = &mut *crate::pg::u64_ptr::<RustQualSource>(r.input);
        let out = &mut *crate::pg::u64_ptr::<CSiftAggBatchHead>(r.context);
        let ncols = rs.inp.ncols as usize;
        rs.held[..ncols].copy_from_slice(sift_pg_base::guard::opt_slice(out.col, ncols));
        let n = out.n;
        let words = usize::from(n).div_ceil(64);
        rs.sel.n_raw = n;
        let sm = if out.mask.is_null() || words == 0 {
            None
        } else {
            Some(crate::guard::opt_slice(out.mask, words))
        };
        let active = source_take_rows_mask(n, sm, &mut rs.sel.mask);
        finish_batch_sel(&mut rs.sel, active);
        bq_filter(rs.bq, &mut rs.sel)?;
        rs.mask[..words].copy_from_slice(&rs.sel.mask[..words]);
        out.mask = rs.mask.as_ptr();
        r.out[0] = 1;
    }
    Ok(())
}
pub fn residual_held_column_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let rs = &*crate::pg::u64_const::<RustQualSource>(r.subject);
        let att = r.mode as i16;
        for i in 0..(rs.inp.ncols as usize) {
            if rs.inp.col[i].attno == att {
                r.out[0] = crate::pg::p2u((&raw const rs.held[i]));
                return Ok(());
            }
        }
        r.out[0] = 0;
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
    (0..(inp.ncols as usize))
        .find(|&k| inp.col[k].attno == att)
        .map(|k| k as c_int)
}
pub fn bq_machine_eligible(clause: u64) -> Result<bool, SiftError> {
    Ok(!(native_ast::mutable(clause as *const _)? != 0)
        && !pgexpr_exec(clause)?
        && !tree_reads_numeric(clause)?)
}
pub fn bq_text_slot(
    in_ptr: *mut PgNode,
    clause: u64,
    tq_out: *mut PgNode,
) -> Result<c_int, SiftError> {
    Ok(
        crate::plan::s1::qual::text_qual_of(in_ptr, crate::pg::node_ptr(clause), tq_out)? as i64
            as c_int,
    )
}
