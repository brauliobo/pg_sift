//! Replaces `src/host_pg/plan_bridge_rules.c`:
//! arm normal-cost notes, TID bounds, aggregate kind classification,
//! 23-pass CTE rewrite scheduler, grouping-sets constant keys,
//! `sift_pt_list_dispatch`, `<> ALL` / `HAVING <-> WHERE` / shared-fact-reduce shims.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_MAX, SAGG_MIN, SAGG_STRING_AGG};
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID};

use sift_host::SiftError;
use sift_plan_ir::{
    agg_kind_from_catalog_name, agg_kind_takes, agg_kind_takes_col, tid_column_first, tid_narrow,
};
use sift_planner::{
    const_key_all_sets_have, const_key_same_set_presence, path_cost_at_k, rewrite_apply_role,
    rewrite_pass_at,
};

use crate::agg2_planner_ffi::plan_tail_ops_ffi::sift_rs_pt_notnull_relkind_ok;

use super::misc_plan::is_agg_path_rs;
use super::refuse::{arm_cost_note_rs, arms_noted};
use super::{
    PB_CALL_AGG_KIND, PB_CALL_AGG_KIND_CONST, PB_CALL_AGG_KIND_TAKES, PB_CALL_AGG_KIND_TAKES_COL,
    PB_CALL_ARM_PLAN_NOTE, PB_CALL_CONST_GROUPING_OK, PB_CALL_CONST_KEY_GROUPINGS,
    PB_CALL_CONST_KEYS_AS_WRITTEN, PB_CALL_CONST_KEYS_OUTPUT, PB_CALL_FLOAT_FACTOR_SUM,
    PB_CALL_NORMAL_COST, PB_CALL_NOTE_NORMAL, PB_CALL_PT_LIST_DISPATCH,
    PB_CALL_SHARED_FLATTEN_VARS, PB_CALL_TID_QUAL, PBO_CAT_OID, PBO_CAT_STR, PBO_EXPR_BUILD,
    PBO_EXPR_EXTRACT, PBO_LIST, PBO_MEM, PBO_PRED, PBO_REL_OPEN_CLOSE, PBO_REWRITE_PASS,
    PBO_SHARED_REDUCE_EXT, PBO_SIFT_PLAN_CALL, PBO_SYSCACHE, PBQ_AGG_CALL_INFO, PBQ_AGGPLAN_INFO,
    PBQ_AGGREF_INFO, PBQ_CONST_INFO, PBQ_GUC_FLAGS, PBQ_MEM_CONTEXT_INFO, PBQ_MISC_NODE_INFO,
    PBQ_NODE_SET_PTR, PBQ_OP_FUNC_INFO, PBQ_PATH_EXTRA, PBQ_PATH_INFO, PBQ_PLANNER_INFO,
    PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS, PBQ_REL_INFO, PBQ_RESTRICT_INFO, PBQ_RTE_INFO,
    PBQ_RTE_IS_GROUP, PBQ_SGC_INFO, PBQ_SPEC_INFO, PBQ_SPEC_WRITE, PBQ_TLE_INFO, PBQ_VAR_INFO,
    SiftPbLeafArgs, TAG_AGGREF, TAG_CONST, TAG_CUSTOM_PATH, TAG_GATHER_MERGE_PATH, TAG_GATHER_PATH,
    TAG_GROUPINGFUNC, TAG_JOINEXPR, TAG_OPEXPR, TAG_PHV, TAG_PROJ_PATH, TAG_QUERY, TAG_RTE,
    TAG_SUBLINK, TAG_VAR, bms_membership, list_len, list_member_int, list_member_ptr, list_nth,
    list_nth_int, list_nth_oid, node_tag, pb_op, pb_q, pg_cat_oid, pg_cat_str, pg_check_interrupts,
    pg_copy_object, pg_equal, pg_expr_mut, pg_expr_walk, pg_lappend, pg_list_make1, pg_list_op,
    pg_pred, pg_query_walk,
};

const PG_CATALOG_NAMESPACE: u32 = 11;
const SIFT_AGG_TID_END: u64 = 1u64 << 48;
const SELF_ITEM_POINTER_ATTNO: i16 = -1;
const TIDOID: u32 = 27;
const AGGKIND_NORMAL: u64 = b'n' as u64;
const RELOPT_BASEREL: u64 = 0;
const BMS_SINGLETON: u64 = 1;
const RTE_SUBQUERY: u64 = 1;
const JOIN_LEFT: u64 = 1;
const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;

