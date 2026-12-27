//! Replaces `src/host_pg/plan_bridge_rules.c`:
//! arm normal-cost notes, TID bounds, aggregate kind classification,
//! 23-pass CTE rewrite scheduler, grouping-sets constant keys,
//! `sift_pt_list_dispatch`, `<> ALL` / `HAVING <-> WHERE` / shared-fact-reduce shims.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::pb_op1;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_MAX, SAGG_MIN, SAGG_STRING_AGG};
use sift_abi::pg::{FLOAT4OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID};

use sift_host::SiftError;
use sift_plan_ir::{
    agg_kind_from_catalog_name, agg_kind_takes, agg_kind_takes_col, tid_column_first, tid_narrow,
};
use sift_planner::path_cost_at_k;

use super::misc_plan::is_agg_path_rs;
use super::refuse::{arm_cost_note_rs, arms_noted};
use super::{
    PB_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, PB_TAG_GATHER_MERGE_PATH as TAG_GATHER_MERGE_PATH,
    PB_TAG_PROJ_PATH as TAG_PROJ_PATH, SiftPbLeafArgs, TAG_GATHER_PATH, bms_membership, list_len,
    list_nth, list_nth_oid, node_tag, pg_cat_oid, pg_cat_str, pg_lappend,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::{
    AGGKIND_NORMAL, BMS_SINGLETON, F_FLOAT8MUL, F_INT2EQ_WORD as F_INT2EQ,
    F_INT4EQ_WORD as F_INT4EQ, F_INT8EQ_WORD as F_INT8EQ, F_SUM_FLOAT4, F_SUM_FLOAT8,
    PG_CATALOG_NAMESPACE, RELOPT_BASEREL, SELF_ITEM_POINTER_ATTNO,
};
const SIFT_AGG_TID_END: u64 = 1u64 << 48;
#[allow(unused_imports)]
use crate::abi::consts::TIDOID;

// PG operator / function OIDs (stable built-ins)
const TID_EQ_OP: u32 = 387;
const TID_LT_OP: u32 = 2799;
const TID_LE_OP: u32 = 2801;
const TID_GT_OP: u32 = 2800;
const TID_GE_OP: u32 = 2802;
const F_FLOAT4MUL: u64 = 202;
const F_FLOAT48MUL: u64 = 279;
const F_FLOAT84MUL: u64 = 283;
const F_MIN_INT2: u64 = 2133;
const F_MIN_INT4: u64 = 2132;
const F_MIN_INT8: u64 = 2131;
const F_MAX_INT2: u64 = 2117;
const F_MAX_INT4: u64 = 2116;
const F_MAX_INT8: u64 = 2115;
const F_INT2LT: u64 = 64;
const F_INT4LT: u64 = 66;
const F_INT8LT: u64 = 469;
const F_STRING_AGG_TEXT_TEXT: u64 = 3538;

// ============================================================================
// 1. Arm Normal-Cost Notes
// ============================================================================

struct NormalState {
    cx: *mut c_void,
    rels: Vec<(*const c_void, f64)>,
}

thread_local! {
    static NORMAL_RELS: RefCell<NormalState> = RefCell::new(NormalState {
        cx: ptr::null_mut(),
        rels: Vec::new(),
    });
}

pub fn on_normal_rels_reset(arg: *mut c_void) {
    NORMAL_RELS.with(|r| {
        let mut st = r.borrow_mut();
        if st.cx == arg {
            st.rels.clear();
            st.cx = ptr::null_mut();
        }
    });
}

pub fn path_is_agg_rs(mut p: *const c_void) -> bool {
    loop {
        match node_tag(p) {
            TAG_PROJ_PATH | TAG_GATHER_PATH | TAG_GATHER_MERGE_PATH => {
                let pe = query::tail::path_extra(p.cast_mut());
                p = pe.outer;
            }
            TAG_CUSTOM_PATH => return is_agg_path_rs(p),
            _ => return false,
        }
    }
}

/// Direct C-ABI replacement for `sift_agg_path_is_agg`.
pub fn sift_agg_path_is_agg(p: *const c_void) -> bool {
    path_is_agg_rs(p)
}

fn pathlist_normal_cost(rel: *const c_void, k: f64) -> f64 {
    let ri = query::rel_info(rel.cast_mut());
    let pathlist = ri.paths;
    let mut c = -1.0;
    for i in 0..list_len(pathlist) {
        let path = list_nth(pathlist, i);
        if path_is_agg_rs(path) {
            continue;
        }
        let pi = query::tail::path_info(path);
        let at_k = path_cost_at_k(pi.startup, pi.total, pi.rows, k);
        if c < 0.0 || at_k < c {
            c = at_k;
        }
    }
    c
}

pub fn note_normal_rs(rel: *const c_void) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let c = pathlist_normal_cost(rel, -1.0);
    if c < 0.0 {
        return Ok(());
    }
    let mc = query::node_fields::mem_context_info(rel.cast_mut());
    let cx = mc;
    let need_reg = NORMAL_RELS.with(|r| r.borrow().cx != cx);
    if need_reg {
        pg_leaf::on_reset(cx, backend::pb_cb(5), cx)?;
        NORMAL_RELS.with(|r| {
            let mut st = r.borrow_mut();
            st.rels.clear();
            st.cx = cx;
        });
    }
    NORMAL_RELS.with(|r| {
        let mut st = r.borrow_mut();
        if let Some((_, cost)) = st.rels.iter_mut().find(|(x, _)| *x == rel) {
            *cost = cost.min(c);
        } else {
            st.rels.push((rel, c));
        }
    });
    Ok(())
}

