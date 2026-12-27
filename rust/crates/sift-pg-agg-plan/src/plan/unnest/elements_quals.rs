//! Submodule split from `unnest_a.rs`.

use crate::hooks::agg_class_of_oid;
use crate::hooks::sift_col_numeric_key_exact;
use crate::hooks::{sift_rs_un_input_of_joins, sift_rs_un_numeric_cmp_op};
use crate::plan::abi::unnest::{
    F_JSONB_NE, INDEX_VAR, IS_NOT_NULL, JBV_NULL, SAGG_V_NONE, SAGG_V_NUMERIC, SIFT_AGG_ELEM_VATT,
    SIFT_ELEM_KIND_JNULL, ext_stream_mut,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{AGG_REFUSE_WHERE, F_JSONB_EQ, F_NUMERIC_JSONB, SAGG_E_EACH};
use crate::plan::unnest::elements::{col_late, elem_var};
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_DISTINCTEXPR as TAG_DISTINCTEXPR, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR,
    UNNEST_TAG_LIST as TAG_LIST, UNNEST_TAG_NULLTEST as TAG_NULLTEST,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_SAOP as TAG_SAOP,
    UNNEST_TAG_VAR as TAG_VAR, agg_type_native, ast_set_lhs, cb_finish, expr_type, get_commutator,
    get_opcode, lappend, lappend_int, list_len, list_make1, list_make2, list_nth, make_var,
    mcxt_current, mutator_recurse, node_inspect, pg_copy, text_bytes_equal,
};
use crate::plan::unnest::host_plan::{agg_plan_view, pgexpr_renumber, pgexpr_vars, rel_info};
use crate::plan::unnest::jsonb_seed::{each_kind_slot_inner, each_value_inner};
use crate::plan::unnest::late::late_where_plan_inner;
use crate::plan::unnest::path_filter::unnest_cmp_pred_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::recordset::json_type_inner;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SCMP_EQ, SCMP_NE};
use sift_abi::pg::{FLOAT8OID, INT8OID, JSONBOID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_FCOLS};
use sift_pg_agg_abi::core_filter_eval::CSiftClause;

fn text_compares_bytes(n: *const c_void, coll: u32) -> Result<bool, SiftError> {
    if agg_class_of_oid(expr_type(n)?) != SAGG_C_TEXT {
        Ok(true)
    } else {
        text_bytes_equal(coll)
    }
}

unsafe fn each_kind_var(p: *mut c_void, n: *const c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: `p` is valid `AggPlan`.
    let k = unsafe { each_kind_slot_inner(p, n)? };
    if k < 0 {
        Ok(ptr::null_mut())
    } else {
        make_var(INDEX_VAR as u32, SIFT_AGG_ELEM_VATT + k, INT8OID, -1, 0, 0)
    }
}

