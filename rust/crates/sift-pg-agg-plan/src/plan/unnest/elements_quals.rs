use crate::hooks::{
    agg_class_of_oid, sift_col_numeric_key_exact, sift_rs_un_input_of_joins, sift_rs_un_numeric_cmp_op,
};
use crate::pg::{NodeOpt, opt_abi, planner_list, planner_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    F_JSONB_NE, INDEX_VAR, IS_NOT_NULL, JBV_NULL, SAGG_V_NONE, SAGG_V_NUMERIC, SIFT_AGG_ELEM_VATT,
    SIFT_ELEM_KIND_JNULL, ext_stream_mut,
};
use crate::plan::consts::{AGG_REFUSE_WHERE, F_JSONB_EQ, F_NUMERIC_JSONB, SAGG_E_EACH};
use crate::plan::host::unnest::ops::{set_bool_args, set_null_test_arg, set_operator, set_saop_lhs};
use crate::plan::pb::refuse;
use crate::plan::tail::key_push::sift_agg_distinct_tests;
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::elements::{col_late, elem_var};
use crate::plan::unnest::host::{
    TAG_BOOLEXPR, TAG_CONST, TAG_DISTINCTEXPR, TAG_FUNCEXPR, TAG_LIST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP,
    TAG_VAR, agg_type_native, cb_finish, expr_type, get_commutator, get_opcode, lappend, lappend_int, list_first,
    list_len, list_make1, list_make2, list_nth, list_ptrs, make_var, mcxt_current, mutator_recurse, node_inspect,
    pg_copy, requests, text_bytes_equal,
};
use crate::plan::unnest::host_plan::{pgexpr_renumber, pgexpr_vars};
use crate::plan::unnest::jsonb_seed::{each_kind_slot_inner, each_value_inner};
use crate::plan::unnest::late::late_where_plan_inner;
use crate::plan::unnest::path_filter::unnest_cmp_pred_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::json_type_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SCMP_EQ, SCMP_NE};
use sift_abi::pg::{FLOAT8OID, INT8OID, JSONBOID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
fn text_compares_bytes(n: NodeOpt<'_>, coll: u32) -> PlanResult<bool> {
    if agg_class_of_oid(expr_type(n)?) != SAGG_C_TEXT { Ok(true) } else { text_bytes_equal(coll) }
}
unsafe fn each_jnull_qual(
    p: &CAggPlan,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> PlanResult<Option<(c_int, u32, i32, u64)>> {
    let fn_id = get_opcode(op_node.u32s[0])?;
    if (fn_id != F_JSONB_EQ && fn_id != F_JSONB_NE) || list_len(op_node.child(0))? != 2 {
        return Ok(None);
    }
    let l = list_first(op_node.child(0))?.as_ptr();
    let r = list_nth(op_node.child(0), 1)?.as_ptr();
    let ln = node_inspect(unsafe { PgRef::from_raw(l) })?;
    let (cn, other) = if ln.tag == TAG_CONST { (ln, r) } else { (node_inspect(unsafe { PgRef::from_raw(r) })?, l) };
    if cn.tag != TAG_CONST || cn.i32s[2] != 0 || json_type_inner(cn.u64s[0])? != JBV_NULL {
        return Ok(None);
    }
    let k = unsafe { each_kind_slot_inner(p, PgRef::from_raw(other))? };
    if k < 0 {
        return Ok(None);
    }
    Ok(Some((k, INT8OID, if fn_id == F_JSONB_EQ { SCMP_EQ } else { SCMP_NE }, SIFT_ELEM_KIND_JNULL as u64)))
}
unsafe fn each_numeric_qual(
    p: &CAggPlan,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> PlanResult<Option<(c_int, u32, i32, u64)>> {
    unsafe {
        if p.is_table || p.xseed.is_null() || list_len(op_node.child(0))? != 2 {
            return Ok(None);
        }
        let el = ext_stream_mut(&mut *p.xseed, p.elem_stream);
        if el.r#fn != SAGG_E_EACH
            || el.col_type[1] != FLOAT8OID
            || (el.vread != SAGG_V_NONE && el.vread != SAGG_V_NUMERIC)
        {
            return Ok(None);
        }
        let l = list_first(op_node.child(0))?.as_ptr();
        let r = list_nth(op_node.child(0), 1)?.as_ptr();
        let ln = node_inspect(PgRef::from_raw(l))?;
        let rn = node_inspect(PgRef::from_raw(r))?;
        let swapped = ln.tag == TAG_CONST && rn.tag != TAG_CONST;
        let (lhs, cn) = if swapped { (r, ln) } else { (l, rn) };
        let mut cmp = 0u32;
        if cn.tag != TAG_CONST
            || cn.i32s[2] != 0
            || cn.u32s[0] != NUMERICOID
            || !sift_rs_un_numeric_cmp_op(get_opcode(op_node.u32s[0])?, swapped, &mut cmp)
        {
            return Ok(None);
        }
        let fe = node_inspect(PgRef::from_raw(lhs))?;
        if fe.tag != TAG_FUNCEXPR || fe.u32s[0] != F_NUMERIC_JSONB || list_len(fe.child(0))? != 1 {
            return Ok(None);
        }
        let vn = node_inspect(list_first(fe.child(0))?)?;
        let elem_relid = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.i32s[0];
        if vn.tag != TAG_VAR || vn.i32s[0] != elem_relid || vn.i32s[2] != 0 || vn.i32s[1] != 2 || vn.u32s[0] != JSONBOID
        {
            return Ok(None);
        }
        let exact = sift_col_numeric_key_exact(0, cn.u64s[0] as usize);
        let Some(ival) = exact.filter(|&key| key > -(1i64 << 52) && key < (1i64 << 52)) else { return Ok(None) };
        el.vread = SAGG_V_NUMERIC;
        Ok(Some((1, FLOAT8OID, cmp as i32, (ival as f64).to_bits())))
    }
}
pub unsafe fn elem_qual_inner<'un>(
    p: &mut CAggPlan,
    clause: NodeOpt<'un>,
    allow_param: bool,
) -> PlanResult<NodeOpt<'un>> {
    let cn = node_inspect(clause)?;
    unsafe {
        if cn.tag == TAG_OPEXPR {
            let test = match each_jnull_qual(p, &cn)? {
                Some(t) => Some(t),
                None => each_numeric_qual(p, &cn)?,
            };
            if let Some((slot, typ, op, value)) = test {
                let pred = unnest_cmp_pred_inner(slot, typ, op, value)?;
                if pred.is_some() {
                    return Ok(pred);
                }
            }
        }
        if cn.tag == TAG_DISTINCTEXPR {
            let tests = sift_agg_distinct_tests(opt_abi(clause))?;
            if let Some(tests) = tests {
                return elem_qual_inner(p, PgRef::from_raw(tests.as_ptr().cast()), allow_param);
            }
        }
        if cn.tag == TAG_BOOLEXPR {
            let q = pg_copy(clause)?.as_ptr();
            let mut args = ptr::null_mut();
            for item in list_ptrs(cn.ptrs[0].cast()) {
                let t = elem_qual_inner(p, PgRef::from_raw(item.cast()), allow_param)?.as_ptr();
                if t.is_null() {
                    return Ok(None);
                }
                args = lappend(args, t)?;
            }
            set_bool_args(sift_pg_base::pg::planner::live(q)?, planner_list(&args.cast()));
            return Ok(PgRef::from_raw(q));
        }
        if cn.tag == TAG_OPEXPR && list_len(cn.child(0))? == 2 {
            let q = pg_copy(clause)?.as_ptr();
            let qn = node_inspect(PgRef::from_raw(q))?;
            let mut l = list_first(qn.child(0))?.as_ptr();
            let mut r = list_nth(qn.child(0), 1)?.as_ptr();
            let mut opno = qn.u32s[0];
            let mut opfuncid = qn.u32s[1];
            if node_inspect(PgRef::from_raw(l))?.tag == TAG_CONST && node_inspect(PgRef::from_raw(r))?.tag != TAG_CONST
            {
                opno = get_commutator(opno)?;
                if opno == 0 {
                    return Ok(None);
                }
                opfuncid = get_opcode(opno)?;
                core::mem::swap(&mut l, &mut r);
            }
            let var = elem_var(p, PgRef::from_raw(l.cast()), true)?.as_ptr();
            if var.is_null()
                || node_inspect(PgRef::from_raw(r))?.tag != TAG_CONST
                || !text_compares_bytes(PgRef::from_raw(l.cast()), qn.u32s[3])?
            {
                return Ok(None);
            }
            set_operator(
                sift_pg_base::pg::planner::live(q)?,
                opno,
                opfuncid,
                planner_list(&(list_make2(var.cast(), r)?).cast()),
            );
            return Ok(PgRef::from_raw(q));
        }
        if cn.tag == TAG_SAOP && list_len(cn.child(0))? == 2 {
            let q = pg_copy(clause)?.as_ptr();
            let qn = node_inspect(PgRef::from_raw(q))?;
            let lhs = list_first(qn.child(0))?.as_ptr();
            let rhs = list_nth(qn.child(0), 1)?.as_ptr();
            let var = elem_var(p, PgRef::from_raw(lhs.cast()), true)?.as_ptr();
            if var.is_null() || !text_compares_bytes(PgRef::from_raw(lhs.cast()), qn.u32s[2])? {
                return Ok(None);
            }
            let rn = node_inspect(PgRef::from_raw(rhs))?;
            if rn.tag != TAG_CONST && !(allow_param && qn.i32s[0] != 0 && rn.tag == TAG_PARAM) {
                return Ok(None);
            }
            set_saop_lhs(sift_pg_base::pg::planner::live(q)?, planner_node(&var.cast()))?;
            return Ok(PgRef::from_raw(q));
        }
        if cn.tag == TAG_NULLTEST && cn.i32s[1] == 0 {
            let q = pg_copy(clause)?.as_ptr();
            let arg = cn.ptrs[0];
            let var = if each_value_inner(p, PgRef::from_raw(arg.cast_const().cast()))? {
                let k = each_kind_slot_inner(p, PgRef::from_raw(arg.cast()))?;
                if k < 0 {
                    return Ok(None);
                }
                make_var(INDEX_VAR as u32, SIFT_AGG_ELEM_VATT + k, INT8OID, -1, 0, 0)?.as_ptr().cast()
            } else {
                elem_var(p, PgRef::from_raw(arg.cast()), true)?.as_ptr()
            };
            if var.is_null() {
                return Ok(None);
            }
            set_null_test_arg(sift_pg_base::pg::planner::live(q)?, planner_node(&var.cast()));
            return Ok(PgRef::from_raw(q));
        }
        Ok(None)
    }
}
unsafe fn elem_cols_mut_node<'un>(n: NodeOpt<'un>, ctx: &mut CAggPlan) -> PlanResult<NodeOpt<'un>> {
    unsafe {
        if n.is_none() {
            return Ok(None);
        }
        let e = if node_inspect(n)?.tag == TAG_VAR { ptr::null_mut() } else { elem_var(ctx, n, false)?.as_ptr() };
        if !e.is_null() {
            let en = node_inspect(PgRef::from_raw(e.cast()))?;
            let relid = crate::plan::unnest::host::rel_paths(PgRef::from_raw(ctx.elem_rel.cast()))?.i32s[0] as u32;
            return make_var(relid, en.i32s[1], en.u32s[0], en.i32s[3], en.u32s[1], 0);
        }
        mutator_recurse(n.as_ptr().cast(), elem_cols_mut_cb, ptr::from_mut(ctx).cast()).map(|p| PgRef::from_raw(p))
    }
}
unsafe extern "C" fn elem_cols_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || elem_cols_mut_node(PgRef::from_raw(n.cast()), &mut *ctx.cast()).map(|p| p.as_ptr().cast()),
            n.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