pub fn normal_cost_rs(rel: *const c_void, k: f64) -> f64 {
    let c = pathlist_normal_cost(rel, k);
    if c < 0.0 && k < 0.0 && arms_noted() {
        return NORMAL_RELS.with(|r| {
            r.borrow()
                .rels
                .iter()
                .find(|(x, _)| *x == rel)
                .map_or(c, |(_, cost)| *cost)
        });
    }
    c
}

pub fn arm_plan_note_rs(
    arm: *const c_char,
    p: *const c_void,
    scan: f64,
    join_rows: f64,
) -> Result<(), SiftError> {
    let mut pa = SiftPbLeafArgs::default();
    pa.u[0] = 17; // compute kept = sift_agg_plan_read_share + restore route->share + extract fields
    pa.p[0] = p.cast_mut();
    pa.d[0] = join_rows;
    backend::sift_range::op_sift_call(&mut pa)?;
    if !arms_noted() {
        return Ok(());
    }
    let kept = pa.d[0];
    let has_scan = (pa.u[0] & 1) != 0;
    let idx_oid = pa.u[1];
    let rows_in_units = pa.d[1];
    let granule_rows = pa.d[2];
    let key_runs = pa.i[0];
    let key_share = pa.d[3];
    let why_p = pa.p[0].cast::<c_char>();

    let mut note = String::new();
    if has_scan {
        let rname_p = pg_cat_str(2, idx_oid, 0, ptr::null())?;
        // SAFETY: `get_rel_name` returns null or NUL-terminated string.
        let rname = unsafe { super::cstr_opt(rname_p) }.unwrap_or("");
        let gran = (rows_in_units / granule_rows.max(1.0)).ceil();
        note.push_str(&format!(
            "idx={rname}, granules_est={gran:.0}, rows_in_units={rows_in_units:.0}, "
        ));
    }
    if key_runs > 0 {
        note.push_str(&format!("key_share={key_share:.3}, "));
    }
    note.push_str(&format!("kept_share={kept:.3}"));
    // SAFETY: `why_p` is null or NUL-terminated string.
    if let Some(why) = unsafe { super::cstr_opt(why_p) } {
        note.push_str(&format!(", scope_route rejected: {why}"));
    }
    // SAFETY: `arm` is a valid C string.
    let arm_s = unsafe { super::cstr_opt(arm) }.unwrap_or("");
    arm_cost_note_rs(arm_s, scan, &note)
}

// ============================================================================
// 2. TID Bounds
// ============================================================================

fn tid_op_code(opno: u32) -> u8 {
    match opno {
        TID_EQ_OP => 1,
        TID_LT_OP => 2,
        TID_LE_OP => 3,
        TID_GT_OP => 4,
        TID_GE_OP => 5,
        _ => 0,
    }
}

