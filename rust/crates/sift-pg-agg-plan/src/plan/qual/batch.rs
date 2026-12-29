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
use crate::plan::qual::batch_keys::{
    apply_pgqual_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, finish_batch_sel,
    qual_eval_null_test, qual_like_exact_bytes, qual_private_strategy, source_take_rows_mask,
};
use crate::plan::qual::batch_pipe::{RustBq, S1QualPipeHost, bq_filter, bq_open};
use crate::plan::qual::jsonb::eval;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::{S1Io, handle};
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
    if !p.is_null() {
        let _ = unsafe { Box::from_raw(p.cast::<RustQualSource>()) };
    }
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
    slots: Vec<c_int>,
}
unsafe extern "C" fn drop_pgqual(p: *mut c_void) {
    if !p.is_null() {
        let _ = unsafe { Box::from_raw(p.cast::<RustPgQual>()) };
    }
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
    cx: u64,
    ps: u64,
    e: *mut PgNode,
    vars: *mut PgList,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    let n = pg_fields::length(vars.cast_const()) as usize;
    let mut pin = vec![CSiftAggPgIn { typid: 0, scale: 0 }; n.max(1)];
    for i in 0..n {
        let v = pg_fields::nth(vars.cast_const(), i as i64).cast::<PgNode>();
        let vt = pg_fields::var_type(v.cast_const()) as u32;
        let sc = if vt == NUMERICOID {
            let vm = native_ast::typmod(v.cast_const())? as i32;
            crate::plan::s1::qual::type_scale(u64::from(vt), vm as u32 as u64)? as i32
        } else {
            0
        };
        pin[i] = CSiftAggPgIn {
            typid: vt,
            scale: sc,
        };
    }
    let renum = pgexpr_renumber(e, SIFT_AGG_BQ_RELID, 0, vars.cast())?;
    let mut io = S1Io::handles([ptr::null(), ptr::null(), ptr::null(), handle(pin.as_ptr())])
        .word(0, cx)
        .word(1, ps)
        .word(2, renum)
        .ints([n as i64]);
    crate::plan::expr::compile::pgexpr_open_entry(&mut io)?;
    Ok(io.out[0] as usize as *mut CSiftAggPgExpr)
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
    Ok((e as usize as *mut PgList, vars as usize as *mut PgList))
}
#[inline]
pub fn register_owned_drop(
    cx: *mut PgNode,
    old: *mut PgNode,
    raw: *mut PgNode,
    drop_fn: *mut PgNode,
) -> Result<(), SiftError> {
    let _ = crate::plan::host::pg::own(cx, raw, drop_fn)?;
    let _ = crate::plan::host::pg::switch(old);
    Ok(())
}
pub fn pgqual_open(
    cx: u64,
    quals: u64,
    in_ptr: u64,
    prepared: *mut CSiftAggPgExpr,
) -> Result<*mut RustPgQual, SiftError> {
    let old = crate::plan::host::pg::switch(cx as usize as *mut PgNode);
    let (e, vars) = pgqual_conj(quals as usize as *mut PgNode)?;
    let n = pg_fields::length(vars.cast_const()) as usize;
    let mut slots = Vec::with_capacity(n);
    for i in 0..n {
        let sl = pgqual_add_col(
            in_ptr as usize as *mut PgNode,
            pg_fields::nth(vars.cast_const(), i as i64).cast(),
        )?;
        if sl < 0 {
            let _ = crate::plan::host::pg::switch(old);
            return Err(SiftError::invalid(
                "the scan decodes the columns of its batch quals",
            ));
        }
        slots.push(sl);
    }
    let x = if !prepared.is_null() {
        prepared
    } else {
        pgqual_open_expr(cx, 0, e.cast(), vars)?
    };
    let raw = Box::into_raw(Box::new(RustPgQual { x, slots }));
    register_owned_drop(
        cx as usize as *mut PgNode,
        old,
        raw.cast(),
        (drop_pgqual as *const ()).cast_mut().cast(),
    )?;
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
        for (i, &sl) in q.slots.iter().enumerate() {
            inputs[i] = *src.add(sl as usize);
        }
        let (res_native, restype) = ((*q.x).res_native, (*q.x).restype);
        let rvt = if res_native {
            ast::type_native(u64::from(restype))?.1 as u32
        } else {
            SVEC_DATUM
        };
        expr_evaluate(q.x, inputs.as_ptr(), bs, rvt)?;
        apply_pgqual_bool_mask(bs, (*q.x).isnull.as_ptr(), (*q.x).vals.as_ptr());
        Ok(())
    }
}
fn pgqual_plan_ok(root: u64, in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    unsafe {
        if (native_ast::expr_type(clause as *const _)? as u32) != BOOLOID {
            return Ok(false);
        }
        if !expr_plan_ok(root, clause, true)? {
            return Ok(false);
        }
        let (vars, vok) = expr_collect_vars(clause, SIFT_AGG_BQ_RELID as u32, 0)?;
        if !vok {
            return Ok(false);
        }
        let mut sc = *(in_ptr as usize as *const CSiftAggInput);
        let sc_ptr = (&raw mut sc).cast::<c_void>();
        let n = pg_fields::length(vars as *const _) as i64;
        let mut ok = true;
        for i in 0..n {
            if pgqual_add_col(sc_ptr.cast(), pg_fields::nth(vars as *const _, i).cast())? < 0 {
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
pub fn bq_machine_runs(in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    if !bq_machine_eligible(clause)? {
        return Ok(false);
    }
    let ql = ast::single_item_list(clause)?;
    Ok(crate::plan::s1::qual::machine_eligible(ptr::null_mut(), ql, in_ptr, 0)? != 0)
}
pub fn bq_step(clause: u64) -> Result<i64, SiftError> {
    if pgexpr_exec(clause)? {
        return Ok(0);
    }
    Ok(crate::plan::s1::qual::qual_text_qual_of(clause as usize as *mut PgNode)? as i64)
}
pub fn bq_plan_ok(root: u64, in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    let mut sc = unsafe { *(in_ptr as usize as *const CSiftAggInput) };
    let has_t = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
    Ok(has_t || bq_machine_runs(in_ptr, clause)? || pgqual_plan_ok(root, in_ptr, clause)?)
}
fn bq_clause_stage_impl(in_ptr: u64, clause: u64) -> Result<c_int, SiftError> {
    let mut sc = unsafe { *(in_ptr as usize as *const CSiftAggInput) };
    let has_t = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
    let step_pos = !has_t && bq_step(clause)? > 0;
    let has_pgx = !has_t && !step_pos && pgexpr_exec(clause)?;
    let mach = !has_t && !step_pos && !has_pgx && bq_machine_runs(in_ptr, clause)?;
    Ok(bq_clause_stage(has_t, step_pos, has_pgx, mach))
}
fn null_test_arg(n: *mut PgNode) -> Result<Option<(u64, u64)>, SiftError> {
    if n.is_null() || pg_fields::tag(n.cast_const()) != TAG_NULLTEST {
        return Ok(None);
    }
    let nf = native_ast::null_test(n.cast_const());
    if ((nf >> 8) & 1) != 0 {
        return Ok(None);
    }
    let arg = pg_fields::strip((native_ast::null_arg(n.cast_const())) as *const _);
    Ok(Some((nf & 0xff, (arg) as usize as u64)))
}
pub fn eval_null_test(guard: u64, params: u64) -> Result<Option<bool>, SiftError> {
    let Some((tt, arg)) = null_test_arg(guard as usize as *mut PgNode)? else {
        return Ok(None);
    };
    let tag = pg_fields::tag(arg as *const _);
    if tag == TAG_CONST {
        let isnull = (pg_fields::const_info(arg as *const _) >> 32) != 0;
        return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, isnull)));
    }
    if tag == TAG_PARAM && (native_ast::param(arg as *const _) & 0xff) == PARAM_EXTERN {
        let res = ast::param_or_const_value(arg, 0, params, 0)?;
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
    let n = pg_fields::length(vars.cast_const()) as i64;
    for i in 0..n {
        let v = pg_fields::nth(vars.cast_const(), i).cast::<PgNode>();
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
fn bq_uncast(quals: *mut PgList) -> Result<u64, SiftError> {
    let n = pg_fields::length(quals.cast_const()) as i64;
    let mut kept = Vec::new();
    for i in 0..n {
        let q = native_ast::nth(quals.cast_const(), i);
        if !tree_reads_raising(q)? {
            kept.push(q);
        }
    }
    if (kept.len() as i64) < n {
        pg_list(&kept)
    } else {
        Ok(0)
    }
}
pub fn pgqual_prepare_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (cx, ps, quals, ordered) = (
        r.subject,
        r.input,
        r.context as usize as *mut PgList,
        r.mode != 0,
    );
    let old = crate::plan::host::pg::switch(cx as usize as *mut PgNode);
    let n = pg_fields::length(quals.cast_const()) as i64;
    let mut xq = Vec::new();
    for i in 0..n {
        let cl = native_ast::nth(quals.cast_const(), i);
        if pgexpr_exec(cl)? {
            xq.push(cl);
        }
    }
    let mut x = ptr::null_mut();
    if !xq.is_empty() {
        let target = if ordered {
            (quals).cast::<c_void>()
        } else {
            (pg_list(&xq)? as usize as *mut PgNode).cast()
        };
        let (e, vars) = pgqual_conj(target.cast())?;
        x = pgqual_open_expr(cx, ps, e.cast(), vars)?;
    }
    let _ = crate::plan::host::pg::switch(old);
    r.out[0] = (x.cast::<c_void>()) as usize as u64;
    Ok(())
}
pub fn bq_plan_stage_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (root, in_ptr, clause) = (r.subject, r.input, r.context);
        let mut sc = *(in_ptr as usize as *const CSiftAggInput);
        let has_text = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
        let has_pgx = !has_text && pgexpr_exec(clause)?;
        let step_pos = !has_text && !has_pgx && bq_step(clause)? > 0;
        let mach = !has_text && !has_pgx && bq_machine_runs(in_ptr, clause)?;
        let pg_ok = !has_text && !mach && pgqual_plan_ok(root, in_ptr, clause)?;
        r.out[0] = i64::from(bq_plan_stage(has_text, has_pgx, pg_ok, step_pos, mach)) as u64;
    }
    Ok(())
}
pub fn bq_vx_stable_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (in_ptr, quals) = (r.subject, r.input as usize as *mut PgList);
    let n = pg_fields::length(quals.cast_const()) as i64;
    let mut mach = Vec::new();
    for i in 0..n {
        let cl = native_ast::nth(quals.cast_const(), i);
        if bq_clause_stage_impl(in_ptr, cl)? == SIFT_BQ_VX {
            mach.push(cl);
        }
    }
    if mach.is_empty() {
        r.out[0] = 1;
    } else {
        let cur = executor::current_context();
        let tr = crate::plan::host::pg::small_context(
            cur as usize as *mut PgNode,
            c"sift batch qual stage probe".as_ptr().cast_mut().cast(),
        )?;
        let ok = crate::plan::s1::qual::machine_eligible(tr, pg_list(&mach)?, in_ptr, 1)? != 0;
        let _ = crate::plan::host::pg::delete_context(tr as usize as *mut PgNode)?;
        r.out[0] = u64::from(ok);
    }
    Ok(())
}
pub fn bq_runs_pg_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (in_ptr, clause) = (r.subject, r.input);
        let mut sc = *(in_ptr as usize as *const CSiftAggInput);
        let has_t = bq_text_slot((&raw mut sc).cast(), clause, ptr::null_mut())? >= 0;
        r.out[0] = u64::from(!has_t && (pgexpr_exec(clause)? || !bq_machine_runs(in_ptr, clause)?));
    }
    Ok(())
}
pub fn bq_pg_clauses_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (ix, vqual) = (
        r.subject as usize as *mut PgNode,
        r.input as usize as *mut PgList,
    );
    if vqual.is_null() {
        r.out[0] = 0;
        return Ok(());
    }
    let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
    let in_ptr = (&raw mut inp).cast::<c_void>();
    let _ = crate::plan::s1::qual::input_init_info(ix, in_ptr.cast())?;
    let n = pg_fields::length(vqual.cast_const()) as i64;
    let mut pg = Vec::new();
    for i in 0..n {
        let c = native_ast::nth(vqual.cast_const(), i);
        let mut sc = inp;
        let has_t = bq_text_slot((&raw mut sc).cast(), c, ptr::null_mut())? >= 0;
        if !has_t && (pgexpr_exec(c)? || !bq_machine_runs((in_ptr) as usize as u64, c)?) {
            pg.push(c);
        }
    }
    r.out[0] = pg_list(&pg)?;
    Ok(())
}
pub fn bq_open_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let prep = if r.callback != 0 {
            (*(r.callback as usize as *const CSiftAggExec)).qual.cast()
        } else {
            ptr::null_mut()
        };
        r.out[0] = (bq_open(
            r.subject as usize as *mut PgNode,
            r.input,
            r.context as usize as *mut PgNode,
            r.target as usize as *mut PgNode,
            r.data as usize as *mut PgNode,
            prep,
            r.mode != 0,
        )?
        .cast::<c_void>()) as usize as u64;
    }
    Ok(())
}
pub fn bq_open_uncast_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let u = bq_uncast(r.input as usize as *mut PgList)?;
        if u == 0 {
            r.out[0] = 0;
        } else {
            let prep = if r.callback != 0 {
                (*(r.callback as usize as *const CSiftAggExec))
                    .qual_uncast
                    .cast()
            } else {
                ptr::null_mut()
            };
            let bq = bq_open(
                r.subject as usize as *mut PgNode,
                u,
                r.context as usize as *mut PgNode,
                r.target as usize as *mut PgNode,
                r.data as usize as *mut PgNode,
                prep,
                r.mode != 0,
            )?;
            let _ = ast::free_list(u as usize as *mut PgNode)?;
            r.out[0] = (bq.cast::<c_void>()) as usize as u64;
        }
    }
    Ok(())
}
pub fn bq_limit_text_pruning_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let bq = &mut *(r.subject as usize as *mut RustBq);
        bq.first_unsafe = r.mode as c_int;
        bq.end_unsafe = r.detail as c_int;
    }
    Ok(())
}
pub fn bq_text_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        if r.subject == 0 {
            r.out[0] = 0;
            return Ok(());
        }
        let (bq, next) = (
            &*(r.subject as usize as *const RustBq),
            &mut *(r.input as usize as *mut c_int),
        );
        while (*next as usize) < bq.texts.len() {
            let t = &bq.texts[*next as usize];
            *next += 1;
            if t.clause_index < bq.first_unsafe || t.clause_index >= bq.end_unsafe {
                let att =
                    (*(bq.in_ptr as usize as *const CSiftAggInput)).col[t.slot as usize].attno;
                core::ptr::write_unaligned(r.context as usize as *mut i16, att);
                r.out[0] = t.q_ptr;
                return Ok(());
            }
        }
        r.out[0] = 0;
    }
    Ok(())
}
pub fn qual_private_strategy_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let neg = native_ast::negator((r.subject) as u32)? as u32;
    r.out[0] = if neg != 0 {
        let st = native_ast::strategy(u32::from(neg), (r.input) as u32)? as i32;
        i64::from(qual_private_strategy(st)) as u64
    } else {
        0
    };
    Ok(())
}
pub fn qual_like_exact_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let ci = pg_fields::const_info((r.subject) as *const _);
        if (ci >> 32) != 0 || ast::pg_layout()? == 0 {
            r.out[0] = 0;
            return Ok(());
        }
        let cv = ast::const_value(r.subject as usize as *mut PgNode)?;
        let dt = executor::packed_bytes(cv)?;
        let bytes = crate::guard::opt_slice(dt.0 as usize as *const u8, dt.1 as usize);
        r.out[0] = u64::from(qual_like_exact_bytes(bytes));
    }
    Ok(())
}
pub fn qual_scankeys_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (ps, jsonqual, index, quals, extra) = (
            r.subject,
            r.input,
            r.context as usize as *mut PgNode,
            r.target as usize as *mut PgList,
            r.mode,
        );
        let outp = r.data as usize as *const u64;
        let n = pg_fields::length(quals.cast_const()) as i64;
        let (mut std_l, mut own_l) = (Vec::new(), Vec::new());
        for i in 0..n {
            let q = pg_fields::nth(quals.cast_const(), i).cast::<PgNode>();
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
                    own_l.push(q.cast::<c_void>());
                    continue;
                }
            }
            std_l.push((q) as usize as u64);
        }
        let njq = pg_fields::length(jsonqual as *const _) as i64;
        let cap_extra = own_l.len() as i64 + njq + extra;
        let built = crate::plan::s1::qual::build_scan_keys(
            ps as usize as *mut PgNode,
            index,
            pg_list(&std_l)? as usize as *mut PgNode,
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
                ps,
                index,
                op.cast(),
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
        let nkeys_ptr = {
            core::ptr::write_unaligned(*outp as usize as *mut u64, dst_keys);
            let np = *outp.add(1);
            *(np as usize as *mut c_int) = at;
            core::ptr::write_unaligned(*outp.add(2) as usize as *mut u64, dst_rt);
            *(*outp.add(3) as usize as *mut c_int) = nrt;
            np
        };
        let reloid = crate::plan::s1::qual::relation_info(index)?;
        let mut jio = S1Io::handles([])
            .word(0, jsonqual)
            .word(1, reloid)
            .word(2, dst_keys)
            .word(3, nkeys_ptr);
        eval::json_append_scankeys_entry(&mut jio)?;
    }
    Ok(())
}
pub fn qual_eval_null_test_entry(r: &mut S1Io) -> Result<(), SiftError> {
    if let Some(res) = eval_null_test(r.subject, r.input)? {
        r.out[0] = 1;
        r.out[1] = u64::from(res);
    }
    Ok(())
}
pub fn qual_optional_param_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let cl = r.subject as usize as *mut PgNode;
    if pg_fields::tag(cl.cast_const()) != TAG_BOOLEXPR
        || native_ast::bool_kind(cl.cast_const()) != OR_EXPR
    {
        return Ok(());
    }
    let args = native_ast::bool_args(cl.cast_const()) as usize as *mut PgList;
    if pg_fields::length(args.cast_const()) != 2 {
        return Ok(());
    }
    let (a, b) = (
        native_ast::nth(args.cast_const(), 0),
        native_ast::nth(args.cast_const(), 1),
    );
    let is_p = |x: u64| -> Result<bool, SiftError> {
        Ok(
            matches!(null_test_arg(x as usize as *mut PgNode)?, Some((_, arg)) if pg_fields::tag(arg as *const _) == TAG_PARAM && (native_ast::param(arg as *const _) & 0xff) == PARAM_EXTERN),
        )
    };
    if is_p(a)? {
        r.out[0] = b;
        r.out[1] = a;
    } else if is_p(b)? {
        r.out[0] = a;
        r.out[1] = b;
    }
    Ok(())
}
pub fn qual_plan_optional_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        if r.input == 0 {
            return Ok(());
        }
        let spec = &*(r.subject as usize as *const CSiftAggSpec);
        let host = S1QualPipeHost {
            cx: 0,
            bq: ptr::null_mut(),
            prepared: ptr::null_mut(),
            index: r.input,
            spec: ptr::null_mut(),
            allow_ext_where: false,
            root: 0,
            relid: 0,
            params: 0,
            split_in: 0,
            split_out: 0,
        };
        if let Some((extra, out, pn)) =
            run_plan_optional(&host, (spec.vqual) as usize as u64, spec.vqual_prune_n)?
        {
            let cp = ast::copy_list(spec.indexqual.cast())?;
            r.out[0] = 1;
            r.out[1] = (ast::concat(cp, pg_list(&extra)? as usize as *mut PgNode)?) as usize as u64;
            r.out[2] = pg_list(&out)?;
            r.out[3] = pn as u32 as u64;
        }
    }
    Ok(())
}
pub fn qual_specialize_optional_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let spec = &mut *(r.subject as usize as *mut CSiftAggSpec);
        let host = S1QualPipeHost {
            cx: 0,
            bq: ptr::null_mut(),
            prepared: ptr::null_mut(),
            index: r.input,
            spec: r.subject as usize as *mut CSiftAggSpec,
            allow_ext_where: r.mode != 0,
            root: 0,
            relid: 0,
            params: 0,
            split_in: 0,
            split_out: 0,
        };
        if let Some((out, pn)) = run_specialize_optional(
            &host,
            (spec.vqual) as usize as u64,
            spec.vqual_prune_n,
            r.input != 0,
        )? {
            spec.vqual = (pg_list(&out)? as usize as *mut PgNode).cast();
            spec.vqual_prune_n = pn;
            r.out[0] = 1;
        }
    }
    Ok(())
}
pub fn split_quals_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let _ =
        crate::plan::s1::qual::set_aggsplitquals_text_fields(r.callback as usize as *mut PgNode)?;
    let host = S1QualPipeHost {
        cx: r.subject,
        bq: ptr::null_mut(),
        prepared: ptr::null_mut(),
        index: 0,
        spec: ptr::null_mut(),
        allow_ext_where: false,
        root: r.input,
        relid: r.mode as u64,
        params: r.target,
        split_in: r.data,
        split_out: r.callback,
    };
    r.out[0] = u64::from(run_split_quals(&host, r.context)?);
    Ok(())
}
pub fn split_quals_columns_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (in_ptr, sq) = (r.subject as usize as *mut PgNode, r.input);
    let txt = crate::plan::s1::qual::aggsplitquals_text(sq)?.cast::<PgList>();
    let n = pg_fields::length(txt.cast_const()) as i64;
    for i in 0..n {
        let vars = ast::var_clause(pg_fields::nth(txt.cast_const(), i), 0)?.cast::<PgList>();
        for vi in 0..(pg_fields::length(vars.cast_const()) as i64) {
            if (crate::plan::s1::qual::input_add_text(
                in_ptr,
                pg_fields::nth(vars.cast_const(), vi),
            )? as i64 as i32)
                < 0
            {
                return Err(SiftError::invalid(
                    "the source decodes the text columns of its quals",
                ));
            }
        }
    }
    Ok(())
}
pub fn source_over_quals_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (cx, inner, in_ptr, sq) = (
            r.subject as usize as *mut PgNode,
            r.input,
            r.context as usize as *mut PgNode,
            r.target,
        );
        let txt = crate::plan::s1::qual::aggsplitquals_text(sq)?;
        if txt.is_null() {
            r.out[0] = inner;
            return Ok(());
        }
        let rs_raw = Box::into_raw(Box::new(RustQualSource {
            bq: ptr::null_mut(),
            inp: *in_ptr.cast::<CSiftAggInput>(),
            held: sift_pg_base::zero::FromZeros::new_zeroed(),
            sel: sift_pg_base::zero::FromZeros::new_zeroed(),
            mask: [0u64; SIFT_VEC_WORDS],
        }));
        let _ = crate::plan::host::pg::own(
            cx,
            rs_raw.cast(),
            (drop_qual_source as *const ()).cast_mut().cast(),
        )?;
        let wrapped = crate::plan::s1::qual::wrap_filtered_source(
            cx,
            inner as usize as *mut PgNode,
            rs_raw.cast(),
        )?;
        let rs = &mut *rs_raw;
        let bq = bq_open(
            cx,
            (txt) as usize as u64,
            (&raw const rs.inp).cast_mut().cast(),
            wrapped.1,
            rs_raw.cast(),
            ptr::null_mut(),
            false,
        )?;
        rs.bq = bq;
        r.out[0] = (wrapped.0) as usize as u64;
    }
    Ok(())
}
pub fn residual_next_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        if crate::plan::s1::qual::join_exec(
            r.subject as usize as *mut PgNode,
            r.context as usize as *mut PgNode,
        )? == 0
        {
            r.out[0] = 0;
            return Ok(());
        }
        let rs = &mut *(r.input as usize as *mut RustQualSource);
        let out = &mut *(r.context as usize as *mut CSiftAggBatchHead);
        for i in 0..(rs.inp.ncols as usize) {
            rs.held[i] = *out.col.add(i);
        }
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
        let rs = &*(r.subject as usize as *const RustQualSource);
        let att = r.mode as i16;
        for i in 0..(rs.inp.ncols as usize) {
            if rs.inp.col[i].attno == att {
                r.out[0] = ((&raw const rs.held[i]).cast_mut().cast::<c_void>()) as usize as u64;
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
        crate::plan::s1::qual::text_qual_of(in_ptr, clause as usize as *mut PgNode, tq_out)? as i64
            as c_int,
    )
}
pub fn pgqual_plan_ok_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(pgqual_plan_ok(r.subject, r.input, r.context)?);
    Ok(())
}
pub fn bq_plan_ok_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(bq_plan_ok(r.subject, r.input, r.context)?);
    Ok(())
}
pub fn bq_step_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = bq_step(r.subject)? as u64;
    Ok(())
}
pub fn bq_clause_stage_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = i64::from(bq_clause_stage_impl(r.subject, r.input)?) as u64;
    Ok(())
}
pub fn bq_uncast_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = bq_uncast(r.subject as usize as *mut PgList)?;
    Ok(())
}
pub fn bq_filter_entry(r: &mut S1Io) -> Result<(), SiftError> {
    bq_filter(
        r.subject as usize as *mut RustBq,
        r.input as usize as *mut CSiftBatchSel,
    )?;
    Ok(())
}