unsafe fn elem_pg_step<'un>(p: &mut CAggPlan, clause: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    unsafe {
        let mut_clause = elem_cols_mut_node(clause, p)?;
        let mut r1 = requests::VectorExpr::default();
        r1.i32s[0] = 6;
        r1.arg0 = p.root.cast();
        r1.arg1 = mut_clause.as_ptr().cast();
        if r1.execute()?.u64s[0] == 0 {
            return Ok(None);
        }
        let mut r2 = requests::VectorExpr::default();
        r2.i32s[0] = 7;
        r2.arg0 = mut_clause.as_ptr().cast();
        if r2.execute()?.u64s[0] != 0 {
            return Ok(None);
        }
        let relid = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.i32s[0] as u32;
        let (vok, vars) = pgexpr_vars(mut_clause, relid, 0)?;
        if !vok || vars.is_none() {
            return Ok(None);
        }
        let mut ints = ptr::null_mut();
        for v_ptr in list_ptrs(vars.as_ptr().cast()) {
            let vn = node_inspect(PgRef::from_raw(v_ptr))?;
            let e_node = if vn.i32s[1] >= SIFT_AGG_ELEM_VATT {
                vn
            } else {
                let ev = elem_var(p, PgRef::from_raw(v_ptr.cast()), false)?.as_ptr();
                if ev.is_null() {
                    return Ok(None);
                }
                node_inspect(PgRef::from_raw(ev.cast()))?
            };
            if !agg_type_native(vn.u32s[0])? {
                return Ok(None);
            }
            ints = lappend_int(PgRef::from_raw(ints), e_node.i32s[1] - SIFT_AGG_ELEM_VATT)?.as_ptr();
            ints = lappend_int(PgRef::from_raw(ints), vn.u32s[0] as i32)?.as_ptr();
        }
        let renum = pgexpr_renumber(mut_clause, relid, 0, vars)?.as_ptr();
        list_make2(renum, ints).map(|p| p.cast()).map(|p| PgRef::from_raw(p))
    }
}
pub fn unnest_elem_clause_exec_inner(
    cx: Option<sift_pg_base::pg::McxtRef<'_>>,
    qual: NodeOpt<'_>,
    params: Option<PgRef<'_, sift_pg_sys::pg::ParamListInfoData>>,
    estate: Option<PgRef<'_, sift_pg_sys::pg::EState>>,
    allow_unbound: bool,
) -> Result<Option<(CSiftClause, [c_int; SIFT_AGG_MAX_FCOLS], c_int)>, SiftError> {
    let mut clause: CSiftClause = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut cols = [0; SIFT_AGG_MAX_FCOLS];
    let mut tmp: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
    use crate::plan::qual::clause::{ParamSource, bind_clause};
    use sift_pg_base::pg::{McxtOps, McxtRef, borrow::PgListRef};
    let source = ParamSource::Executor { params, estate, allow_unbound };
    let cx = match cx {
        Some(cx) => cx,
        None => unsafe { McxtRef::from_raw(mcxt_current()?.as_ptr()) },
    };
    let quals = unsafe { PgListRef::from_raw(list_make1(qual.as_ptr())?.cast()) };
    if !bind_clause(source, cx, quals, &mut tmp, &mut clause)? {
        return Ok(None);
    }
    for (slot, field) in cols[..tmp.nfcols as usize].iter_mut().zip(&tmp.fcol) {
        *slot = field.attno - SIFT_AGG_ELEM_VATT;
    }
    Ok(Some((clause, cols, tmp.nfcols)))
}
unsafe fn elem_native_step<'un>(p: &mut CAggPlan, clause: NodeOpt<'un>, late: &mut bool) -> PlanResult<NodeOpt<'un>> {
    unsafe {
        let q = elem_qual_inner(p, clause, false)?;
        if q.is_none() {
            return Ok(None);
        }
        let Some((_, col, nvec)) = unnest_elem_clause_exec_inner(None, q, None, None, false)? else { return Ok(None) };
        for i in 0..nvec as usize {
            *late |= col_late(p, col[i])?;
        }
        Ok(q)
    }
}
fn agg_refused_elem(p: &CAggPlan, detail: &str) -> PlanResult<bool> {
    if refuse::arms_noted() {
        let tuples = p.inputs().base.map_or(0.0, |rel| rel.tuples());
        refuse::arm_refused_rs("single", AGG_REFUSE_WHERE, Some(detail), false, tuples)?;
    }
    Ok(false)
}
pub unsafe fn unnest_elem_quals_inner(p: &mut CAggPlan) -> PlanResult<bool> {
    unsafe {
        let Some(elem) = PgRef::<sift_pg_sys::pg::RelOptInfo>::from_raw(p.elem_rel.cast()) else { return Ok(true) };
        let ordered = quals_in_order_inner(p.inputs().planner, elem.baserestrictinfo())?;
        let mut steps = ptr::null_mut();
        let mut late = false;
        let mut pg = false;
        for (ri, clause) in ordered {
            let cl = clause.as_ptr();
            let cln = node_inspect(PgRef::from_raw(cl.cast_const().cast()))?;
            if cln.tag == TAG_NULLTEST
                && cln.i32s[0] == IS_NOT_NULL
                && cln.i32s[1] == 0
                && each_value_inner(p, cln.child(0))?
            {
                continue;
            }
            let mut q = if ri.pseudoconstant() {
                ptr::null_mut()
            } else {
                elem_native_step(p, PgRef::from_raw(cl.cast()), &mut late)?.as_ptr()
            };
            if q.is_null() {
                if !ri.pseudoconstant() {
                    q = elem_pg_step(p, PgRef::from_raw(cl.cast()))?.as_ptr();
                }
                if q.is_null() {
                    return agg_refused_elem(
                        p,
                        "a condition of the elements of the lateral function is not one the scan tests: a comparison of their columns with constants, or of the value of jsonb_each with 'null'::jsonb",
                    );
                }
            }
            pg |= node_inspect(PgRef::from_raw(q.cast()))?.tag == TAG_LIST;
            steps = lappend(steps, q.cast())?;
        }
        if late && (pg || !p.xseed.as_ref().map_or(true, sift_rs_un_input_of_joins)) {
            return agg_refused_elem(
                p,
                "a condition of the elements reads a cast of their value that can raise, beside a condition PostgreSQL evaluates or a join that drops elements first",
            );
        }
        (*p.xseed).elem_where = steps.cast();
        (*p.xseed).late_where = if late { late_where_plan_inner(p)?.as_ptr().cast() } else { ptr::null_mut() };
        Ok(true)
    }
}
