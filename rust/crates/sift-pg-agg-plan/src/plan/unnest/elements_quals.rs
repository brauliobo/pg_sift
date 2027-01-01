use crate::hooks::{
    agg_class_of_oid, sift_col_numeric_key_exact, sift_rs_un_input_of_joins, sift_rs_un_numeric_cmp_op,
};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    F_JSONB_NE, INDEX_VAR, IS_NOT_NULL, JBV_NULL, SAGG_V_NONE, SAGG_V_NUMERIC, SIFT_AGG_ELEM_VATT,
    SIFT_ELEM_KIND_JNULL, ext_stream_mut,
};
use crate::plan::consts::{AGG_REFUSE_WHERE, F_JSONB_EQ, F_NUMERIC_JSONB, SAGG_E_EACH};
use crate::plan::unnest::elements::{col_late, elem_var};
use crate::plan::unnest::host::{
    UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR, UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_DISTINCTEXPR as TAG_DISTINCTEXPR,
    UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_LIST as TAG_LIST, UNNEST_TAG_NULLTEST as TAG_NULLTEST,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_SAOP as TAG_SAOP,
    UNNEST_TAG_VAR as TAG_VAR, agg_type_native, ast_set_lhs, cb_finish, expr_type, get_commutator, get_opcode, lappend,
    lappend_int, list_first, list_len, list_make1, list_make2, list_nth, make_var, mcxt_current, mutator_recurse,
    node_inspect, pg_copy, requests, text_bytes_equal,
};
use crate::plan::unnest::host_plan::{pgexpr_renumber, pgexpr_vars};
use crate::plan::unnest::jsonb_seed::{each_kind_slot_inner, each_value_inner};
use crate::plan::unnest::late::late_where_plan_inner;
use crate::plan::unnest::path_filter::unnest_cmp_pred_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::json_type_inner;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SCMP_EQ, SCMP_NE};
use sift_abi::pg::{FLOAT8OID, INT8OID, JSONBOID, NUMERICOID};
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
fn text_compares_bytes(n: NodeOpt<'_>, coll: u32) -> Result<bool, SiftError> {
    if agg_class_of_oid(expr_type(n.as_ptr().cast())?) != SAGG_C_TEXT { Ok(true) } else { text_bytes_equal(coll) }
}
unsafe fn each_kind_var(p: &CAggPlan, n: NodeOpt<'_>) -> Result<*mut sift_pg_sys::pg::Expr, SiftError> {
    let k = unsafe { each_kind_slot_inner(p, n)? };
    if k < 0 {
        Ok(ptr::null_mut())
    } else {
        make_var(INDEX_VAR as u32, SIFT_AGG_ELEM_VATT + k, INT8OID, -1, 0, 0).map(|p| p.cast())
    }
}
unsafe fn each_jnull_qual(
    p: &CAggPlan,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> Result<*mut sift_pg_sys::pg::Expr, SiftError> {
    let fn_id = get_opcode(op_node.u32s[0])?;
    if (fn_id != F_JSONB_EQ && fn_id != F_JSONB_NE) || list_len(op_node.ptrs[0].cast())? != 2 {
        return Ok(ptr::null_mut());
    }
    let l = list_first(op_node.ptrs[0].cast())?;
    let r = list_nth(op_node.ptrs[0].cast(), 1)?;
    let ln = node_inspect(l)?;
    let (cn, other) = if ln.tag == TAG_CONST { (ln, r) } else { (node_inspect(r)?, l) };
    if cn.tag != TAG_CONST || cn.i32s[2] != 0 || json_type_inner(cn.u64s[0])? != JBV_NULL {
        return Ok(ptr::null_mut());
    }
    let k = unsafe { each_kind_slot_inner(p, PgRef::from_raw(other))? };
    if k < 0 {
        return Ok(ptr::null_mut());
    }
    unnest_cmp_pred_inner(k, INT8OID, if fn_id == F_JSONB_EQ { SCMP_EQ } else { SCMP_NE }, SIFT_ELEM_KIND_JNULL as u64)
        .map(|p| p.cast())
}
unsafe fn each_numeric_qual(
    p: &CAggPlan,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> Result<*mut sift_pg_sys::pg::Expr, SiftError> {
    unsafe {
        if p.is_table || p.xseed.is_null() || list_len(op_node.ptrs[0].cast())? != 2 {
            return Ok(ptr::null_mut());
        }
        let el = ext_stream_mut(&mut *p.xseed, p.elem_stream);
        if el.r#fn != SAGG_E_EACH
            || el.col_type[1] != FLOAT8OID
            || (el.vread != SAGG_V_NONE && el.vread != SAGG_V_NUMERIC)
        {
            return Ok(ptr::null_mut());
        }
        let l = list_first(op_node.ptrs[0].cast())?;
        let r = list_nth(op_node.ptrs[0].cast(), 1)?;
        let ln = node_inspect(l)?;
        let rn = node_inspect(r)?;
        let swapped = ln.tag == TAG_CONST && rn.tag != TAG_CONST;
        let (lhs, cn) = if swapped { (r, ln) } else { (l, rn) };
        let mut cmp = 0u32;
        if cn.tag != TAG_CONST
            || cn.i32s[2] != 0
            || cn.u32s[0] != NUMERICOID
            || !sift_rs_un_numeric_cmp_op(get_opcode(op_node.u32s[0])?, swapped, &mut cmp)
        {
            return Ok(ptr::null_mut());
        }
        let fe = node_inspect(lhs)?;
        if fe.tag != TAG_FUNCEXPR || fe.u32s[0] != F_NUMERIC_JSONB || list_len(fe.ptrs[0].cast())? != 1 {
            return Ok(ptr::null_mut());
        }
        let vn = node_inspect(list_first(fe.ptrs[0].cast())?)?;
        let elem_relid = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0];
        if vn.tag != TAG_VAR || vn.i32s[0] != elem_relid || vn.i32s[2] != 0 || vn.i32s[1] != 2 || vn.u32s[0] != JSONBOID
        {
            return Ok(ptr::null_mut());
        }
        let exact = sift_col_numeric_key_exact(0, cn.u64s[0] as usize);
        let Some(ival) = exact.filter(|&key| key > -(1i64 << 52) && key < (1i64 << 52)) else {
            return Ok(ptr::null_mut());
        };
        el.vread = SAGG_V_NUMERIC;
        unnest_cmp_pred_inner(1, FLOAT8OID, cmp as i32, (ival as f64).to_bits()).map(|p| p.cast())
    }
}
pub unsafe fn elem_qual_inner(
    p: &mut CAggPlan,
    clause: NodeOpt<'_>,
    allow_param: bool,
) -> Result<*mut PgNode, SiftError> {
    let cn = node_inspect(clause.as_ptr().cast())?;
    unsafe {
        if cn.tag == TAG_OPEXPR {
            let mut tests = each_jnull_qual(p, &cn)?;
            if tests.is_null() {
                tests = each_numeric_qual(p, &cn)?;
            }
            if !tests.is_null() {
                return Ok(tests.cast());
            }
        }
        if cn.tag == TAG_DISTINCTEXPR {
            let mut dr = requests::PlanAction::default();
            dr.arg0 = clause.as_ptr().cast();
            let tests = dr.execute(52)?.arg0;
            if !tests.is_null() {
                return elem_qual_inner(p, PgRef::from_raw(tests.cast()), allow_param);
            }
        }
        if cn.tag == TAG_BOOLEXPR {
            let q = pg_copy(clause.as_ptr().cast())?;
            let mut args = ptr::null_mut();
            for item in crate::plan::unnest::host::list_ptrs(cn.ptrs[0].cast()) {
                let t = elem_qual_inner(p, PgRef::from_raw(item.cast()), allow_param)?;
                if t.is_null() {
                    return Ok(ptr::null_mut());
                }
                args = lappend(args, t)?;
            }
            let mut sr = requests::EditNode::default();
            sr.i32s[0] = 5;
            sr.arg0 = q;
            sr.arg1 = args;
            sr.execute(36)?;
            return Ok(q);
        }
        if cn.tag == TAG_OPEXPR && list_len(cn.ptrs[0].cast())? == 2 {
            let q = pg_copy(clause.as_ptr().cast())?;
            let qn = node_inspect(q)?;
            let mut l = list_first(qn.ptrs[0].cast())?;
            let mut r = list_nth(qn.ptrs[0].cast(), 1)?;
            let mut opno = qn.u32s[0];
            let mut opfuncid = qn.u32s[1];
            if node_inspect(l)?.tag == TAG_CONST && node_inspect(r)?.tag != TAG_CONST {
                opno = get_commutator(opno)?;
                if opno == 0 {
                    return Ok(ptr::null_mut());
                }
                opfuncid = get_opcode(opno)?;
                core::mem::swap(&mut l, &mut r);
            }
            let var = elem_var(p, PgRef::from_raw(l.cast()), true)?;
            if var.is_null()
                || node_inspect(r)?.tag != TAG_CONST
                || !text_compares_bytes(PgRef::from_raw(l.cast()), qn.u32s[3])?
            {
                return Ok(ptr::null_mut());
            }
            let mut sr = requests::EditNode::default();
            sr.i32s[0] = 3;
            sr.arg0 = q;
            sr.u32s[0] = opno;
            sr.u32s[1] = opfuncid;
            sr.arg1 = list_make2(var.cast(), r)?;
            sr.execute(36)?;
            return Ok(q);
        }
        if cn.tag == TAG_SAOP && list_len(cn.ptrs[0].cast())? == 2 {
            let q = pg_copy(clause.as_ptr().cast())?;
            let qn = node_inspect(q)?;
            let lhs = list_first(qn.ptrs[0].cast())?;
            let rhs = list_nth(qn.ptrs[0].cast(), 1)?;
            let var = elem_var(p, PgRef::from_raw(lhs.cast()), true)?;
            if var.is_null() || !text_compares_bytes(PgRef::from_raw(lhs.cast()), qn.u32s[2])? {
                return Ok(ptr::null_mut());
            }
            let rn = node_inspect(rhs)?;
            if rn.tag != TAG_CONST && !(allow_param && qn.i32s[0] != 0 && rn.tag == TAG_PARAM) {
                return Ok(ptr::null_mut());
            }
            ast_set_lhs(4, q.cast(), var.cast())?;
            return Ok(q);
        }
        if cn.tag == TAG_NULLTEST && cn.i32s[1] == 0 {
            let q = pg_copy(clause.as_ptr().cast())?;
            let arg = cn.ptrs[0];
            let var = if each_value_inner(p, PgRef::from_raw(arg.cast_const().cast()))? {
                each_kind_var(p, PgRef::from_raw(arg.cast()))?
            } else {
                elem_var(p, PgRef::from_raw(arg.cast()), true)?
            };
            if var.is_null() {
                return Ok(ptr::null_mut());
            }
            ast_set_lhs(6, q.cast(), var.cast())?;
            return Ok(q);
        }
        Ok(ptr::null_mut())
    }
}
unsafe fn elem_cols_mut_node(n: NodeOpt<'_>, ctx: *mut CAggPlan) -> Result<*mut PgNode, SiftError> {
    unsafe {
        if n.is_none() {
            return Ok(ptr::null_mut());
        }
        let e = if node_inspect(n.as_ptr().cast())?.tag == TAG_VAR {
            ptr::null_mut()
        } else {
            elem_var(&mut *ctx, n, false)?
        };
        if !e.is_null() {
            let en = node_inspect(e.cast())?;
            let relid = crate::plan::unnest::host::rel_paths((*ctx).elem_rel.cast())?.i32s[0] as u32;
            return make_var(relid, en.i32s[1], en.u32s[0], en.i32s[3], en.u32s[1], 0);
        }
        mutator_recurse(n.as_ptr().cast(), (elem_cols_mut_cb as *mut u8).cast(), ctx.cast())
    }
}
unsafe extern "C" fn elem_cols_mut_cb(
    n: *mut PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(|| elem_cols_mut_node(PgRef::from_raw(n.cast()), ctx.cast()).map(|p| p.cast()), n.cast(), st, err)
    }
}
unsafe fn elem_pg_step(p: &mut CAggPlan, clause: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let mut_clause = elem_cols_mut_node(clause, p)?;
        let mut r1 = requests::VectorExpr::default();
        r1.i32s[0] = 6;
        r1.arg0 = p.root.cast();
        r1.arg1 = mut_clause.cast();
        if r1.execute()?.u64s[0] == 0 {
            return Ok(ptr::null_mut());
        }
        let mut r2 = requests::VectorExpr::default();
        r2.i32s[0] = 7;
        r2.arg0 = mut_clause.cast();
        if r2.execute()?.u64s[0] != 0 {
            return Ok(ptr::null_mut());
        }
        let relid = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0] as u32;
        let (vok, vars) = pgexpr_vars(PgRef::from_raw(mut_clause.cast_const().cast()), relid, 0)?;
        if !vok || vars.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut ints = ptr::null_mut();
        for v_ptr in crate::plan::unnest::host::list_ptrs(vars.cast()) {
            let vn = node_inspect(v_ptr)?;
            let e_node = if vn.i32s[1] >= SIFT_AGG_ELEM_VATT {
                vn
            } else {
                let ev = elem_var(p, PgRef::from_raw(v_ptr.cast()), false)?;
                if ev.is_null() {
                    return Ok(ptr::null_mut());
                }
                node_inspect(ev.cast())?
            };
            if !agg_type_native(vn.u32s[0])? {
                return Ok(ptr::null_mut());
            }
            ints = lappend_int(ints, e_node.i32s[1] - SIFT_AGG_ELEM_VATT)?;
            ints = lappend_int(ints, vn.u32s[0] as i32)?;
        }
        let renum = pgexpr_renumber(PgRef::from_raw(mut_clause.cast_const().cast()), relid, 0, PgRef::from_raw(vars))?;
        list_make2(renum, ints).map(|p| p.cast())
    }
}
pub fn unnest_elem_clause_exec_inner(
    cx: Option<sift_pg_base::pg::McxtRef<'_>>,
    quals: *const sift_abi::PgList,
    params: *mut PgNode,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    allow_unbound: bool,
) -> Result<Option<(CSiftClause, [c_int; SIFT_AGG_MAX_FCOLS], c_int)>, SiftError> {
    let mut clause: CSiftClause = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut cols = [0; SIFT_AGG_MAX_FCOLS];
    let mut tmp: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut r = requests::TupleExec::default();
    r.i32s[0] = 1;
    r.i32s[1] = i32::from(allow_unbound);
    r.arg0 = match cx {
        Some(cx) => cx.as_ptr(),
        None => mcxt_current()?,
    }
    .cast();
    r.arg1 = quals as *mut PgNode;
    r.arg2 = (&raw mut tmp).cast();
    r.arg3 = params;
    r.arg4 = estate.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    r.arg5 = (&raw mut clause).cast();
    if r.execute()?.u64s[0] == 0 {
        return Ok(None);
    }
    for (slot, field) in cols[..tmp.nfcols as usize].iter_mut().zip(&tmp.fcol) {
        *slot = field.attno - SIFT_AGG_ELEM_VATT;
    }
    Ok(Some((clause, cols, tmp.nfcols)))
}
unsafe fn elem_native_step(p: &mut CAggPlan, clause: NodeOpt<'_>, late: &mut bool) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let q = elem_qual_inner(p, clause, false)?;
        if q.is_null() {
            return Ok(ptr::null_mut());
        }
        let Some((_, col, nvec)) =
            unnest_elem_clause_exec_inner(None, list_make1(q)?.cast(), ptr::null_mut(), None, false)?
        else {
            return Ok(ptr::null_mut());
        };
        for i in 0..nvec as usize {
            *late |= col_late(p, col[i])?;
        }
        Ok(q.cast())
    }
}
fn agg_refused_elem(p: &CAggPlan, detail: &CStr) -> Result<bool, SiftError> {
    let mut r0 = requests::PricePlan::default();
    r0.i32s[0] = 0;
    if r0.execute()?.u64s[0] != 0 {
        let tuples = {
            let mut rr = requests::RelationPaths::default();
            rr.arg0 = p.rel.cast();
            rr.execute()?.f64s[1]
        };
        let mut r1 = requests::PricePlan::default();
        r1.i32s[0] = 1;
        r1.u32s[1] = AGG_REFUSE_WHERE;
        r1.arg0 = detail.as_ptr() as *mut PgNode;
        r1.arg1 = c"single".as_ptr() as *mut PgNode;
        r1.f64s[0] = tuples;
        r1.execute()?;
    }
    Ok(false)
}
pub unsafe fn unnest_elem_quals_inner(p: &mut CAggPlan) -> Result<bool, SiftError> {
    unsafe {
        if p.elem_rel.is_null() {
            return Ok(true);
        }
        let br = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.arg3;
        let ordered = quals_in_order_inner(p.root, br.cast())?;
        let mut steps = ptr::null_mut();
        let mut late = false;
        let mut pg = false;
        for item in crate::plan::unnest::host::list_ptrs(ordered.cast()) {
            let ri = node_inspect(item)?;
            let cl = ri.ptrs[0];
            let cln = node_inspect(cl.cast_const().cast())?;
            if cln.tag == TAG_NULLTEST
                && cln.i32s[0] == IS_NOT_NULL
                && cln.i32s[1] == 0
                && each_value_inner(p, PgRef::from_raw(cln.ptrs[0].cast_const().cast()))?
            {
                continue;
            }
            let mut q = if ri.i32s[0] != 0 {
                ptr::null_mut()
            } else {
                elem_native_step(p, PgRef::from_raw(cl.cast()), &mut late)?
            };
            if q.is_null() {
                if ri.i32s[0] == 0 {
                    q = elem_pg_step(p, PgRef::from_raw(cl.cast()))?;
                }
                if q.is_null() {
                    return agg_refused_elem(
                        p,
                        c"a condition of the elements of the lateral function is not one the scan tests: a comparison of their columns with constants, or of the value of jsonb_each with 'null'::jsonb",
                    );
                }
            }
            pg |= node_inspect(q.cast())?.tag == TAG_LIST;
            steps = lappend(steps, q.cast())?;
        }
        if late && (pg || !p.xseed.as_ref().map_or(true, sift_rs_un_input_of_joins)) {
            return agg_refused_elem(
                p,
                c"a condition of the elements reads a cast of their value that can raise, beside a condition PostgreSQL evaluates or a join that drops elements first",
            );
        }
        (*p.xseed).elem_where = steps.cast();
        (*p.xseed).late_where = if late { late_where_plan_inner(p)?.cast() } else { ptr::null_mut() };
        Ok(true)
    }
}