// PG operator / function OIDs (stable built-ins)
const TID_EQ_OP: u32 = 387;
const TID_LT_OP: u32 = 2799;
const TID_LE_OP: u32 = 2801;
const TID_GT_OP: u32 = 2800;
const TID_GE_OP: u32 = 2802;
const F_SUM_FLOAT4: u64 = 2110;
const F_SUM_FLOAT8: u64 = 2111;
const F_FLOAT4MUL: u64 = 202;
const F_FLOAT8MUL: u64 = 216;
const F_FLOAT48MUL: u64 = 279;
const F_FLOAT84MUL: u64 = 283;
const F_MIN_INT2: u64 = 2133;
const F_MIN_INT4: u64 = 2132;
const F_MIN_INT8: u64 = 2131;
const F_MAX_INT2: u64 = 2117;
const F_MAX_INT4: u64 = 2116;
const F_MAX_INT8: u64 = 2115;
const F_INT2EQ: u64 = 63;
const F_INT4EQ: u64 = 65;
const F_INT8EQ: u64 = 467;
const F_INT2LT: u64 = 64;
const F_INT4LT: u64 = 66;
const F_INT8LT: u64 = 469;
const F_STRING_AGG_TEXT_TEXT: u64 = 3538;
const AGG_REFUSE_KEY: u32 = 5;

const QFEAT_EX_HAVING_AGGS: u8 = 1 << 0;
const QFEAT_EX_DIST_AGG: u8 = 1 << 1;
const QFEAT_EX_MULTI_REL: u8 = 1 << 2;
const QFEAT_EX_HAS_AGGS: u8 = 1 << 3;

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

pub(crate) fn on_normal_rels_reset(arg: *mut c_void) {
    NORMAL_RELS.with(|r| {
        let mut st = r.borrow_mut();
        if st.cx == arg {
            st.rels.clear();
            st.cx = ptr::null_mut();
        }
    });
}

pub(crate) fn path_is_agg_rs(mut p: *const c_void) -> bool {
    loop {
        match node_tag(p) {
            TAG_PROJ_PATH | TAG_GATHER_PATH | TAG_GATHER_MERGE_PATH => {
                let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
                p = pe.p[0];
            }
            TAG_CUSTOM_PATH => return is_agg_path_rs(p),
            _ => return false,
        }
    }
}

/// Direct C-ABI replacement for `sift_agg_path_is_agg`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_path_is_agg(p: *const c_void) -> bool {
    path_is_agg_rs(p)
}

fn pathlist_normal_cost(rel: *const c_void, k: f64) -> f64 {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let pathlist = ri.p[3];
    let mut c = -1.0;
    for i in 0..list_len(pathlist) {
        let path = list_nth(pathlist, i);
        if path_is_agg_rs(path) {
            continue;
        }
        let pi = super::pb_q1(PBQ_PATH_INFO, path);
        let at_k = path_cost_at_k(pi.d[1], pi.d[2], pi.d[0], k);
        if c < 0.0 || at_k < c {
            c = at_k;
        }
    }
    c
}

