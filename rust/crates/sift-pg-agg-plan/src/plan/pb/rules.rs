use super::backend::query;
use super::card::const_float;
use super::misc_plan::is_agg_path_rs;
use super::read::subpath;
use super::refuse::{arm_cost_note_rs, arms_noted};
use super::{Expr, PathOpt, backend, pg_lappend_ref, sys_ref};
use crate::pg::{NodeOpt, PlanRelOpt};
use crate::plan::consts::{
    AGGKIND_NORMAL, F_FLOAT8MUL, F_INT2EQ_WORD as F_INT2EQ, F_INT4EQ_WORD as F_INT4EQ, F_INT8EQ_WORD as F_INT8EQ,
    F_SUM_FLOAT4, F_SUM_FLOAT8, PG_CATALOG_NAMESPACE, RELOPT_BASEREL, SELF_ITEM_POINTER_ATTNO,
};
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{inspect, pg};
use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::HostRelOptInfo;
use sift_abi::agg::{SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_MAX, SAGG_MIN, SAGG_STRING_AGG};
use sift_abi::pg::{FLOAT4OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg::{self as sys, Node, NodeTag};
use sift_plan_ir::{agg_kind_from_catalog_name, agg_kind_takes, agg_kind_takes_col, tid_column_first, tid_narrow};
use sift_planner::path_cost_at_k;
const SIFT_AGG_TID_END: u64 = 1u64 << 48;
use crate::abi::consts::TIDOID;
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
struct NormalState {
    cx: *mut sift_abi::HostMemCtx,
    rels: Vec<(*const HostRelOptInfo, f64)>,
}
sift_pg_base::pg_backend_local! {
    static NORMAL_RELS: RefCell<NormalState> = RefCell::new(NormalState {
        cx: ptr::null_mut(),
        rels: Vec::new(),
    });
}
pub(crate) extern "C" fn on_normal_rels_reset(arg: *mut core::ffi::c_void) {
    NORMAL_RELS.with(|r| {
        let mut st = r.borrow_mut();
        if st.cx == arg.cast() {
            st.rels.clear();
            st.cx = ptr::null_mut();
        }
    });
}
pub fn path_is_agg_rs(mut path: PathOpt<'_>) -> bool {
    while let Some(p) = path {
        match p.tag() {
            NodeTag::T_ProjectionPath | NodeTag::T_GatherPath | NodeTag::T_GatherMergePath => path = subpath(p),
            NodeTag::T_CustomPath => return is_agg_path_rs(path),
            _ => break,
        }
    }
    false
}
fn pathlist_normal_cost(rel: PlanRelOpt<'_>, k: f64) -> f64 {
    let Some(rel) = sys_ref(rel) else { return -1.0 };
    RelationPaths::inspect(rel, |lists| {
        let mut c = -1.0;
        for path in lists.paths().of::<sys::Path>() {
            if path_is_agg_rs(Some(path)) {
                continue;
            }
            let at_k = path_cost_at_k(path.startup_cost(), path.total_cost(), path.rows(), k);
            if c < 0.0 || at_k < c {
                c = at_k;
            }
        }
        c
    })
}
pub fn note_normal_rs(rel: PlanRelOpt<'_>) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let c = pathlist_normal_cost(rel, -1.0);
    if c < 0.0 {
        return Ok(());
    }
    let mc = crate::plan::host::pg::chunk_context(rel.as_ptr().cast());
    let cx = mc;
    let need_reg = NORMAL_RELS.with(|r| r.borrow().cx != cx.cast());
    if need_reg {
        unsafe { sift_pg_base::pg::McxtRef::from_raw(cx.cast()).on_reset(on_normal_rels_reset, cx.cast())? };
        NORMAL_RELS.with(|r| {
            let mut st = r.borrow_mut();
            st.rels.clear();
            st.cx = cx.cast();
        });
    }
    NORMAL_RELS.with(|r| {
        let mut st = r.borrow_mut();
        if let Some((_, cost)) = st.rels.iter_mut().find(|(x, _)| *x == rel.as_ptr()) {
            *cost = cost.min(c);
        } else {
            st.rels.push((rel.as_ptr().cast_const(), c));
        }
    });
    Ok(())
}
pub fn normal_cost_rs(rel: PlanRelOpt<'_>, k: f64) -> f64 {
    let c = pathlist_normal_cost(rel, k);
    if c < 0.0 && k < 0.0 && arms_noted() {
        return NORMAL_RELS
            .with(|r| r.borrow().rels.iter().find(|(x, _)| *x == rel.as_ptr()).map_or(c, |(_, cost)| *cost));
    }
    c
}
pub fn arm_plan_note_rs(arm: Option<&CStr>, p: NodeOpt<'_>, scan: f64, join_rows: f64) -> Result<(), SiftError> {
    unsafe {
        let pa = backend::sift_range::read_estimate(p, join_rows)?;
        if !arms_noted() {
            return Ok(());
        }
        let kept = pa.read_share;
        let has_scan = (pa.has_scan & 1) != 0;
        let idx_oid = pa.oid;
        let rows_in_units = pa.input_rows;
        let granule_rows = pa.granules;
        let key_runs = pa.key_runs;
        let key_share = pa.key_share;
        let why_p = pa.reason.cast::<c_char>();
        let mut note = String::new();
        if has_scan {
            let rname_p = pg::relation_name(idx_oid)?.cast::<core::ffi::c_char>();
            let rname = super::cstr_opt(rname_p).unwrap_or("");
            let gran = (rows_in_units / granule_rows.max(1.0)).ceil();
            note.push_str(&format!("idx={rname}, granules_est={gran:.0}, rows_in_units={rows_in_units:.0}, "));
        }
        if key_runs > 0 {
            note.push_str(&format!("key_share={key_share:.3}, "));
        }
        note.push_str(&format!("kept_share={kept:.3}"));
        if let Some(why) = super::cstr_opt(why_p) {
            note.push_str(&format!(", scope_route rejected: {why}"));
        }
        let arm_s = arm.and_then(|arm| arm.to_str().ok()).unwrap_or("");
        arm_cost_note_rs(arm_s, scan, &note)
    }
}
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
fn tid_bound(relid: u32, clause: Expr<'_>) -> Option<(u8, u64)> {
    let op = clause.filter(|c| c.tag() == NodeTag::T_OpExpr)?.cast::<sys::OpExpr>()?;
    let args = op.args();
    if args.len() != 2 {
        return None;
    }
    let (l, r) = (args.get(0), args.get(1));
    let is_tid_var = |n: Expr<'_>| {
        n.and_then(PgRef::cast::<sys::Var>).is_some_and(|var| {
            var.varno() as u32 == relid && var.varlevelsup() == 0 && var.varattno() == SELF_ITEM_POINTER_ATTNO
        })
    };
    let tid_const = |n: Expr<'_>| {
        let constant = n.and_then(PgRef::cast::<sys::Const>)?;
        // The packed tid key: blk << 16 | off.
        (constant.consttype() == TIDOID && !constant.constisnull()).then(|| inspect::tid(constant))
    };
    let left = is_tid_var(l);
    let key = if left {
        tid_const(r)?
    } else if is_tid_var(r) {
        tid_const(l)?
    } else {
        return None;
    };
    let code = tid_column_first(tid_op_code(op.opno()), left);
    if code == 0 { None } else { Some((code, key)) }
}
pub fn tid_bounds_rs(
    relid: u32,
    clauses: PgListRef<'_, Node>,
) -> Result<(bool, u64, u64, PgListRef<'_, Node>), SiftError> {
    let (mut bounded, mut lo) = (false, 0u64);
    let mut hi = SIFT_AGG_TID_END;
    let mut rest = PgListRef::NIL;
    for item in clauses {
        let restriction = item.and_then(PgRef::cast::<sys::RestrictInfo>).filter(|r| !r.pseudoconstant());
        if let Some((code, key)) = restriction.and_then(|r| tid_bound(relid, r.clause())) {
            tid_narrow(code, key, &mut lo, &mut hi);
            bounded = true;
        } else {
            rest = pg_lappend_ref(rest, item)?;
        }
    }
    Ok((bounded, lo, hi, rest))
}
pub fn tid_qual_rs(p: NodeOpt<'_>, ri: NodeOpt<'_>) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let (root, rel, xseed) = (api.root, api.rel, api.seed);
    let in_filter = (api.flags & 1) != 0;
    let batch_ok = (api.flags & 2) != 0;
    let xseed_unnest = (api.flags & 4) != 0;
    let xseed_ndims = api.dimensions;
    // SAFETY: the plan holds its planner state and relation.
    let (root, rel) = unsafe { (PgRef::<sys::PlannerInfo>::from_raw(root.cast()), PgRef::from_raw(rel)) };
    let narrows = if !xseed.is_null() && xseed_unnest {
        xseed_ndims == 0 && batch_ok
    } else {
        let bases = root.map_or(PgSet::EMPTY, |root| root.all_baserels());
        !xseed.is_null() || bases.iter().take(2).count() == 1
    };
    let Some(rel) = sys_ref(rel) else {
        return Ok(false);
    };
    let relid = rel.relid();
    let inh = root.and_then(|root| root.rte(relid)).is_some_and(|rte| rte.inh());
    let base = u64::from(rel.reloptkind().0) == RELOPT_BASEREL;
    if inh || !narrows || in_filter || !base {
        return Ok(false);
    }
    let clause = super::typed::<sys::RestrictInfo>(ri).and_then(|r| r.clause());
    let Some((code, key)) = tid_bound(relid, clause) else {
        return Ok(false);
    };
    let sp = query::node_fields::spec_info(api.spec);
    let tid_range = (sp.tid_range & 1) != 0;
    let mut tid_lo = sp.tid_lo;
    let mut tid_hi = if tid_range { sp.tid_hi } else { SIFT_AGG_TID_END };
    tid_narrow(code, key, &mut tid_lo, &mut tid_hi);
    query::node_fields::set_tid_range(api.spec, tid_lo, tid_hi);
    Ok(true)
}
fn float_special_factor(n: Expr<'_>) -> Result<bool, SiftError> {
    let Some(constant) = n.and_then(PgRef::cast::<sys::Const>) else {
        return Ok(pg::ast_has_vars(n.as_ptr().cast())? == 0); // !contain_var_clause
    };
    if constant.constisnull() {
        return Ok(false);
    }
    let x = const_float(constant);
    Ok(!x.is_finite() || x == 0.0)
}
/// The expression of the aggregate argument at `index`.
fn argument<'a>(agg: PgRef<'a, sys::Aggref>, index: usize) -> Option<PgRef<'a, sys::TargetEntry>> {
    agg.args().get(index).and_then(PgRef::cast)
}
pub fn float_factor_sum_rs(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(agg) = super::typed::<sys::Aggref>(a) else {
        return Ok(false);
    };
    let function = u64::from(agg.aggfnoid());
    if function != F_SUM_FLOAT4 && function != F_SUM_FLOAT8 {
        return Ok(false);
    }
    let value = argument(agg, 0).and_then(|te| te.expr());
    let Some(op) = value.filter(|v| v.tag() == NodeTag::T_OpExpr).and_then(PgRef::cast::<sys::OpExpr>) else {
        return Ok(false);
    };
    let func = pg::operator_info(op.opno().into())?.function; // get_opcode
    if !matches!(func, F_FLOAT4MUL | F_FLOAT8MUL | F_FLOAT48MUL | F_FLOAT84MUL) {
        return Ok(false);
    }
    Ok(float_special_factor(op.args().get(0))? || float_special_factor(op.args().get(1))?)
}
fn distinct_int_extrema(agg: PgRef<'_, sys::Aggref>) -> Result<Option<u32>, SiftError> {
    if agg.aggstar() || agg.args().len() != 1 || agg.aggargtypes().len() != 1 || agg.aggdistinct().len() != 1 {
        return Ok(None);
    }
    let (typid, eq, lt, k) = match u64::from(agg.aggfnoid()) {
        F_MIN_INT2 => (INT2OID, F_INT2EQ, F_INT2LT, SAGG_MIN),
        F_MIN_INT4 => (INT4OID, F_INT4EQ, F_INT4LT, SAGG_MIN),
        F_MIN_INT8 => (INT8OID, F_INT8EQ, F_INT8LT, SAGG_MIN),
        F_MAX_INT2 => (INT2OID, F_INT2EQ, F_INT2LT, SAGG_MAX),
        F_MAX_INT4 => (INT4OID, F_INT4EQ, F_INT4LT, SAGG_MAX),
        F_MAX_INT8 => (INT8OID, F_INT8EQ, F_INT8LT, SAGG_MAX),
        _ => return Ok(None),
    };
    let sort = agg.aggdistinct().get(0).and_then(PgRef::cast::<sys::SortGroupClause>);
    let (Some(entry), Some(sort)) = (argument(agg, 0), sort) else {
        return Ok(None);
    };
    let et = pg::expression_info(entry.expr().as_ptr().cast())?.ty;
    if agg.aggtype() != typid
        || agg.aggargtypes().get(0) != Some(typid)
        || (et as u32) != typid
        || entry.ressortgroupref() == 0
        || sort.tle_sort_group_ref() != entry.ressortgroupref()
        || sort.eqop() == 0
    {
        return Ok(None);
    }
    if pg::operator_info(sort.eqop().into())?.function != eq {
        return Ok(None);
    }
    if sort.sortop() != 0 && pg::operator_info(sort.sortop().into())?.function != lt {
        return Ok(None);
    }
    Ok(Some(k))
}
pub fn agg_kind_rs(a: Option<PgRef<'_, sys::Aggref>>, kind_out: &mut u32) -> Result<bool, SiftError> {
    let Some(agg) = a else {
        return Ok(false);
    };
    let aggfnoid = u64::from(agg.aggfnoid());
    let filtered = agg.aggfilter().is_some();
    let distinct = !agg.aggdistinct().is_empty();
    let name_p = pg::function_info(aggfnoid)?.name.cast::<core::ffi::c_char>(); // get_func_name
    let ns = pg::function_info(aggfnoid)?.namespace as u32; // get_func_namespace
    // SAFETY: the hook reads the live Aggref.
    let argdir = unsafe { crate::hooks::argext_aggref_dir(agg.as_ptr().cast()) }?;
    if argdir >= 0 {
        *kind_out = if argdir == 1 { SAGG_ARG_MAX } else { SAGG_ARG_MIN };
        return Ok(!filtered);
    }
    let node = crate::pg::opt_abi(Some(agg));
    if ns != PG_CATALOG_NAMESPACE
        || name_p.is_null()
        || filtered
        || !agg.aggorder().is_empty()
        || agg.aggkind() as u64 != AGGKIND_NORMAL
        || agg.aggvariadic()
        || float_factor_sum_rs(node)?
    {
        return Ok(false);
    }
    // SAFETY: the function name is a string in the planner context.
    let name = unsafe { sift_pg_base::guard::cstr_or_empty(name_p) };
    if let Some(k) = agg_kind_from_catalog_name(name, agg.aggstar(), distinct) {
        *kind_out = k;
        return Ok(true);
    }
    if distinct {
        if let Some(k) = distinct_int_extrema(agg)? {
            *kind_out = k;
            return Ok(true);
        }
        return Ok(false);
    }
    if agg.aggargtypes().len() == 1 {
        let argtype = agg.aggargtypes().get(0).unwrap_or(0);
        // SAFETY: the name is the live string above.
        let ek = unsafe { backend::sift_range::aggregate_kind(PgRef::from_raw(name_p.cast()), argtype.into())? };
        if ek.matched != 0 {
            *kind_out = ek.kind as u32;
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn agg_kind_with_const_rs(a: NodeOpt<'_>, g: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(agg) = super::typed::<sys::Aggref>(a) else {
        return Ok(false);
    };
    if u64::from(agg.aggfnoid()) != F_STRING_AGG_TEXT_TEXT
        || !agg.aggorder().is_empty()
        || !agg.aggdistinct().is_empty()
    {
        return Ok(false);
    }
    let sep = argument(agg, 1).and_then(|te| te.expr()).filter(|sep| sep.tag() == NodeTag::T_Const);
    let Some(sep) = sep else {
        return Ok(false);
    };
    backend::sift_range::set_call_kind(g, crate::pg::opt_abi(Some(sep)), SAGG_STRING_AGG as u64)?;
    Ok(true)
}
pub fn agg_kind_takes_rs(kind: u32, typid: u32) -> Result<bool, SiftError> {
    let ca = backend::sift_range::type_features(None, typid as u64)?;
    Ok(agg_kind_takes(
        kind,
        ca.class as u32,
        typid == FLOAT4OID,
        typid == NUMERICOID,
        typid == TEXTOID,
        (ca.flags & 1) != 0,
        (ca.flags & 2) != 0,
    ))
}
pub fn agg_kind_takes_col_rs(a: NodeOpt<'_>, check_path_avg: bool) -> Result<bool, SiftError> {
    let ci = query::node_fields::agg_call_info(a);
    let (kind, typid, jleaf) = (ci.kind as u32, ci.arg_type as u32, ci.json_leaf as i32);
    let gf = query::guc_flags();
    let exact_float = (gf.flags & (1 << 5)) != 0;
    let ca = backend::sift_range::type_features(a, typid as u64)?;
    Ok(agg_kind_takes_col(
        kind,
        jleaf,
        ca.class as u32,
        typid == FLOAT4OID,
        typid == NUMERICOID,
        typid == TEXTOID,
        (ca.flags & 1) != 0,
        (ca.flags & 2) != 0,
        exact_float,
        check_path_avg,
        (ca.flags & 4) != 0,
    ))
}