fn tid_bound(relid: u32, clause: *const c_void) -> Option<(u8, u64)> {
    if node_tag(clause) != TAG_OPEXPR {
        return None;
    }
    let oi = query::tail::op_func_info(clause.cast_mut());
    if list_len(oi.args) != 2 {
        return None;
    }
    let l = list_nth(oi.args, 0);
    let r = list_nth(oi.args, 1);
    let is_tid_var = |n: *const c_void| -> bool {
        if node_tag(n) != TAG_VAR {
            return false;
        }
        let vi = query::var_info(n.cast_mut());
        vi.varno as u32 == relid && vi.levelsup == 0 && vi.attno as i16 == SELF_ITEM_POINTER_ATTNO
    };
    let is_tid_const = |n: *const c_void| -> Option<u64> {
        if node_tag(n) != TAG_CONST {
            return None;
        }
        let ci = query::const_info(n.cast_mut());
        if ci.typid as u32 == TIDOID && ci.is_null == 0 {
            Some(ci.item) // packed tid key (blk << 16 | off)
        } else {
            None
        }
    };
    let left = is_tid_var(l);
    let key = if left {
        is_tid_const(r)?
    } else if is_tid_var(r) {
        is_tid_const(l)?
    } else {
        return None;
    };
    let code = tid_column_first(tid_op_code(oi.op_or_result_type as u32), left);
    if code == 0 { None } else { Some((code, key)) }
}

pub fn tid_bounds_rs(
    relid: u32,
    clauses: *const c_void,
) -> Result<(bool, u64, u64, *mut c_void), SiftError> {
    let mut bounded = false;
    let mut lo = 0u64;
    let mut hi = SIFT_AGG_TID_END;
    let mut rest: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses) {
        let ri = list_nth(clauses, i);
        let rii = query::restrict_info(ri);
        let pseudoconst = (rii.flags & 1) != 0;
        if !pseudoconst && let Some((code, key)) = tid_bound(relid, rii.clause) {
            tid_narrow(code, key, &mut lo, &mut hi);
            bounded = true;
        } else {
            rest = pg_lappend(rest, ri)?;
        }
    }
    Ok((bounded, lo, hi, rest))
}

pub fn tid_qual_rs(p: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let root = api.root;
    let rel = api.rel;
    let xseed = api.seed;
    let in_filter = (api.flags & 1) != 0;
    let batch_ok = (api.flags & 2) != 0;
    let xseed_unnest = (api.flags & 4) != 0;
    let xseed_ndims = api.dimensions;

    let pi = query::planner_info(root);
    let narrows = if !xseed.is_null() && xseed_unnest {
        xseed_ndims == 0 && batch_ok
    } else {
        !xseed.is_null() || bms_membership(pi.base_rels) == BMS_SINGLETON
    };

    let reli = query::rel_info(rel);
    let relid = reli.relid as u32;
    let rta = query::planner_rt(root, relid as u64);
    let rti = query::rte_info(rta);
    let inh = (rti.flags & 1) != 0;

    let rii = query::restrict_info(ri.cast_mut());
    if inh || !narrows || in_filter || reli.kind != RELOPT_BASEREL {
        return Ok(false);
    }
    let Some((code, key)) = tid_bound(relid, rii.clause) else {
        return Ok(false);
    };
    let sp = query::node_fields::spec_info(api.spec);
    let tid_range = (sp.tid_range & 1) != 0;
    let mut tid_lo = sp.tid_lo;
    let mut tid_hi = if tid_range {
        sp.tid_hi
    } else {
        SIFT_AGG_TID_END
    };
    tid_narrow(code, key, &mut tid_lo, &mut tid_hi);
    query::node_fields::set_tid_range(api.spec, tid_lo, tid_hi);
    Ok(true)
}

// ============================================================================
// 3. Aggregate Kind Classification
// ============================================================================

fn float_special_factor(n: *const c_void) -> Result<bool, SiftError> {
    if node_tag(n) != TAG_CONST {
        return Ok(!(pg_leaf::ast_has_vars(n.cast_mut())? != 0)); // !contain_var_clause
    }
    let ci = query::const_info(n.cast_mut());
    if ci.is_null != 0 {
        return Ok(false);
    }
    let x = ci.float;
    Ok(!x.is_finite() || x == 0.0)
}

