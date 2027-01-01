use crate::abi::consts;
use crate::pg::{NodeOpt, planner_node, planner_operator};
use crate::plan::fields::{Child, child, field};
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr, node_tags, read};
use crate::plan::host::inspect;
pub use crate::plan::host::join::u2p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_agg_exec::abi::win_topn;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod catalog;
#[cfg(feature = "host-pg")]
mod planner;
#[cfg(feature = "host-pg")]
pub mod set;
pub(crate) use planner::*;
#[cfg(feature = "host-pg")]
pub mod throwing;

use crate::plan::host::fields::*;

#[inline]
pub fn pl_jc(jt: u64) -> u64 {
    match jt {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        _ => 9,
    }
}

#[inline]
pub fn pl_sc(st: u64) -> u64 {
    match st {
        0 => 0,
        1 => 1,
        2 => 2,
        4 => 3, // EXPR_SUBLINK
        n if n == u64::from(consts::ARRAY_SUBLINK) => 4,
        7 => 5, // CTE_SUBLINK
        _ => 9,
    }
}

#[inline]
pub fn pl_tag_code(n: Option<PgRef<'_, sys::Node>>) -> u64 {
    let n = n.as_ptr().cast::<PgNode>().cast_const();
    if n.is_null() {
        return 0;
    }
    sift_pg_sys::pg_rewrite_tag_code(read::node_tag(n.cast_mut()) as usize)
}

pub(crate) fn boolean(a: Option<PgRef<'_, sys::BoolExpr>>) -> [u64; 4] {
    let bop = read::bool_op(a);
    let args = read::bool_args(a).cast::<c_void>();
    [
        if bop == 0 {
            0
        } else if bop == 1 {
            1
        } else {
            2
        },
        (args) as usize as u64,
        0,
        0,
    ]
}

pub(crate) fn aggregate_options(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    let [at, ds, or, lvl, kd, st, va, da] = [
        a.and_then(|v| Child::node_opt(v.aggargtypes())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.aggdistinct())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.aggorder())).as_ptr() as u64,
        read::agg_levelsup(a),
        read::agg_kind(a),
        read::agg_star(a),
        read::agg_variadic(a),
        a.and_then(|v| Child::node_opt(v.aggdirectargs())).as_ptr() as u64,
    ];
    let fl = lvl
        | (u64::from(kd != u64::from(b'n')) << 16)
        | (u64::from(st != 0) << 24)
        | (u64::from(va != 0) << 25)
        | (u64::from(da != 0) << 26)
        | ((kd & 0xFF) << 32);
    [at, ds, or, fl]
}

pub(crate) fn aggregate_position(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    let [da, loc, ano] =
        [a.and_then(|v| Child::node_opt(v.aggdirectargs())).as_ptr() as u64, read::agg_location(a), read::agg_no(a)];
    [da, loc, ano & 0xFFFF_FFFF, 0]
}

pub(crate) fn set_operation(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let sop = a.op().0 as u64;
    let all = u64::from(a.all());
    let l = a.larg().as_ptr() as u64;
    let r = a.rarg().as_ptr() as u64;
    let ct = a.col_types().as_ptr() as u64;
    [u64::from(sop == 1) | (u64::from(all != 0) << 8), l, r, ct]
}

pub(crate) fn set_columns(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let tm = a.col_typmods().as_ptr() as u64;
    let co = a.col_collations().as_ptr() as u64;
    let gc = a.group_clauses().as_ptr() as u64;
    [tm, co, gc, 0]
}

pub(crate) fn sort_group(a: u64) -> [u64; 4] {
    sort_group_fields(planner_node(&u2p(a).cast()))
}
pub(crate) fn sort_group_fields(p: Option<PgRef<'_, sys::SortGroupClause>>) -> [u64; 4] {
    let Some(p) = p else { return [0; 4] };
    let rf = p.tle_sort_group_ref() as u64;
    let eq = p.eqop() as u64;
    let so = p.sortop() as u64;
    let nf = u64::from(p.nulls_first());
    let hb = u64::from(p.hashable());
    [rf, eq, so, u64::from(nf != 0) | (u64::from(hb != 0) << 1)]
}

