use crate::hooks::xtime_pair;
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggXElem;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    agg_plan_seed_fields, const_fields, func_expr_fields, node_kind, restrict_clause,
    sift_agg_class, sift_agg_key_bin, sift_f4_datum_wide, sift_strip_relabel_const, string_value,
    strip_relabel_node, var_fields,
};
use crate::plan::qual::scan_keys::*;
use crate::plan::qual::time_bounds::{
    CSiftTimeBound, sift_rs_tb_init_op, sift_rs_tb_peel_shift_date, sift_rs_tb_peel_shift_ts,
};
use crate::plan::unnest::rules::{
    SiftRsCellsMonthKeyOkArgs, sift_agg_table_elem_type, sift_rs_cells_month_key_ok,
    sift_rs_table_elems_seed_kind, sift_rs_two_i64_exact_f64,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{
    BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID,
    INT4OID, INT8OID, INTERVALOID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_plan_ir::agg2_time_bounds::TimeInterval;
fn tb_peel_shift(
    op_node: *const sift_abi::PgNode,
    params: *const sift_abi::PgNode,
    ti: &mut TimeInterval,
) -> Result<Option<*const sift_abi::PgNode>, SiftError> {
    let Some(op) = binary_operator(op_node) else {
        return Ok(None);
    };
    let fn_oid = if op.function != 0 {
        op.function
    } else {
        planner::pg_try(|| unsafe { sift_pg_agg_exec::abi::pg_sys::get_opcode(op.opno) })?
    };
    if ti.typ == DATEOID
        && (fn_oid == F_DATE_PLI || fn_oid == F_DATE_MII || fn_oid == F_INTEGER_PL_DATE)
    {
        let (base, dnode) = if fn_oid == F_INTEGER_PL_DATE {
            (op.right, op.left)
        } else {
            (op.left, op.right)
        };
        let Some((dt, dval)) = tb_eval_const(dnode, params) else {
            return Ok(None);
        };
        if dt != INT4OID || !sift_rs_tb_peel_shift_date(ti, dval as i32, fn_oid == F_DATE_MII) {
            return Ok(None);
        }
        return Ok(Some(base));
    }
    let ts_ok = ti.typ == TIMESTAMPOID
        && matches!(
            fn_oid,
            F_TIMESTAMP_PL_INTERVAL | F_TIMESTAMP_MI_INTERVAL | F_INTERVAL_PL_TIMESTAMP
        );
    let tz_ok = ti.typ == TIMESTAMPTZOID
        && matches!(
            fn_oid,
            F_TIMESTAMPTZ_PL_INTERVAL | F_TIMESTAMPTZ_MI_INTERVAL | F_INTERVAL_PL_TIMESTAMPTZ
        );
    if ts_ok || tz_ok {
        let iv_first = matches!(fn_oid, F_INTERVAL_PL_TIMESTAMP | F_INTERVAL_PL_TIMESTAMPTZ);
        let (base, dnode) = if iv_first {
            (op.right, op.left)
        } else {
            (op.left, op.right)
        };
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
    mut expr: *const sift_abi::PgNode,
    relid: u32,
    params: *const sift_abi::PgNode,
    ti: &mut TimeInterval,
) -> Result<Option<CSiftTimeBound>, SiftError> {
    for _ in 0..SIFT_TB_MAX_DEPTH {
        expr = strip_relabel_node(expr);
        if expr.is_null() {
            return Ok(None);
        }
        let k = node_kind(expr);
        if k == 1 {
            let (varno, varattno, levelsup, vartype) = crate::plan::bridge::support::var_info(expr);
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
        let next = if k == 3 {
            let mut fi = [0u64; 5];
            let _ = func_expr_fields(expr, fi.as_mut_ptr().cast());
            let (fid, args) = (
                fi[0] as u32,
                crate::pg::u64_const::<sift_abi::PgList>(fi[4]),
            );
            if let Some(n) = tb_peel_trunc(fid, args.cast(), ti)? {
                n
            } else if let Some(n) = tb_peel_datebin(fid, args.cast(), params, ti)? {
                n
            } else if let Some(n) = tb_peel_cast(fid, args.cast(), ti)? {
                n
            } else {
                return Ok(None);
            }
        } else if k == 4 {
            let Some(n) = tb_peel_shift(expr, params, ti)? else {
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
    mut clause: *const sift_abi::PgNode,
    relid: u32,
    params: *const sift_abi::PgNode,
) -> Result<Option<CSiftTimeBound>, SiftError> {
    if clause.is_null() {
        return Ok(None);
    }
    if node_kind(clause) == 10 {
        clause = crate::pg::u64_const::<sift_abi::PgNode>(restrict_clause(clause));
    }
    if node_kind(clause) != 4 {
        return Ok(None);
    }
    let Some(BinaryOperator {
        mut opno,
        left,
        right,
        ..
    }) = binary_operator(clause)
    else {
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
    if lhs.is_null() || node_kind(lhs) == 1 {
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
    if node_kind(lhs) == 3 {
        let mut fi = [0u64; 5];
        let _ = func_expr_fields(lhs, fi.as_mut_ptr().cast());
        if let Some((inner, mut ti)) = tb_extract_year_init(
            fi[0] as u32,
            crate::pg::u64_const::<sift_abi::PgList>(fi[4]).cast(),
            strat,
            rhs_type,
            rhs_val,
        )? {
            return tb_peel_to_var(inner, relid, params, &mut ti);
        }
    }
    if !matches!(lhs_type, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
        return Ok(None);
    }
    let mut ti: TimeInterval = TimeInterval::default();
    if rhs_type == lhs_type {
        let k = if lhs_type == DATEOID {
            i64::from(rhs_val as i32)
        } else {
            rhs_val as i64
        };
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
        if rc != 1 || tb_not_finite(lhs_type, k) || !sift_rs_tb_init_op(lhs_type, strat, k, &mut ti)
        {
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
        if let Some(tb) = time_bound_of_impl(clause.cast(), relid, params.cast())? {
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
            let n = sift_strip_relabel_const(n.cast());
            if n.is_null() || node_kind(n) != 2 {
                return Ok(());
            }
            let mut c = [0u64; 4];
            let _ = const_fields(n, c.as_mut_ptr().cast());
            if c[0] != 0 {
                return Ok(());
            }
            let typ = c[1] as u32;
            let val = c[2] as usize;
            let v = match typ {
                INT2OID => f64::from(val as i16),
                INT4OID => f64::from(val as i32),
                INT8OID => {
                    ok = sift_rs_two_i64_exact_f64(val as i64, out);
                    return Ok(());
                }
                FLOAT4OID => sift_f4_datum_wide(val),
                FLOAT8OID => f64::from_bits(c[3]),
                NUMERICOID => {
                    let (mut ok_v, mut bits) = (c[2], 0);
                    planner::call_host(|e| {
                        planner::sift_pg_plan_datum_get_float8(&raw mut ok_v, &raw mut bits, e)
                    })?;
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
    let mut ref_var: *const sift_abi::PgNode = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        if clause.is_null() {
            return Ok(());
        }
        let mut vars_u64 = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_contain_volatile_functions(
                clause as *mut sift_abi::PgNode,
                &raw mut vars_u64,
                e,
            )
        })?;
        let vars = crate::pg::u64_ptr::<sift_abi::PgList>(vars_u64);
        if vars.is_null() {
            return Ok(());
        }
        let mut first = (0u32, 0i16, 0u32);
        for node in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(vars.cast()) }
        {
            if node_kind(node) != 1 {
                ref_var = ptr::null();
                break;
            }
            let mut vi = [0u64; 6];
            let _ = var_fields(node, vi.as_mut_ptr().cast());
            let (vno, vatt, lv, vty) = (
                vi[0] as u32,
                vi[1] as i64 as i16,
                vi[2] as u32,
                vi[3] as u32,
            );
            let is_text = sift_agg_class(vty) as u32 == SAGG_C_TEXT;
            if vatt <= 0 || lv != 0 || !is_text || (!ref_var.is_null() && (vno, vatt, vty) != first)
            {
                ref_var = ptr::null();
                break;
            }
            if ref_var.is_null() {
                ref_var = node;
                first = (vno, vatt, vty);
            }
        }
        unsafe { sift_pg_base::pg::externs::list_free(vars.cast()) };
        Ok(())
    });
    ref_var.cast()
}
pub unsafe extern "C" fn sift_agg_cells_month_key_ok(
    spec: *const CSiftAggSpec,
    key_idx: c_int,
) -> bool {
    unsafe {
        let plan = &*spec;
        let k = sift_pg_base::guard::opt_slice(plan.key, plan.nkeys as usize)[key_idx as usize];
        let (has_bin, status_ok, origin, stride_ok) = match sift_agg_key_bin(spec.cast(), key_idx) {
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
            if node_kind(r.base.cast()) != 1 {
                return Ok(());
            }
            let mut vi = [0u64; 6];
            let _ = var_fields(r.base.cast(), vi.as_mut_ptr().cast());
            let varattno = vi[1] as i64 as i16;
            let vartype = vi[3] as u32;
            let mut pi = [0u64; 11];
            let _ = agg_plan_seed_fields(p.cast(), pi.as_mut_ptr().cast());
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
                    .zip(sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                        r.names.cast(),
                    ))
                    .enumerate()
                {
                    if !sift_agg_table_elem_type(t) {
                        return Ok(());
                    }
                    xe.col_leaf[c] = -1;
                    xe.col_type[c] = t;
                    let sptr = crate::pg::node_ptr(string_value(snode));
                    let list = *names;
                    *names = planner::lappend_str(list.cast(), sptr.cast())?.cast();
                    ncols = (c + 1) as i32;
                }
                xe.ncols = ncols;
                ok = true;
                return Ok(());
            }
            if kind == 3 {
                xe.col_type[0] = TEXTOID;
                xe.ncols = 1;
                let lbl = if r.r#fn == SAGG_E_OBJECT_KEYS {
                    c"jsonb_object_keys"
                } else {
                    c"value"
                };
                *names = planner::lappend_str(ptr::null_mut(), lbl.as_ptr())?.cast();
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