pub fn float_factor_sum_rs(a: *const c_void) -> Result<bool, SiftError> {
    let ai = query::tail::aggref_info(a.cast_mut());
    if ai.function != F_SUM_FLOAT4 && ai.function != F_SUM_FLOAT8 {
        return Ok(false);
    }
    let te = list_nth(ai.args, 0);
    let ti = query::tail::tle_info(te);
    let op = ti.expr;
    if node_tag(op) != TAG_OPEXPR {
        return Ok(false);
    }
    let oi = query::tail::op_func_info(op);
    let func = pg_cat_oid(0, oi.op_or_result_type, 0, 0, 0)?; // get_opcode
    if !matches!(
        func,
        F_FLOAT4MUL | F_FLOAT8MUL | F_FLOAT48MUL | F_FLOAT84MUL
    ) {
        return Ok(false);
    }
    Ok(float_special_factor(list_nth(oi.args, 0))? || float_special_factor(list_nth(oi.args, 1))?)
}

fn distinct_int_extrema(a: *const c_void) -> Result<Option<u32>, SiftError> {
    let ai = query::tail::aggref_info(a.cast_mut());
    let aggfnoid = ai.function;
    let aggtype = ai.typid as u32;
    let aggstar = (ai.flags & 1) != 0;
    let args = ai.args;
    let aggdistinct = ai.distinct;
    let aggargtypes = ai.arg_types;
    if aggstar || list_len(args) != 1 || list_len(aggargtypes) != 1 || list_len(aggdistinct) != 1 {
        return Ok(None);
    }
    let (typid, eq, lt, k) = match aggfnoid {
        F_MIN_INT2 => (INT2OID, F_INT2EQ, F_INT2LT, SAGG_MIN),
        F_MIN_INT4 => (INT4OID, F_INT4EQ, F_INT4LT, SAGG_MIN),
        F_MIN_INT8 => (INT8OID, F_INT8EQ, F_INT8LT, SAGG_MIN),
        F_MAX_INT2 => (INT2OID, F_INT2EQ, F_INT2LT, SAGG_MAX),
        F_MAX_INT4 => (INT4OID, F_INT4EQ, F_INT4LT, SAGG_MAX),
        F_MAX_INT8 => (INT8OID, F_INT8EQ, F_INT8LT, SAGG_MAX),
        _ => return Ok(None),
    };
    let ti = query::tail::tle_info(list_nth(args, 0));
    let si = query::tail::sgc_info(list_nth(aggdistinct, 0));
    let et = pb_op1(backend::core_ops::expr_extract, 19, ti.expr)?;
    if aggtype != typid
        || list_nth_oid(aggargtypes, 0) != typid
        || (et.u[0] as u32) != typid
        || ti.sort_ref == 0
        || si.sort_ref != ti.sort_ref
        || si.eq_op == 0
    {
        return Ok(None);
    }
    if pg_cat_oid(0, si.eq_op, 0, 0, 0)? != eq {
        return Ok(None);
    }
    if si.sort_op != 0 && pg_cat_oid(0, si.sort_op, 0, 0, 0)? != lt {
        return Ok(None);
    }
    Ok(Some(k))
}