pub(crate) fn cte(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_common_table_expr = crate::pg::planner_node::<sys::CommonTableExpr>(&p);
    let nm = p_common_table_expr.and_then(|v| Child::node_opt(v.ctename())).as_ptr() as u64;
    let q = p_common_table_expr.and_then(|v| Child::node_opt(v.ctequery())).as_ptr() as u64;
    let mat = p_common_table_expr.map(|v| v.ctematerialized().0).unwrap_or_default() as u64;
    let rec = u64::from(p_common_table_expr.map(|v| v.cterecursive()).unwrap_or_default());
    let rc = p_common_table_expr.map(|v| v.cterefcount()).unwrap_or_default() as u64;
    [
        nm,
        q,
        (if mat == 1 {
            1
        } else if mat == 2 {
            2
        } else {
            0
        }) | (u64::from(rec != 0) << 8),
        rc,
    ]
}

pub(crate) fn parameter(a: Option<PgRef<'_, sys::Param>>) -> [u64; 4] {
    let [pk, pid, pty] = [read::param_kind(a), read::param_id(a), read::param_type(a)];
    [if pk <= 2 { pk } else { 9 }, pid, pty, 0]
}

pub(crate) fn relabel(a: Option<PgRef<'_, sys::RelabelType>>) -> [u64; 4] {
    let Some(n) = a else { return [0; 4] };
    [n.arg().as_ptr() as u64, n.resulttype() as u64, n.resulttypmod() as u64, n.resultcollid() as u64]
}

pub(crate) fn coerce_io(a: Option<PgRef<'_, sys::CoerceViaIO>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let arg = a.arg().as_ptr() as u64;
    let rt = a.resulttype() as u64;
    let rc = a.resultcollid() as u64;
    [arg, rt, 0, rc]
}

pub(crate) fn case_expr(a: Option<PgRef<'_, sys::CaseExpr>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let arg = a.arg().as_ptr() as u64;
    let args = a.args().as_ptr() as u64;
    let def = a.defresult().as_ptr() as u64;
    let ct = a.casetype() as u64;
    let cc = a.casecollid() as u64;
    [arg, args, def, ct | (cc << 32)]
}

pub(crate) fn case_when(a: Option<PgRef<'_, sys::CaseWhen>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let e = a.expr().as_ptr() as u64;
    let res = a.result().as_ptr() as u64;
    [e, res, 0, 0]
}

pub(crate) fn arguments(a: Option<PgRef<'_, sys::Node>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>();
    match node_tags(p, false).1 {
        46 => {
            let p_array_expr = crate::pg::planner_node::<sys::ArrayExpr>(&p);
            let el = p_array_expr.and_then(|v| Child::node_opt(v.elements())).as_ptr() as u64;
            let et = p_array_expr.map(|v| v.element_typeid()).unwrap_or_default() as u64;
            let md = u64::from(p_array_expr.map(|v| v.multidims()).unwrap_or_default());
            [el, et, md, 0]
        }
        51 => [child!(&p, RowExpr, args).as_ptr() as u64, 0, 0, 0],
        50 => [child!(&p, CollateExpr, arg).as_ptr() as u64, 0, 0, 0],
        18 => [child!(&p, CoalesceExpr, args).as_ptr() as u64, 0, 0, 0],
        39 => [planner_operator(&p).map_or(0, |op| op.args().as_ptr() as u64), 0, 0, 0],
        _ => [0; 4],
    }
}

pub(crate) fn comparison(a: Option<PgRef<'_, sys::Node>>) -> [u64; 4] {
    let Some(node) = a else { return [0; 4] };
    if let Some(op) = node.cast::<sys::ScalarArrayOpExpr>() {
        [op.opno() as u64, op.inputcollid() as u64, op.args().as_ptr() as u64, u64::from(op.use_or())]
    } else if let Some((_, op)) = node.operator() {
        [op.opno() as u64, op.inputcollid() as u64, op.args().as_ptr() as u64, 0]
    } else {
        [0; 4]
    }
}