pub(crate) fn note_normal_rs(rel: *const c_void) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let c = pathlist_normal_cost(rel, -1.0);
    if c < 0.0 {
        return Ok(());
    }
    let mc = super::pb_q1(PBQ_MEM_CONTEXT_INFO, rel.cast_mut());
    let cx = mc.p[0];
    let need_reg = NORMAL_RELS.with(|r| r.borrow().cx != cx);
    if need_reg {
        let ra = super::pb_op1(PBO_MEM, 8, cx)?;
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

pub(crate) fn normal_cost_rs(rel: *const c_void, k: f64) -> f64 {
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

pub(crate) fn arm_plan_note_rs(
    arm: *const c_char,
    p: *const c_void,
    scan: f64,
    join_rows: f64,
) -> Result<(), SiftError> {
    let mut pa = SiftPbLeafArgs::default();
    pa.u[0] = 17; // compute kept = sift_agg_plan_read_share + restore route->share + extract fields
    pa.p[0] = p.cast_mut();
    pa.d[0] = join_rows;
    pb_op(PBO_SIFT_PLAN_CALL, &mut pa)?;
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
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, clause.cast_mut());
    if list_len(oi.p[0]) != 2 {
        return None;
    }
    let l = list_nth(oi.p[0], 0);
    let r = list_nth(oi.p[0], 1);
    let is_tid_var = |n: *const c_void| -> bool {
        if node_tag(n) != TAG_VAR {
            return false;
        }
        let vi = super::pb_q1(PBQ_VAR_INFO, n.cast_mut());
        vi.u[0] as u32 == relid && vi.u[2] == 0 && vi.i[0] as i16 == SELF_ITEM_POINTER_ATTNO
    };
    let is_tid_const = |n: *const c_void| -> Option<u64> {
        if node_tag(n) != TAG_CONST {
            return None;
        }
        let ci = super::pb_q1(PBQ_CONST_INFO, n.cast_mut());
        if ci.u[0] as u32 == TIDOID && ci.u[1] == 0 {
            Some(ci.u[3]) // packed tid key (blk << 16 | off)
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
    let code = tid_column_first(tid_op_code(oi.u[0] as u32), left);
    if code == 0 { None } else { Some((code, key)) }
}

pub(crate) fn tid_bounds_rs(
    relid: u32,
    clauses: *const c_void,
) -> Result<(bool, u64, u64, *mut c_void), SiftError> {
    let mut bounded = false;
    let mut lo = 0u64;
    let mut hi = SIFT_AGG_TID_END;
    let mut rest: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses) {
        let ri = list_nth(clauses, i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        let pseudoconst = (rii.u[0] & 1) != 0;
        if !pseudoconst && let Some((code, key)) = tid_bound(relid, rii.p[0]) {
            tid_narrow(code, key, &mut lo, &mut hi);
            bounded = true;
        } else {
            rest = pg_lappend(rest, ri)?;
        }
    }
    Ok((bounded, lo, hi, rest))
}

pub(crate) fn tid_qual_rs(p: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p);
    let root = api.p[0];
    let rel = api.p[1];
    let xseed = api.p[4];
    let in_filter = (api.u[0] & 1) != 0;
    let batch_ok = (api.u[0] & 2) != 0;
    let xseed_unnest = (api.u[0] & 4) != 0;
    let xseed_ndims = api.i[0];

    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let narrows = if !xseed.is_null() && xseed_unnest {
        xseed_ndims == 0 && batch_ok
    } else {
        !xseed.is_null() || bms_membership(pi.p[1]) == BMS_SINGLETON
    };

    let reli = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = reli.u[1] as u32;
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, relid as u64);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    let inh = (rti.u[2] & 1) != 0;

    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    if inh || !narrows || in_filter || reli.u[0] != RELOPT_BASEREL {
        return Ok(false);
    }
    let Some((code, key)) = tid_bound(relid, rii.p[0]) else {
        return Ok(false);
    };
    let mut sp = SiftPbLeafArgs::default();
    sp.p[0] = api.p[2]; // &p->spec
    pb_q(PBQ_SPEC_INFO, &mut sp);
    let tid_range = (sp.u[3] & 1) != 0;
    let mut tid_lo = sp.u[4];
    let mut tid_hi = if tid_range { sp.u[5] } else { SIFT_AGG_TID_END };
    tid_narrow(code, key, &mut tid_lo, &mut tid_hi);
    let mut sw = SiftPbLeafArgs::default();
    sw.u[0] = 0; // write tid_range=true, tid_lo, tid_hi
    sw.p[0] = api.p[2];
    sw.u[1] = tid_lo;
    sw.u[2] = tid_hi;
    pb_q(PBQ_SPEC_WRITE, &mut sw);
    Ok(true)
}

// ============================================================================
// 3. Aggregate Kind Classification
// ============================================================================

fn float_special_factor(n: *const c_void) -> Result<bool, SiftError> {
    if node_tag(n) != TAG_CONST {
        return Ok(!pg_pred(1, n, ptr::null(), 0)?); // !contain_var_clause
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, n.cast_mut());
    if ci.u[1] != 0 {
        return Ok(false);
    }
    let x = ci.d[0];
    Ok(!x.is_finite() || x == 0.0)
}

pub(crate) fn float_factor_sum_rs(a: *const c_void) -> Result<bool, SiftError> {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    if ai.u[0] != F_SUM_FLOAT4 && ai.u[0] != F_SUM_FLOAT8 {
        return Ok(false);
    }
    let te = list_nth(ai.p[0], 0);
    let ti = super::pb_q1(PBQ_TLE_INFO, te);
    let op = ti.p[0];
    if node_tag(op) != TAG_OPEXPR {
        return Ok(false);
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, op);
    let func = pg_cat_oid(0, oi.u[0], 0, 0, 0)?; // get_opcode
    if !matches!(
        func,
        F_FLOAT4MUL | F_FLOAT8MUL | F_FLOAT48MUL | F_FLOAT84MUL
    ) {
        return Ok(false);
    }
    Ok(float_special_factor(list_nth(oi.p[0], 0))? || float_special_factor(list_nth(oi.p[0], 1))?)
}

fn distinct_int_extrema(a: *const c_void) -> Result<Option<u32>, SiftError> {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    let aggfnoid = ai.u[0];
    let aggtype = ai.u[3] as u32;
    let aggstar = (ai.u[4] & 1) != 0;
    let args = ai.p[0];
    let aggdistinct = ai.p[2];
    let aggargtypes = ai.p[4];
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
    let ti = super::pb_q1(PBQ_TLE_INFO, list_nth(args, 0));
    let si = super::pb_q1(PBQ_SGC_INFO, list_nth(aggdistinct, 0));
    let et = super::pb_op1(PBO_EXPR_EXTRACT, 19, ti.p[0])?;
    if aggtype != typid
        || list_nth_oid(aggargtypes, 0) != typid
        || (et.u[0] as u32) != typid
        || ti.u[0] == 0
        || si.u[0] != ti.u[0]
        || si.u[1] == 0
    {
        return Ok(None);
    }
    if pg_cat_oid(0, si.u[1], 0, 0, 0)? != eq {
        return Ok(None);
    }
    if si.u[2] != 0 && pg_cat_oid(0, si.u[2], 0, 0, 0)? != lt {
        return Ok(None);
    }
    Ok(Some(k))
}

pub(crate) fn agg_kind_rs(a: *const c_void, kind_out: *mut u32) -> Result<bool, SiftError> {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    let aggfnoid = ai.u[0];
    let aggkind = ai.u[1];
    let aggstar = (ai.u[4] & 1) != 0;
    let aggvariadic = (ai.u[4] & 2) != 0;
    let aggorder = ai.p[1];
    let aggdistinct = ai.p[2];
    let aggfilter = ai.p[3];
    let aggargtypes = ai.p[4];

    let name_p = pg_cat_str(4, aggfnoid, 0, ptr::null())?; // get_func_name
    let ns = pg_cat_oid(10, aggfnoid, 0, 0, 0)? as u32; // get_func_namespace
    let ad = super::pb_op1(PBO_SIFT_PLAN_CALL, 18, a.cast_mut())?;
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
        pb_op(PBO_SIFT_PLAN_CALL, &mut ek)?;
        if ek.u[0] != 0 {
            // SAFETY: caller provides writable `kind_out`.
            unsafe { *kind_out = ek.u[1] as u32 };
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn agg_kind_with_const_rs(a: *const c_void, g: *mut c_void) -> Result<bool, SiftError> {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    if ai.u[0] != F_STRING_AGG_TEXT_TEXT || !ai.p[1].is_null() || !ai.p[2].is_null() {
        return Ok(false);
    }
    let ti = super::pb_q1(PBQ_TLE_INFO, list_nth(ai.p[0], 1));
    let sep = ti.p[0];
    if node_tag(sep) != TAG_CONST {
        return Ok(false);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 20; // set g->kind = SAGG_STRING_AGG, g->sep = constisnull ? NULL : DatumGetTextPP
    ca.p[0] = g;
    ca.p[1] = sep;
    ca.u[1] = SAGG_STRING_AGG as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    Ok(true)
}

pub(crate) fn agg_kind_takes_rs(kind: u32, typid: u32) -> Result<bool, SiftError> {
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 21; // sift_agg_class, sift_dkey_datum_type, sift_agg_arg_val_type
    ca.u[1] = typid as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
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

pub(crate) fn agg_kind_takes_col_rs(
    a: *const c_void,
    check_path_avg: bool,
) -> Result<bool, SiftError> {
    let ci = super::pb_q1(PBQ_AGG_CALL_INFO, a.cast_mut());
    let kind = ci.u[0] as u32;
    let typid = ci.u[1] as u32;
    let jleaf = ci.i[0] as i32;
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let exact_float = (gf.u[0] & (1 << 5)) != 0;

    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 22; // class + dkey + arg_val + path_avg_needs_check(a)
    ca.u[1] = typid as u64;
    ca.p[0] = a.cast_mut();
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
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
