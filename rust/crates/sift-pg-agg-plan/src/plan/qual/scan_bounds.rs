use crate::hooks::xtime_pair;
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggXElem;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    agg_plan_seed_fields, const_int_value, sift_agg_class, sift_agg_key_bin, sift_f4_datum_wide, strip_relabel_node,
};
use crate::plan::qual::scan_keys::*;
use crate::plan::qual::time_bounds::{
    CSiftTimeBound, sift_rs_tb_init_op, sift_rs_tb_peel_shift_date, sift_rs_tb_peel_shift_ts,
};
use crate::plan::unnest::rules::{
    SiftRsCellsMonthKeyOkArgs, sift_agg_table_elem_type, sift_rs_cells_month_key_ok, sift_rs_table_elems_seed_kind,
    sift_rs_two_i64_exact_f64,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{
    BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    INTERVALOID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as pg_sys;
use sift_plan_ir::agg2_time_bounds::TimeInterval;
fn tb_peel_shift<'a>(
    op_node: PgRef<'a, pg_sys::OpExpr>,
    params: Option<PgRef<'_, sift_abi::PgNode>>,
    ti: &mut TimeInterval,
) -> Result<Option<PgRef<'a, pg_sys::Node>>, SiftError> {
    let Some(op) = binary_operator(op_node) else {
        return Ok(None);
    };
    let fn_oid = if op.function != 0 {
        op.function
    } else {
        planner::pg_try(|| unsafe { sift_pg_agg_exec::abi::pg_sys::get_opcode(op.opno) })?
    };
    if ti.typ == DATEOID && (fn_oid == F_DATE_PLI || fn_oid == F_DATE_MII || fn_oid == F_INTEGER_PL_DATE) {
        let (base, dnode) = if fn_oid == F_INTEGER_PL_DATE { (op.right, op.left) } else { (op.left, op.right) };
        let Some((dt, dval)) = tb_eval_const(dnode, params) else {
            return Ok(None);
        };
        if dt != INT4OID || !sift_rs_tb_peel_shift_date(ti, dval as i32, fn_oid == F_DATE_MII) {
            return Ok(None);
        }
        return Ok(Some(base));
    }
    let ts_ok = ti.typ == TIMESTAMPOID
        && matches!(fn_oid, F_TIMESTAMP_PL_INTERVAL | F_TIMESTAMP_MI_INTERVAL | F_INTERVAL_PL_TIMESTAMP);
    let tz_ok = ti.typ == TIMESTAMPTZOID
        && matches!(fn_oid, F_TIMESTAMPTZ_PL_INTERVAL | F_TIMESTAMPTZ_MI_INTERVAL | F_INTERVAL_PL_TIMESTAMPTZ);
    if ts_ok || tz_ok {
        let iv_first = matches!(fn_oid, F_INTERVAL_PL_TIMESTAMP | F_INTERVAL_PL_TIMESTAMPTZ);
        let (base, dnode) = if iv_first { (op.right, op.left) } else { (op.left, op.right) };
        let Some((dt, dval)) = tb_eval_const(dnode, params) else {
            return Ok(None);
        };
        if dt != INTERVALOID {
            return Ok(None);
        }
        let Some((mo, dy, tm)) = planner::datum_get_interval(dval as u64)? else {
            return Ok(None);
        };
        let is_sub = matches!(fn_oid, F_TIMESTAMP_MI_INTERVAL | F_TIMESTAMPTZ_MI_INTERVAL);
        if !sift_rs_tb_peel_shift_ts(ti, mo, dy, tm, is_sub) {
            return Ok(None);
        }
        return Ok(Some(base));
    }
    Ok(None)
}
fn tb_peel_to_var(
    mut expr: PgRef<'_, pg_sys::Node>,
    relid: u32,
    params: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    ti: &mut TimeInterval,
) -> Result<Option<CSiftTimeBound>, SiftError> {
    for _ in 0..SIFT_TB_MAX_DEPTH {
        expr = strip_relabel_node(expr);
        if let Some(var) = expr.cast::<pg_sys::Var>() {
            let (varno, varattno, levelsup, vartype) =
                (var.varno() as u32, var.varattno(), var.varlevelsup(), var.vartype());
            if varno != relid
                || levelsup != 0
                || varattno <= 0
                || vartype != ti.typ
                || (ti.may_raise && ti.safe_lo > ti.safe_hi)
            {
                return Ok(None);
            }
            return Ok(Some(CSiftTimeBound {
                attno: c_int::from(varattno),
                vartype,
                empty: ti.empty,
                has_lo: !ti.empty && ti.has_lo,
                has_hi: !ti.empty && ti.has_hi,
                lo: ti.lo,
                hi: ti.hi,
                exact: ti.exact,
                tz_dependent: ti.tz_dependent,
                may_raise: ti.may_raise,
                safe_allow_inf: ti.safe_allow_inf,
                safe_lo: ti.safe_lo,
                safe_hi: ti.safe_hi,
            }));
        }
        let next = if let Some(fe) = expr.cast::<pg_sys::FuncExpr>() {
            let (fid, args) = (fe.funcid(), fe.args());
            if let Some(n) = tb_peel_trunc(fid, args, ti)? {
                n
            } else if let Some(n) = tb_peel_datebin(fid, args, params, ti)? {
                n
            } else if let Some(n) = tb_peel_cast(fid, args, ti)? {
                n
            } else {
                return Ok(None);
            }
        } else if let Some(op) = expr.cast::<pg_sys::OpExpr>() {
            let Some(n) = tb_peel_shift(op, params, ti)? else {
                return Ok(None);
            };
            n
        } else {
            return Ok(None);
        };
        expr = next;
    }
    Ok(None)
}
fn time_bound_of_impl(
    mut clause: PgRef<'_, pg_sys::Node>,
    relid: u32,
    params: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
) -> Result<Option<CSiftTimeBound>, SiftError> {
    if let Some(rinfo) = clause.cast::<pg_sys::RestrictInfo>() {
        let Some(inner) = rinfo.clause() else {
            return Ok(None);
        };
        clause = inner;
    }
    let Some(op) = clause.cast::<pg_sys::OpExpr>() else {
        return Ok(None);
    };
    let Some(BinaryOperator { mut opno, left, right, .. }) = binary_operator(op) else {
        return Ok(None);
    };
    let (l, r) = (strip_relabel_node(left), strip_relabel_node(right));
    let (lhs, rhs_type, rhs_val) = if let Some((rt, rv)) = tb_eval_const(r, params) {
        (l, rt, rv)
    } else if let Some((rt, rv)) = tb_eval_const(l, params) {
        opno = planner::get_commutator(opno)?;
        if opno == 0 {
            return Ok(None);
        }
        (r, rt, rv)
    } else {
        return Ok(None);
    };
    if lhs.cast::<pg_sys::Var>().is_some() {
        return Ok(None);
    }
    let lhs_type = crate::plan::bridge::support::leaf_expr_type(lhs)?;
    let opf = crate::plan::bridge::support::leaf_btree_opf(lhs_type)?;
    if opf == 0 {
        return Ok(None);
    }
    let mut strat = planner::get_op_opfamily_strategy(opno, opf)?;
    if !(BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
        return Ok(None);
    }
    if let Some(fe) = lhs.cast::<pg_sys::FuncExpr>()
        && let Some((inner, mut ti)) = tb_extract_year_init(fe.funcid(), fe.args(), strat, rhs_type, rhs_val)?
    {
        return tb_peel_to_var(inner, relid, params, &mut ti);
    }
    if !matches!(lhs_type, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
        return Ok(None);
    }
    let mut ti: TimeInterval = TimeInterval::default();
    if rhs_type == lhs_type {
        let k = if lhs_type == DATEOID { i64::from(rhs_val as i32) } else { rhs_val as i64 };
        if tb_not_finite(lhs_type, k) || !sift_rs_tb_init_op(lhs_type, strat, k, &mut ti) {
            return Ok(None);
        }
    } else if xtime_pair(lhs_type, rhs_type) {
        let (mut st_i, mut rc, mut k) = (i64::from(strat), 0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_xtime_bound(
                &raw mut st_i,
                &raw mut rc,
                &raw mut k,
                u64::from(lhs_type),
                u64::from(rhs_type),
                rhs_val as u64,
                e,
            )
        })?;
        strat = st_i as i32;
        if rc == 3 {
            ti = TimeInterval {
                typ: lhs_type,
                empty: true,
                has_lo: false,
                has_hi: false,
                lo: 0,
                hi: 0,
                exact: true,
                tz_dependent: lhs_type == TIMESTAMPTZOID || rhs_type == TIMESTAMPTZOID,
                may_raise: false,
                safe_allow_inf: false,
                safe_lo: 0,
                safe_hi: 0,
            };
            return tb_peel_to_var(lhs, relid, params, &mut ti);
        }
        if rc != 1 || tb_not_finite(lhs_type, k) || !sift_rs_tb_init_op(lhs_type, strat, k, &mut ti) {
            return Ok(None);
        }
        if lhs_type == TIMESTAMPTZOID || rhs_type == TIMESTAMPTZOID {
            ti.tz_dependent = true;
        }
    } else {
        return Ok(None);
    }
    tb_peel_to_var(lhs, relid, params, &mut ti)
}
pub unsafe extern "C" fn sift_agg_time_bound_of(
    clause: *const c_void,
    relid: u32,
    params: *const c_void,
    out: *mut CSiftTimeBound,
) -> bool {
    let mut found = false;
    crate::plan::bridge::support::pg_call(|| {
        if let Some(cl) = unsafe { PgRef::<pg_sys::Node>::from_raw(clause.cast()) }
            && let Some(tb) = time_bound_of_impl(cl, relid, unsafe { PgRef::from_raw(params.cast()) })?
        {
            unsafe { *out = tb };
            found = true;
        }
        Ok(())
    });
    found
}
/* ---- Unnest planner rules shells ---- */
pub unsafe extern "C" fn sift_agg_two_const_double(n: *const c_void, out: *mut f64) -> bool {
    unsafe {
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            let Some(cn) = PgRef::<pg_sys::Node>::from_raw(n.cast())
                .map(strip_relabel_node)
                .and_then(PgRef::cast::<pg_sys::Const>)
            else {
                return Ok(());
            };
            if cn.constisnull() {
                return Ok(());
            }
            let typ = cn.consttype();
            let val = cn.constvalue();
            let v = match typ {
                INT2OID => f64::from(val as i16),
                INT4OID => f64::from(val as i32),
                INT8OID => {
                    ok = sift_rs_two_i64_exact_f64(val as i64, out);
                    return Ok(());
                }
                FLOAT4OID => sift_f4_datum_wide(val),
                FLOAT8OID => f64::from_bits(const_int_value(cn)),
                NUMERICOID => {
                    let (mut ok_v, mut bits) = (val as u64, 0);
                    planner::call_host(|e| planner::sift_pg_plan_datum_get_float8(&raw mut ok_v, &raw mut bits, e))?;
                    if ok_v == 0 {
                        return Ok(());
                    }
                    f64::from_bits(bits)
                }
                _ => return Ok(()),
            };
            if v.is_finite() {
                *out = v;
                ok = true;
            }
            Ok(())
        });
        ok
    }
}
pub unsafe extern "C" fn sift_agg_cells_vqual_dict_var(clause: *const c_void) -> *const c_void {
    let mut ref_var: *const pg_sys::Var = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        if clause.is_null() {
            return Ok(());
        }
        let mut vars_u64 = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_contain_volatile_functions(clause as *mut sift_abi::PgNode, &raw mut vars_u64, e)
        })?;
        let vars = crate::pg::u64_ptr::<pg_sys::List>(vars_u64);
        if vars.is_null() {
            return Ok(());
        }
        let mut first = (0u32, 0i16, 0u32);
        for item in unsafe { PgListRef::<pg_sys::Node>::from_raw(vars) } {
            let Some(var) = item.and_then(PgRef::cast::<pg_sys::Var>) else {
                ref_var = ptr::null();
                break;
            };
            let (vno, vatt, lv, vty) = (var.varno() as u32, var.varattno(), var.varlevelsup(), var.vartype());
            let is_text = sift_agg_class(vty) as u32 == SAGG_C_TEXT;
            if vatt <= 0 || lv != 0 || !is_text || (!ref_var.is_null() && (vno, vatt, vty) != first) {
                ref_var = ptr::null();
                break;
            }
            if ref_var.is_null() {
                ref_var = var.as_ptr().cast_const();
                first = (vno, vatt, vty);
            }
        }
        unsafe { sift_pg_base::pg::externs::list_free(vars.cast()) };
        Ok(())
    });
    ref_var.cast()
}
pub unsafe extern "C" fn sift_agg_cells_month_key_ok(spec: *const CSiftAggSpec, key_idx: c_int) -> bool {
    unsafe {
        let plan = &*spec;
        let Some(k) = plan.keys.get(key_idx as usize) else {
            return false;
        };
        let (has_bin, status_ok, origin, stride_ok) = match sift_agg_key_bin(plan, key_idx) {
            None => (false, false, 0, false),
            Some((st, origin, stride_ok)) => (true, st == SDB_OK as i32, origin, stride_ok),
        };
        sift_rs_cells_month_key_ok(SiftRsCellsMonthKeyOkArgs {
            derive: k.derive,
            src: k.src,
            attno: k.attno,
            scale: k.scale,
            jleaf: k.jleaf,
            jtype: k.jtype,
            jsonb_cast: k.jsonb_cast,
            jmember: k.jmember != 0,
            jint: k.jint,
            typid: k.typid,
            has_bin,
            bin_status_ok: status_ok,
            bin_origin: origin,
            stride_ok,
        })
    }
}
pub unsafe extern "C" fn sift_agg_table_elems_seed(
    p: *const c_void,
    e: *mut CSiftAggXElem,
    rte: *const CSiftAggElemRte,
    names: *mut *mut c_void,
) -> bool {
    unsafe {
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            let r = &*rte;
            let Some(var) = PgRef::<pg_sys::Node>::from_raw(r.base.cast()).and_then(PgRef::cast::<pg_sys::Var>) else {
                return Ok(());
            };
            let (varattno, vartype) = (var.varattno(), var.vartype());
            let pi = agg_plan_seed_fields(&*p.cast::<CAggPlan>());
            let natts = pi[7] as i64;
            if varattno <= 0 || i64::from(varattno) > natts {
                return Ok(());
            }
            let kind = sift_rs_table_elems_seed_kind(r.r#fn, !r.key.is_null(), vartype == JSONBOID);
            if kind == 0 {
                return Ok(());
            }
            let xe = &mut *e;
            xe.attno = c_int::from(varattno);
            xe.group_leaf = -1;
            xe.col_leaf[0] = -1;
            xe.ncols = 0;
            if kind == 1 {
                xe.col_type[0] = r.elem;
                xe.ncols = 1;
                ok = true;
                return Ok(());
            }
            if kind == 2 {
                let mut ncols = 0;
                for (c, (t, snode)) in sift_pg_base::pg::ast::list_iter_oid(r.types.cast())
                    .zip(PgListRef::<pg_sys::Node>::from_raw(r.names.cast()).iter())
                    .enumerate()
                {
                    if !sift_agg_table_elem_type(t) {
                        return Ok(());
                    }
                    xe.col_leaf[c] = -1;
                    xe.col_type[c] = t;
                    let sval = snode.and_then(PgRef::cast::<pg_sys::String>).and_then(PgRef::sval).unwrap_or(c"");
                    let list = PgListRef::from_raw((*names).cast());
                    *names = planner::lappend_str(list, sval)?.cast();
                    ncols = (c + 1) as i32;
                }
                xe.ncols = ncols;
                ok = true;
                return Ok(());
            }
            if kind == 3 {
                xe.col_type[0] = TEXTOID;
                xe.ncols = 1;
                let lbl = if r.r#fn == SAGG_E_OBJECT_KEYS { c"jsonb_object_keys" } else { c"value" };
                *names = planner::lappend_str(PgListRef::NIL, lbl)?.cast();
                ok = true;
                return Ok(());
            }
            if kind == 5 {
                xe.col_leaf[1] = -1;
                xe.col_type[0] = TEXTOID;
                xe.col_type[1] = FLOAT8OID;
                xe.ncols = 2;
            }
            ok = true;
            Ok(())
        });
        ok
    }
}