pub(crate) fn row_compare(a: Option<PgRef<'_, sys::RowCompareExpr>>) -> [u64; 4] {
    let rk = a.map_or(0, |n| inspect::row_kind(n));
    let opf = a.and_then(|v| Child::node_opt(v.opfamilies())).as_ptr() as u64;
    let la = a.and_then(|v| Child::node_opt(v.largs())).as_ptr() as u64;
    let rarg = a.and_then(|v| Child::node_opt(v.rargs())).as_ptr() as u64;
    [
        match rk {
            1 => 1,
            2 => 2,
            4 => 3,
            5 => 4,
            _ => 0,
        },
        opf,
        la,
        rarg,
    ]
}

pub(crate) fn row_collations(a: Option<PgRef<'_, sys::RowCompareExpr>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    [a.inputcollids().as_ptr() as u64, 0, 0, 0]
}

pub(crate) fn placeholder(a: Option<PgRef<'_, sys::PlaceHolderVar>>) -> [u64; 4] {
    let Some(n) = a else { return [0; 4] };
    [n.phexpr().as_ptr() as u64, n.phrels().as_ptr() as u64, n.phnullingrels().as_ptr() as u64, n.phlevelsup() as u64]
}

pub(crate) fn window_function(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_window_func = crate::pg::planner_node::<sys::WindowFunc>(&p);
    let fnid = p_window_func.map(|v| v.winfnoid()).unwrap_or_default() as u64;
    let ty = p_window_func.map(|v| v.wintype()).unwrap_or_default() as u64;
    let wr = p_window_func.map(|v| v.winref()).unwrap_or_default() as u64;
    let wa = u64::from(p_window_func.map(|v| v.winagg()).unwrap_or_default());
    let ws = u64::from(p_window_func.map(|v| v.winstar()).unwrap_or_default());
    let args = p_window_func.and_then(|v| Child::node_opt(v.args())).as_ptr() as u64;
    let flt = p_window_func.and_then(|v| Child::node_opt(v.aggfilter())).as_ptr() as u64;
    [fnid | (ty << 32), wr | (u64::from(wa != 0) << 32) | (u64::from(ws != 0) << 33), args, flt]
}

pub(crate) fn window_collation(a: Option<PgRef<'_, sys::WindowFunc>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let wc = a.wincollid() as u64;
    let ic = a.inputcollid() as u64;
    let loc = a.location() as u64;
    [wc, ic, loc, 0]
}

pub(crate) fn window_clause(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_window_clause = crate::pg::planner_node::<sys::WindowClause>(&p);
    let wr = p_window_clause.map(|v| v.winref()).unwrap_or_default() as u64;
    let fo = p_window_clause.map(|v| v.frame_options()).unwrap_or_default() as u64;
    let pc = p_window_clause.and_then(|v| Child::node_opt(v.partition_clause())).as_ptr() as u64;
    let oc = p_window_clause.and_then(|v| Child::node_opt(v.order_clause())).as_ptr() as u64;
    let so = p_window_clause.and_then(|v| Child::node_opt(v.start_offset())).as_ptr();
    let eo = p_window_clause.and_then(|v| Child::node_opt(v.end_offset())).as_ptr();
    [wr | ((fo & 0xFFFF_FFFF) << 32), pc, oc, u64::from(!so.is_null()) | (u64::from(!eo.is_null()) << 1)]
}

pub(crate) fn window_offsets(a: Option<PgRef<'_, sys::WindowClause>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let so = a.start_offset().as_ptr() as u64;
    let eo = a.end_offset().as_ptr() as u64;
    [so, eo, 0, 0]
}

pub(crate) fn interval(a: *mut PgNode) -> [u64; 4] {
    let p = a;
    let interval = inspect::interval(p);
    [interval.infinite, interval.month, interval.day, interval.time]
}

pub(crate) fn subplan(a: Option<PgRef<'_, sys::SubPlan>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let st = a.sub_link_type().0 as u64;
    let pid = a.plan_id() as u64;
    let nm = a.plan_name().map_or(0, |name| name.as_ptr() as u64);
    let uh = u64::from(a.use_hash_table());
    [pl_sc(st), pid, nm, uh]
}