unsafe fn each_jnull_qual(
    p: *mut c_void,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> Result<*mut c_void, SiftError> {
    let fn_id = get_opcode(op_node.u32s[0])?;
    if (fn_id != F_JSONB_EQ && fn_id != F_JSONB_NE) || list_len(op_node.ptrs[0])? != 2 {
        return Ok(ptr::null_mut());
    }
    let l = list_nth(op_node.ptrs[0], 0)?;
    let r = list_nth(op_node.ptrs[0], 1)?;
    let ln = node_inspect(l)?;
    let (cn, other) = if ln.tag == TAG_CONST {
        (ln, r)
    } else {
        (node_inspect(r)?, l)
    };
    if cn.tag != TAG_CONST || cn.i32s[2] != 0 || json_type_inner(cn.u64s[0])? != JBV_NULL {
        return Ok(ptr::null_mut());
    }
    // SAFETY: `p` is valid.
    let k = unsafe { each_kind_slot_inner(p, other)? };
    if k < 0 {
        return Ok(ptr::null_mut());
    }
    unnest_cmp_pred_inner(
        k,
        INT8OID,
        if fn_id == F_JSONB_EQ {
            SCMP_EQ
        } else {
            SCMP_NE
        },
        SIFT_ELEM_KIND_JNULL as u64,
    )
}

unsafe fn each_numeric_qual(
    p: *mut c_void,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
) -> Result<*mut c_void, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        if *pv.is_table || (*pv.xseed).is_null() || list_len(op_node.ptrs[0])? != 2 {
            return Ok(ptr::null_mut());
        }
        let el = ext_stream_mut(&mut *(*pv.xseed), *pv.elem_stream);
        if el.r#fn != SAGG_E_EACH
            || el.col_type[1] != FLOAT8OID
            || (el.vread != SAGG_V_NONE && el.vread != SAGG_V_NUMERIC)
        {
            return Ok(ptr::null_mut());
        }
        let l = list_nth(op_node.ptrs[0], 0)?;
        let r = list_nth(op_node.ptrs[0], 1)?;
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
        if fe.tag != TAG_FUNCEXPR || fe.u32s[0] != F_NUMERIC_JSONB || list_len(fe.ptrs[0])? != 1 {
            return Ok(ptr::null_mut());
        }
        let vn = node_inspect(list_nth(fe.ptrs[0], 0)?)?;
        let mut er = requests::RelationPaths::default();
        er.arg0 = *pv.elem_rel;
        let elem_relid = er.execute()?.i32s[0];
        if vn.tag != TAG_VAR
            || vn.i32s[0] != elem_relid
            || vn.i32s[2] != 0
            || vn.i32s[1] != 2
            || vn.u32s[0] != JSONBOID
        {
            return Ok(ptr::null_mut());
        }
        let mut ival = 0i64;
        if !sift_col_numeric_key_exact(0, cn.u64s[0] as usize, &mut ival)
            || ival <= -(1i64 << 52)
            || ival >= (1i64 << 52)
        {
            return Ok(ptr::null_mut());
        }
        el.vread = SAGG_V_NUMERIC;
        unnest_cmp_pred_inner(1, FLOAT8OID, cmp as i32, (ival as f64).to_bits())
    }
}