pub fn agg_kind_rs(a: *const c_void, kind_out: *mut u32) -> Result<bool, SiftError> {
    let ai = query::tail::aggref_info(a.cast_mut());
    let aggfnoid = ai.function;
    let aggkind = ai.kind;
    let aggstar = (ai.flags & 1) != 0;
    let aggvariadic = (ai.flags & 2) != 0;
    let aggorder = ai.order;
    let aggdistinct = ai.distinct;
    let aggfilter = ai.filter;
    let aggargtypes = ai.arg_types;

    let name_p = pg_cat_str(4, aggfnoid, 0, ptr::null())?; // get_func_name
    let ns = pg_cat_oid(10, aggfnoid, 0, 0, 0)? as u32; // get_func_namespace
    let ad = pb_op1(backend::sift_range::op_sift_call, 18, a.cast_mut())?;
    let argdir = ad.i[0] as i32;
    if argdir >= 0 {
        // SAFETY: caller provides writable `kind_out`.
        unsafe {
            *kind_out = if argdir == 1 {
                SAGG_ARG_MAX
            } else {
                SAGG_ARG_MIN
            }
        };
        return Ok(aggfilter.is_null());
    }
    if ns != PG_CATALOG_NAMESPACE
        || name_p.is_null()
        || !aggfilter.is_null()
        || !aggorder.is_null()
        || aggkind != AGGKIND_NORMAL
        || aggvariadic
        || float_factor_sum_rs(a)?
    {
        return Ok(false);
    }
    // SAFETY: `name_p` is non-null NUL-terminated.
    let name = unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("");
    if let Some(k) = agg_kind_from_catalog_name(name, aggstar, !aggdistinct.is_null()) {
        // SAFETY: caller provides writable `kind_out`.
        unsafe { *kind_out = k };
        return Ok(true);
    }
    if !aggdistinct.is_null() {
        if let Some(k) = distinct_int_extrema(a)? {
            // SAFETY: caller provides writable `kind_out`.
            unsafe { *kind_out = k };
            return Ok(true);
        }
        return Ok(false);
    }
    if list_len(aggargtypes) == 1 {
        let mut ek = SiftPbLeafArgs::default();
        ek.u[0] = 19; // sift_agg_ext_kind(name, argtype, &k)
        ek.p[0] = name_p.cast();
        ek.u[1] = list_nth_oid(aggargtypes, 0) as u64;
        backend::sift_range::op_sift_call(&mut ek)?;
        if ek.u[0] != 0 {
            // SAFETY: caller provides writable `kind_out`.
            unsafe { *kind_out = ek.u[1] as u32 };
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn agg_kind_with_const_rs(a: *const c_void, g: *mut c_void) -> Result<bool, SiftError> {
    let ai = query::tail::aggref_info(a.cast_mut());
    if ai.function != F_STRING_AGG_TEXT_TEXT || !ai.order.is_null() || !ai.distinct.is_null() {
        return Ok(false);
    }
    let ti = query::tail::tle_info(list_nth(ai.args, 1));
    let sep = ti.expr;
    if node_tag(sep) != TAG_CONST {
        return Ok(false);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 20; // set g->kind = SAGG_STRING_AGG, g->sep = constisnull ? NULL : DatumGetTextPP
    ca.p[0] = g;
    ca.p[1] = sep;
    ca.u[1] = SAGG_STRING_AGG as u64;
    backend::sift_range::op_sift_call(&mut ca)?;
    Ok(true)
}

pub fn agg_kind_takes_rs(kind: u32, typid: u32) -> Result<bool, SiftError> {
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 21; // sift_agg_class, sift_dkey_datum_type, sift_agg_arg_val_type
    ca.u[1] = typid as u64;
    backend::sift_range::op_sift_call(&mut ca)?;
    Ok(agg_kind_takes(
        kind,
        ca.u[0] as u32,
        typid == FLOAT4OID,
        typid == NUMERICOID,
        typid == TEXTOID,
        (ca.u[1] & 1) != 0,
        (ca.u[1] & 2) != 0,
    ))
}

pub fn agg_kind_takes_col_rs(a: *const c_void, check_path_avg: bool) -> Result<bool, SiftError> {
    let ci = query::node_fields::agg_call_info(a.cast_mut());
    let kind = ci.kind as u32;
    let typid = ci.arg_type as u32;
    let jleaf = ci.json_leaf as i32;
    let gf = query::guc_flags();
    let exact_float = (gf.flags & (1 << 5)) != 0;

    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 22; // class + dkey + arg_val + path_avg_needs_check(a)
    ca.u[1] = typid as u64;
    ca.p[0] = a.cast_mut();
    backend::sift_range::op_sift_call(&mut ca)?;
    Ok(agg_kind_takes_col(
        kind,
        jleaf,
        ca.u[0] as u32,
        typid == FLOAT4OID,
        typid == NUMERICOID,
        typid == TEXTOID,
        (ca.u[1] & 1) != 0,
        (ca.u[1] & 2) != 0,
        exact_float,
        check_path_avg,
        (ca.u[1] & 4) != 0,
    ))
}