pub(crate) fn subplan_inputs(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let Some(plan) = planner_node::<sys::SubPlan>(&p) else { return [0; 4] };
    [
        plan.testexpr().as_ptr() as u64,
        plan.args().as_ptr() as u64,
        plan.set_param().as_ptr() as u64,
        plan.startup_cost().to_bits(),
    ]
}

pub(crate) fn subplan_cost(a: Option<PgRef<'_, sys::SubPlan>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    [a.per_call_cost().to_bits(), 0, 0, 0]
}

pub(crate) fn special_join(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_special_join_info = crate::pg::planner_node::<sys::SpecialJoinInfo>(&p);
    let oj = p_special_join_info.map(|v| v.ojrelid()).unwrap_or_default() as u64;
    let jt = p_special_join_info.map(|v| v.jointype().0).unwrap_or_default() as u64;
    let ml = p_special_join_info.and_then(|v| Child::node_opt(v.min_lefthand())).as_ptr() as u64;
    let mr = p_special_join_info.and_then(|v| Child::node_opt(v.min_righthand())).as_ptr() as u64;
    [oj | (pl_jc(jt) << 32), ml, mr, 0]
}

pub(crate) fn restriction(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_restrict_info = crate::pg::planner_node::<sys::RestrictInfo>(&p);
    let cl = p_restrict_info.and_then(|v| Child::node_opt(v.clause())).as_ptr() as u64;
    let pc = u64::from(p_restrict_info.map(|v| v.pseudoconstant()).unwrap_or_default());
    let pd = u64::from(p_restrict_info.map(|v| v.is_pushed_down()).unwrap_or_default());
    let sl = p_restrict_info.map(|v| v.security_level()).unwrap_or_default() as u64;
    let orel = p_restrict_info.and_then(|v| Child::node_opt(v.outer_relids())).as_ptr() as u64;
    let crel = p_restrict_info.and_then(|v| Child::node_opt(v.clause_relids())).as_ptr() as u64;
    [cl, u64::from(pc != 0) | (u64::from(pd != 0) << 1) | (sl << 8), orel, crel]
}

pub(crate) fn grouping_function(a: Option<PgRef<'_, sys::GroupingFunc>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    let rf = a.refs().as_ptr() as u64;
    let lv = a.agglevelsup() as u64;
    [rf, lv, 0, 0]
}

pub(crate) fn json_expr(a: Option<PgRef<'_, sys::JsonExpr>>) -> [*mut PgNode; 4] {
    let fe = a.and_then(|v| Child::node_opt(v.formatted_expr())).as_ptr();
    let ps = a.and_then(|v| Child::node_opt(v.path_spec())).as_ptr();
    let pv = a.and_then(|v| Child::node_opt(v.passing_values())).as_ptr();
    [fe, ps, pv, ptr::null_mut()]
}

pub(crate) fn json_defaults(a: Option<PgRef<'_, sys::JsonExpr>>) -> [u64; 4] {
    let Some(json) = a else { return [0; 4] };
    let oe = json.on_empty().cast::<PgNode>();
    let oer = json.on_error().cast::<PgNode>();
    [
        u64::from(!oe.is_null()),
        if !oe.is_null() { fd_get(oe, FD_JSONBEHAVIOR_EXPR) } else { 0 },
        u64::from(!oer.is_null()),
        if !oer.is_null() { fd_get(oer, FD_JSONBEHAVIOR_EXPR) } else { 0 },
    ]
}