pub unsafe fn elem_qual_inner(
    p: *mut c_void,
    clause: *mut c_void,
    allow_param: bool,
) -> Result<*mut c_void, SiftError> {
    let cn = node_inspect(clause)?;
    // SAFETY: `p` is valid `AggPlan`.
    unsafe {
        if cn.tag == TAG_OPEXPR {
            let mut tests = each_jnull_qual(p, &cn)?;
            if tests.is_null() {
                tests = each_numeric_qual(p, &cn)?;
            }
            if !tests.is_null() {
                return Ok(tests);
            }
        }
        if cn.tag == TAG_DISTINCTEXPR {
            let mut dr = requests::PlanAction::default();
            dr.arg0 = clause;
            let tests = dr.execute(52)?.arg0;
            if !tests.is_null() {
                return elem_qual_inner(p, tests, allow_param);
            }
        }
        if cn.tag == TAG_BOOLEXPR {
            let q = pg_copy(clause)?;
            let mut args = ptr::null_mut();
            for i in 0..list_len(cn.ptrs[0])? {
                let t = elem_qual_inner(p, list_nth(cn.ptrs[0], i)?, allow_param)?;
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
        if cn.tag == TAG_OPEXPR && list_len(cn.ptrs[0])? == 2 {
            let q = pg_copy(clause)?;
            let qn = node_inspect(q)?;
            let mut l = list_nth(qn.ptrs[0], 0)?;
            let mut r = list_nth(qn.ptrs[0], 1)?;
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
            let var = elem_var(p, l, true)?;
            if var.is_null()
                || node_inspect(r)?.tag != TAG_CONST
                || !text_compares_bytes(l, qn.u32s[3])?
            {
                return Ok(ptr::null_mut());
            }
            let mut sr = requests::EditNode::default();
            sr.i32s[0] = 3;
            sr.arg0 = q;
            sr.u32s[0] = opno;
            sr.u32s[1] = opfuncid;
            sr.arg1 = list_make2(var, r)?;
            sr.execute(36)?;
            return Ok(q);
        }
        if cn.tag == TAG_SAOP && list_len(cn.ptrs[0])? == 2 {
            let q = pg_copy(clause)?;
            let qn = node_inspect(q)?;
            let lhs = list_nth(qn.ptrs[0], 0)?;
            let rhs = list_nth(qn.ptrs[0], 1)?;
            let var = elem_var(p, lhs, true)?;
            if var.is_null() || !text_compares_bytes(lhs, qn.u32s[2])? {
                return Ok(ptr::null_mut());
            }
            let rn = node_inspect(rhs)?;
            if rn.tag != TAG_CONST && !(allow_param && qn.i32s[0] != 0 && rn.tag == TAG_PARAM) {
                return Ok(ptr::null_mut());
            }
            ast_set_lhs(4, q, var)?;
            return Ok(q);
        }
        if cn.tag == TAG_NULLTEST && cn.i32s[1] == 0 {
            let q = pg_copy(clause)?;
            let arg = cn.ptrs[0];
            let var = if each_value_inner(p, arg)? {
                each_kind_var(p, arg)?
            } else {
                elem_var(p, arg, true)?
            };
            if var.is_null() {
                return Ok(ptr::null_mut());
            }
            ast_set_lhs(6, q, var)?;
            return Ok(q);
        }
        Ok(ptr::null_mut())
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_elem_qual`.
///
/// # Safety
/// `p` and `clause` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_elem_qual(
    p: *const c_void,
    clause: *mut c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: `p` is valid `AggPlan`.
        unsafe { elem_qual_inner(p.cast_mut(), clause, false) }
    })
}

unsafe extern "C" fn elem_cols_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut c_void, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `ctx` is `AggPlan *`.
        unsafe {
            let e = if node_inspect(n)?.tag == TAG_VAR {
                ptr::null_mut()
            } else {
                elem_var(ctx, n, false)?
            };
            if !e.is_null() {
                let en = node_inspect(e)?;
                let pv = agg_plan_view(ctx)?;
                let relid = rel_info(*pv.elem_rel)?.i32s[0] as u32;
                return make_var(relid, en.i32s[1], en.u32s[0], en.i32s[3], en.u32s[1], 0);
            }
            mutator_recurse(n, elem_cols_mut_cb as *mut c_void, ctx)
        }
    })();
    // SAFETY: `st` and `err` are valid C callback error slots.
    unsafe { cb_finish(res, n, st, err) }
}

unsafe fn elem_pg_step(p: *mut c_void, clause: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `elem_cols_mut_cb` uses `SIFT_HOST_TRY` leaves.
    let mut_clause = unsafe { elem_cols_mut_cb(clause, p, &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut r1 = requests::VectorExpr::default();
        r1.i32s[0] = 6;
        r1.arg0 = (*pv.root).cast();
        r1.arg1 = mut_clause;
        if r1.execute()?.u64s[0] == 0 {
            return Ok(ptr::null_mut());
        }
        let mut r2 = requests::VectorExpr::default();
        r2.i32s[0] = 7;
        r2.arg0 = mut_clause;
        if r2.execute()?.u64s[0] != 0 {
            return Ok(ptr::null_mut());
        }
        let mut er = requests::RelationPaths::default();
        er.arg0 = *pv.elem_rel;
        let relid = er.execute()?.i32s[0] as u32;
        let (vok, vars) = pgexpr_vars(mut_clause, relid, 0)?;
        if !vok || vars.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut ints = ptr::null_mut();
        for i in 0..list_len(vars)? {
            let v_ptr = list_nth(vars, i)?;
            let vn = node_inspect(v_ptr)?;
            let e_node = if vn.i32s[1] >= SIFT_AGG_ELEM_VATT {
                vn
            } else {
                let ev = elem_var(p, v_ptr, false)?;
                if ev.is_null() {
                    return Ok(ptr::null_mut());
                }
                node_inspect(ev)?
            };
            if !agg_type_native(vn.u32s[0])? {
                return Ok(ptr::null_mut());
            }
            ints = lappend_int(ints, e_node.i32s[1] - SIFT_AGG_ELEM_VATT)?;
            ints = lappend_int(ints, vn.u32s[0] as i32)?;
        }
        let renum = pgexpr_renumber(mut_clause, relid, 0, vars)?;
        list_make2(renum, ints)
    }
}

pub unsafe fn unnest_elem_clause_exec_inner(
    cx: *mut sift_abi::HostMemCtx,
    quals: *const c_void,
    params: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    allow_unbound: bool,
    out: *mut CSiftClause,
    col: *mut c_int,
    nvec: &mut c_int,
) -> Result<bool, SiftError> {
    // SAFETY: zero-initialized temporary `CSiftAggSpec`.
    unsafe {
        let mut tmp = core::mem::MaybeUninit::<CSiftAggSpec>::zeroed().assume_init();
        let mut r = requests::TupleExec::default();
        r.i32s[0] = 1;
        r.i32s[1] = i32::from(allow_unbound);
        r.arg0 = cx.cast();
        r.arg1 = quals.cast_mut();
        r.arg2 = (&raw mut tmp).cast();
        r.arg3 = params;
        r.arg4 = estate.cast();
        r.arg5 = out.cast();
        if r.execute()?.u64s[0] == 0 {
            return Ok(false);
        }
        for i in 0..tmp.nfcols as usize {
            *col.add(i) = tmp.fcol[i].attno - SIFT_AGG_ELEM_VATT;
        }
        *nvec = tmp.nfcols;
        Ok(true)
    }
}

unsafe fn elem_native_step(
    p: *mut c_void,
    clause: *mut c_void,
    late: &mut bool,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `p` is valid.
    unsafe {
        let q = elem_qual_inner(p, clause, false)?;
        if q.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut compiled = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
        let mut col = [0; SIFT_AGG_MAX_FCOLS];
        let mut nvec = 0;
        let cx = mcxt_current()?;
        if !unnest_elem_clause_exec_inner(
            cx,
            list_make1(q)?,
            ptr::null_mut(),
            ptr::null_mut(),
            false,
            &mut compiled,
            col.as_mut_ptr(),
            &mut nvec,
        )? {
            return Ok(ptr::null_mut());
        }
        for i in 0..nvec as usize {
            *late |= col_late(p, col[i])?;
        }
        Ok(q)
    }
}

fn agg_refused_elem(p: *mut c_void, detail: &CStr) -> Result<bool, SiftError> {
    let mut r0 = requests::PricePlan::default();
    r0.i32s[0] = 0;
    if r0.execute()?.u64s[0] != 0 {
        let pv = agg_plan_view(p)?;
        // SAFETY: `pv.rel` is valid.
        let tuples = unsafe {
            let mut rr = requests::RelationPaths::default();
            rr.arg0 = *pv.rel;
            rr.execute()?.f64s[1]
        };
        let mut r1 = requests::PricePlan::default();
        r1.i32s[0] = 1;
        r1.u32s[1] = AGG_REFUSE_WHERE;
        r1.arg0 = detail.as_ptr().cast_mut().cast();
        r1.arg1 = c"single".as_ptr().cast_mut().cast();
        r1.f64s[0] = tuples;
        r1.execute()?;
    }
    Ok(false)
}

pub unsafe fn unnest_elem_quals_inner(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        if (*pv.elem_rel).is_null() {
            return Ok(true);
        }
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.elem_rel;
        let br = rr.execute()?.arg3;
        let ordered = quals_in_order_inner(*pv.root, br)?;
        let mut steps = ptr::null_mut();
        let mut late = false;
        let mut pg = false;
        for i in 0..list_len(ordered)? {
            let ri = node_inspect(list_nth(ordered, i)?)?;
            let cl = ri.ptrs[0];
            let cln = node_inspect(cl)?;
            if cln.tag == TAG_NULLTEST
                && cln.i32s[0] == IS_NOT_NULL
                && cln.i32s[1] == 0
                && each_value_inner(p, cln.ptrs[0])?
            {
                continue;
            }
            let mut q = if ri.i32s[0] != 0 {
                ptr::null_mut()
            } else {
                elem_native_step(p, cl, &mut late)?
            };
            if q.is_null() {
                if ri.i32s[0] == 0 {
                    q = elem_pg_step(p, cl)?;
                }
                if q.is_null() {
                    return agg_refused_elem(
                        p,
                        c"a condition of the elements of the lateral function is not one the scan tests: a comparison of their columns with constants, or of the value of jsonb_each with 'null'::jsonb",
                    );
                }
            }
            pg |= node_inspect(q)?.tag == TAG_LIST;
            steps = lappend(steps, q)?;
        }
        if late && (pg || !sift_rs_un_input_of_joins(*pv.xseed)) {
            return agg_refused_elem(
                p,
                c"a condition of the elements reads a cast of their value that can raise, beside a condition PostgreSQL evaluates or a join that drops elements first",
            );
        }
        (*(*pv.xseed)).elem_where = steps;
        (*(*pv.xseed)).late_where = if late {
            late_where_plan_inner(p)?
        } else {
            ptr::null_mut()
        };
        Ok(true)
    }
}