pub(crate) fn range_function(a: Option<PgRef<'_, sys::RangeTblFunction>>) -> [*mut PgNode; 4] {
    [a.and_then(|v| Child::node_opt(v.funcexpr())).as_ptr(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()]
}

pub(crate) fn alternative_plans(a: NodeOpt<'_>) -> PgListRef<'_, PgNode> {
    crate::plan::cte::leaf::node_list(child!(a, AlternativeSubPlan, subplans))
}

pub(crate) fn string_value(a: Option<PgRef<'_, sys::String>>) -> [*mut PgNode; 4] {
    let p = a.as_ptr().cast::<PgNode>();
    [inspect::string_value(p), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()]
}

pub(crate) fn group_having(extra: PgRef<'_, PgNode>) -> Option<PgRef<'_, sift_pg_sys::Node>> {
    let qual = fd_ptr(extra.as_ptr().cast(), FD_GROUPPATHEXTRADATA_HAVINGQUAL);
    // SAFETY: the HAVING clause lives with the grouping inputs.
    unsafe { PgRef::from_raw(qual.cast()) }
}

pub(crate) fn equivalence_class(a: u64) -> [u64; 4] {
    let p = u2p(a);
    let p_equivalence_class = crate::pg::planner_node::<sys::EquivalenceClass>(&p);
    let hc = u64::from(p_equivalence_class.map(|v| v.ec_has_const()).unwrap_or_default());
    let hv = u64::from(p_equivalence_class.map(|v| v.ec_has_volatile()).unwrap_or_default());
    let opf = p_equivalence_class.and_then(|v| Child::node_opt(v.ec_opfamilies())).as_ptr() as u64;
    let co = p_equivalence_class.map(|v| v.ec_collation()).unwrap_or_default() as u64;
    let ms = p_equivalence_class.and_then(|v| Child::node_opt(v.ec_members())).as_ptr() as u64;
    [u64::from(hc != 0) | (u64::from(hv != 0) << 1), opf, co, ms]
}

pub(crate) fn member(a: Option<PgRef<'_, sys::EquivalenceMember>>) -> [u64; 4] {
    let Some(n) = a else { return [0; 4] };
    [n.em_expr().as_ptr() as u64, n.em_datatype() as u64, n.em_is_child() as u64, n.em_relids().as_ptr() as u64]
}

pub(crate) fn pathkey(a: Option<PgRef<'_, sys::PathKey>>) -> [u64; 4] {
    let opf = a.map(|v| v.pk_opfamily()).unwrap_or_default() as u64;
    let nf = u64::from(a.map(|v| v.pk_nulls_first()).unwrap_or_default());
    let ec = a.and_then(|v| Child::node_opt(v.pk_eclass())).as_ptr();
    let ec_equivalence_class = crate::pg::planner_node::<sys::EquivalenceClass>(&ec);
    let co = ec_equivalence_class.map(|v| v.ec_collation()).unwrap_or_default() as u64;
    let ms = ec_equivalence_class.and_then(|v| Child::node_opt(v.ec_members())).as_ptr() as u64;
    [opf | (u64::from(nf != 0) << 32), co, ms, (ec) as usize as u64]
}

pub(crate) fn append_relation(a: *mut PgNode) -> [u64; 4] {
    let p = a;
    let p_append_rel_info = crate::pg::planner_node::<sys::AppendRelInfo>(&p);
    let pr = p_append_rel_info.map(|v| v.parent_relid()).unwrap_or_default() as u64;
    let cr = p_append_rel_info.map(|v| v.child_relid()).unwrap_or_default() as u64;
    let tv = p_append_rel_info.and_then(|v| Child::node_opt(v.translated_vars())).as_ptr() as u64;
    [pr, cr, tv, 0]
}

pub(crate) fn index(node: Option<PgRef<'_, sys::IndexOptInfo>>) -> [u64; 4] {
    let Some(node) = node else { return [0; 4] };
    let oid = node.indexoid() as u64;
    let am = node.relam() as u64;
    let nc = node.ncolumns() as u64;
    let nkc = node.nkeycolumns() as u64;
    let po = u64::from(node.pred_ok());
    let uq = u64::from(node.unique());
    let im = u64::from(node.immediate());
    let hy = u64::from(node.hypothetical());
    let sa = u64::from(node.amsearcharray());
    let ip = node.indexprs().as_ptr() as u64;
    let pd = node.indpred().as_ptr() as u64;
    [
        oid | (am << 32),
        (nc & 0xFFFF)
            | ((nkc & 0xFFFF) << 16)
            | (u64::from(po != 0) << 32)
            | (u64::from(uq != 0) << 33)
            | (u64::from(im != 0) << 34)
            | (u64::from(hy != 0) << 35)
            | (u64::from(sa != 0) << 36),
        ip,
        pd,
    ]
}

pub(crate) fn plan(node: Option<PgRef<'_, sys::Plan>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    [
        n.lefttree().as_ptr() as u64,
        n.righttree().as_ptr() as u64,
        n.qual().as_ptr() as u64,
        n.ext_param().as_ptr() as u64,
    ]
}

pub(crate) fn scan(node: Option<PgRef<'_, sys::Plan>>) -> [u64; 4] {
    let p = node.as_ptr().cast();
    let (_, _, pt, _, _) = node_tags(p, false);
    let rid = field!(&p, Scan, scanrelid) as u64;
    let ch = match pt {
        20 => child!(&p, CustomScan, custom_plans).as_ptr() as u64,
        21 => child!(&p, Append, appendplans).as_ptr() as u64,
        22 => child!(&p, MergeAppend, mergeplans).as_ptr() as u64,
        _ => 0,
    };
    let sq = if pt == 7 { child!(&p, SubqueryScan, subplan).as_ptr() as u64 } else { 0 };
    [rid, ch, sq, 0]
}

pub(crate) fn planned_statement(a: Option<PgRef<'_, sys::PlannedStmt>>) -> [*mut PgList; 4] {
    let Some(stmt) = a else { return [ptr::null_mut(); 4] };
    [stmt.plan_tree().as_ptr().cast(), stmt.subplans().as_ptr().cast(), stmt.rtable().as_ptr().cast(), ptr::null_mut()]
}

pub(crate) fn table(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr();
    let rel = inspect::relation_info(p);
    [rel.natts, rel.generated, rel.options, rel.size]
}

pub(crate) fn store_ops(node: *const win_topn::CSiftStoreOps) -> [u64; 4] {
    let p = node.cast();
    fd_batch(p, [FD_SIFTSTOREOPS_ZONE, FD_SIFTSTOREOPS_ORDER, FD_SIFTSTOREOPS_JSONB, FD_SIFTSTOREOPS_SCOPE])
}

pub(crate) fn features(node: *const win_topn::CSiftStoreOps) -> [u64; 4] {
    let features = inspect::features(node.cast());
    [features.zone, features.order, features.json & 0x1F, features.scope & 3]
}

pub(crate) fn schema(a: *mut PgNode) -> [u64; 4] {
    let p = a;
    let nc = fd_get(p, FD_SIFTCOLSCHEMA_NCOLS);
    let cn = fd_get(p, FD_SIFTCOLSCHEMA_CONNECTED);
    let cs = fd_get(p, FD_SIFTCOLSCHEMA_COLS);
    [nc, cn, cs, 0]
}

pub(crate) fn column_relation(p: *const PgNode) -> [u64; 4] {
    let sc = fd_get(p, FD_SIFTCOLREL_SCHEMA);
    let na = fd_get(p, FD_SIFTCOLREL_NATTS);
    [sc, na, 0, 0]
}

pub(crate) fn range_prune(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr();
    [fd_get(p, FD_SIFTAGGAGGPRICE_RANGE_PRUNE), 0, 0, 0]
}

pub(crate) fn scope_route(a: *mut PgNode) -> [u64; 4] {
    let p = a;
    let nx = fd_get(p, FD_SIFTAGGSCOPEROUTE_NEXT);
    let ky = fd_get(p, FD_SIFTAGGSCOPEROUTE_KEYS);
    let sm = fd_get(p, FD_SIFTAGGSCOPEROUTE_SUMMARY_OID);
    [nx, ky, sm, 0]
}

pub(crate) fn relation_source(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr();
    fd_batch(
        p,
        [
            FD_SIFTAGGRELSOURCE_RELOID,
            FD_SIFTAGGRELSOURCE_IS_TABLE,
            FD_SIFTAGGRELSOURCE_IX,
            FD_SIFTAGGRELSOURCE_PART_ATT,
        ],
    )
}
pub(crate) fn var(a: Option<PgRef<'_, sys::Var>>) -> [u64; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::var_no(a),
        read::var_attno(a),
        read::var_levelsup(a) | (read::var_type(a) << 32),
        read::var_collid(a) | (u64::from(!read::var_nulling(a).is_null()) << 32),
    ]
}
pub(crate) fn var_source(a: Option<PgRef<'_, sys::Var>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::var_typmod(a),
        borrowed.and_then(|v| Child::node_opt(v.varnullingrels())).as_ptr() as u64,
        read::var_nosyn(borrowed),
        read::var_location(borrowed),
    ]
}
pub(crate) fn constant(a: Option<PgRef<'_, sys::Const>>) -> [u64; 4] {
    [
        read::const_type(a),
        read::const_typmod(a),
        read::const_collid(a)
            | (read::const_isnull(a) << 32)
            | (read::const_byval(a) << 33)
            | ((read::const_len(a) & 0xffff) << 40),
        read::const_value(a),
    ]
}
pub(crate) fn operator(a: Option<PgRef<'_, sys::OpExpr>>) -> [u64; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::op_no(a),
        read::op_funcid(a),
        read::op_resulttype(a) | (read::op_inputcollid(a) << 32),
        planner_operator(&a).map_or(0, |v| v.args().as_ptr().cast::<sift_abi::PgNode>() as u64),
    ]
}
pub(crate) fn function(a: Option<PgRef<'_, sys::FuncExpr>>) -> [u64; 4] {
    [
        read::func_id(a),
        read::func_resulttype(a),
        read::func_inputcollid(a),
        a.and_then(|v| Child::node_opt(v.args())).as_ptr() as u64,
    ]
}
pub(crate) fn boolean_test(a: Option<PgRef<'_, sys::BooleanTest>>) -> [u64; 4] {
    [read::boolean_test(a), a.and_then(|v| Child::node_opt(v.arg())).as_ptr() as u64, 0, 0]
}
pub(crate) fn null_test(a: Option<PgRef<'_, sys::NullTest>>) -> [u64; 4] {
    [u64::from(read::null_test(a) != 0), a.and_then(|v| Child::node_opt(v.arg())).as_ptr() as u64, read::null_row(a), 0]
}
pub(crate) fn sublink(a: Option<PgRef<'_, sys::SubLink>>) -> [u64; 4] {
    [
        pl_sc(read::sublink_type(a)),
        a.and_then(|v| Child::node_opt(v.testexpr())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.subselect())).as_ptr() as u64,
        read::sublink_location(a),
    ]
}
pub(crate) fn aggregate(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    [
        read::agg_fnoid(a) | (read::agg_type(a) << 32),
        read::agg_collid(a) | (read::agg_inputcollid(a) << 32),
        a.and_then(|v| Child::node_opt(v.args())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.aggfilter())).as_ptr() as u64,
    ]
}
pub(crate) fn join(a: Option<PgRef<'_, sys::JoinExpr>>) -> [u64; 4] {
    [
        pl_jc(read::join_type(a)) | (read::join_index(a) << 32),
        a.and_then(|v| Child::node_opt(v.larg())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.rarg())).as_ptr() as u64,
        a.and_then(|v| Child::node_opt(v.quals())).as_ptr() as u64,
    ]
}
pub(crate) fn from(a: Option<PgRef<'_, sys::FromExpr>>) -> [u64; 4] {
    let Some(a) = a else { return [0; 4] };
    [a.fromlist().as_ptr() as u64, a.quals().as_ptr() as u64, 0, 0]
}
pub(crate) fn target_entry(a: u64) -> [u64; 4] {
    let ptr = crate::pg::node_ptr(a);
    let Some(entry) = planner_node::<sys::TargetEntry>(&ptr) else { return [0; 4] };
    [
        entry.expr().as_ptr() as u64,
        read::tle_resno(Some(entry)),
        read::tle_sortgroupref(Some(entry)) | (u64::from(entry.resjunk()) << 32),
        entry.resname().map_or(0, |name| name.as_ptr() as u64),
    ]
}
