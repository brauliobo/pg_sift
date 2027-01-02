#[cfg(feature = "host-pg")]
pub mod tail;
use super::u2p;
use crate::pg::{NodeOpt, planner_node, required_node};
use crate::plan::fields::Child;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub fn datum_i64_leaf(ty: u32, v: u64) -> i64 {
    match ty {
        1082 | 3912 | 23 | 3904 => i64::from(v as u32 as i32),
        16 => i64::from((v & 0xFF) != 0),
        _ => v as i64,
    }
}
pub fn path_whole_sub(p: Option<PgRef<'_, sys::Path>>, mode: u64) -> Result<u64, SiftError> {
    let unique = pg::unique_subpath(p.as_ptr().cast())?;
    if !unique.is_null() {
        return Ok(unique as u64);
    }
    let input = p.and_then(|path| {
        path.whole_input().or_else(|| match mode {
            1 => path.cast::<sys::MemoizePath>()?.subpath(),
            2 => path.cast::<sys::LimitPath>()?.subpath(),
            _ => None,
        })
    });
    Ok(input.as_ptr() as u64)
}
pub fn jpg_plan_tag_code(plan_tag: u8) -> u64 {
    match plan_tag {
        17 => 1,  // SeqScan
        18 => 2,  // IndexScan
        19 => 3,  // IndexOnlyScan
        25 => 4,  // BitmapHeapScan
        33 => 5,  // BitmapIndexScan
        20 => 6,  // CustomScan
        3 => 7,   // NestLoop
        1 => 8,   // HashJoin
        4 => 9,   // Hash
        7 => 10,  // SubqueryScan
        9 => 11,  // CteScan
        32 => 12, // ValuesScan
        21 => 13, // Append
        22 => 14, // MergeAppend
        30 => 15, // Limit
        _ => 0,
    }
}
pub fn expression_type(a: Option<PgRef<'_, sys::Node>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let ap = crate::plan::host::pg::expression_info(p)?;
    Ok([ap.ty, ap.typmod as u64, ap.collation, 0])
}
#[inline]
pub fn variable(a: Option<PgRef<'_, sys::Var>>) -> Result<[u64; 4], SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    Ok([
        read::var_no(a) | ((read::var_attno(a) & 0xffff_ffff) << 32),
        read::var_type(a) | (read::var_levelsup(a) << 32),
        (read::var_typmod(a) & 0xffff_ffff) | (read::var_collid(a) << 32),
        u64::from(!read::var_nulling(a).is_null()),
    ])
}
#[inline]
pub fn constant(a: Option<PgRef<'_, sys::Const>>) -> Result<[u64; 4], SiftError> {
    let ty = read::const_type(a);
    let nl = read::const_isnull(a);
    let val = read::const_value(a);
    Ok([ty | (nl << 32), val, if nl != 0 { 0 } else { datum_i64_leaf(ty as u32, val) as u64 }, 0])
}
#[inline]
pub fn operator(a: Option<PgRef<'_, sys::OpExpr>>) -> Result<[u64; 4], SiftError> {
    let Some(op) = a else { return Ok([0; 4]) };
    let args = op.args();
    Ok([
        op.opno() as u64,
        args.len() as u64 | ((op.inputcollid() as u64) << 32),
        args.get(0).as_ptr() as u64,
        args.get(1).as_ptr() as u64,
    ])
}
pub fn function(a: Option<PgRef<'_, sys::FuncExpr>>) -> Result<[u64; 4], SiftError> {
    let Some(func) = a else { return Ok([0; 4]) };
    let args = func.args();
    Ok([
        func.funcid() as u64 | (u64::from(func.funcvariadic()) << 32),
        args.len() as u64,
        args.as_ptr() as u64,
        args.get(0).as_ptr() as u64,
    ])
}
pub fn parameter(a: u64, b: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let param = planner_node::<sys::Param>(&p);
    let test = crate::plan::fields::typed::<sys::NullTest>(b);
    Ok([
        param.map_or(0, |v| v.paramkind().0 as u64 | ((v.paramid() as u64) << 32)),
        param.map_or(0, |v| v.paramtype() as u64 | ((v.paramcollid() as u64) << 32)),
        test.and_then(|v| v.arg()).as_ptr() as u64,
        u64::from(test.is_some_and(|v| v.argisrow())),
    ])
}
pub fn case_expr(a: Option<PgRef<'_, sys::CaseExpr>>) -> Result<[u64; 4], SiftError> {
    let args = a.and_then(|v| Child::node_opt(v.args())).as_ptr() as u64;
    let arg = a.and_then(|v| Child::node_opt(v.arg())).as_ptr() as u64;
    let def = a.and_then(|v| Child::node_opt(v.defresult())).as_ptr() as u64;
    let ct = a.map(|v| v.casetype()).unwrap_or_default() as u64;
    let cc = a.map(|v| v.casecollid()).unwrap_or_default() as u64;
    Ok([args, arg, def, ct | (cc << 32)])
}
pub fn case_when(a: Option<PgRef<'_, sys::CaseWhen>>, b: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let row = crate::plan::fields::typed::<sys::RowCompareExpr>(b);
    Ok([
        a.and_then(|v| v.expr()).as_ptr() as u64,
        a.and_then(|v| v.result()).as_ptr() as u64,
        row.map_or(0, |v| v.largs().as_ptr() as u64),
        row.map_or(0, |v| v.rargs().as_ptr() as u64),
    ])
}
#[inline]
pub fn target(a: Option<PgRef<'_, sys::TargetEntry>>) -> Result<[u64; 4], SiftError> {
    let (expr, resno, junk, sort) = target_fields(a);
    Ok([expr.as_ptr() as u64, resno, junk, sort])
}
#[inline]
pub(crate) fn target_fields(a: Option<PgRef<'_, sys::TargetEntry>>) -> (NodeOpt<'_>, u64, u64, u64) {
    (a.and_then(|t| t.expr().node_opt()), read::tle_resno(a), read::tle_resjunk(a), read::tle_sortgroupref(a))
}
#[inline]
pub fn query_flags(a: u64) -> Result<[u64; 4], SiftError> {
    use crate::plan::join::pg::u64_p;
    let p = u2p(a);
    let query = planner_node(&p);
    let cmd = read::query_command_type(query);
    let ha = read::query_has_aggs(query);
    let hw = read::query_has_window_funcs(query);
    let hs = read::query_has_target_srfs(query);
    let hsl = read::query_has_sub_links(query);
    let hm = read::query_has_modifying_cte(query);
    let hdo = read::query_has_distinct_on(query);
    let rm = !read::query_row_marks(query).is_null();
    let lopt = read::query_limit_option(query);
    let rt = u64_p(read::query_rtable(query));
    let tl = u64_p(read::query_target_list(query));
    let jt = u64_p(read::query_jointree(query));
    Ok([
        cmd | (u64::from(ha != 0) << 8)
            | (u64::from(hw != 0) << 9)
            | (u64::from(hs != 0) << 10)
            | (u64::from(hsl != 0) << 11)
            | (u64::from(hm != 0) << 12)
            | (u64::from(hdo != 0) << 13)
            | (u64::from(rm) << 14)
            | (lopt << 16),
        rt,
        tl,
        jt,
    ])
}
fn query_nodes(a: u64, pick: impl FnOnce(PgRef<'_, sys::Query>) -> [NodeOpt<'_>; 4]) -> [u64; 4] {
    let p = u2p(a);
    let Some(q) = planner_node::<sys::Query>(&p) else { return [0; 4] };
    pick(q).map(|n| n.as_ptr() as u64)
}
pub fn query_clauses(a: u64) -> Result<[u64; 4], SiftError> {
    Ok(query_nodes(a, |q| {
        [
            q.sort_clause().node_opt(),
            q.group_clause().node_opt(),
            q.distinct_clause().node_opt(),
            q.grouping_sets().node_opt(),
        ]
    }))
}
pub fn query_limits(a: u64) -> Result<[u64; 4], SiftError> {
    Ok(query_nodes(a, |q| {
        [
            q.having_qual().node_opt(),
            q.limit_count().node_opt(),
            q.limit_offset().node_opt(),
            q.set_operations().node_opt(),
        ]
    }))
}
pub fn query_tree(a: Option<PgRef<'_, sys::Query>>) -> [NodeOpt<'_>; 4] {
    let tree = a.and_then(|q| q.jointree());
    [
        a.and_then(|q| q.cte_list().node_opt()),
        tree.and_then(|t| t.fromlist().node_opt()),
        tree.and_then(|t| t.quals().node_opt()),
        None,
    ]
}
pub fn set_operation(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> Result<[u64; 4], SiftError> {
    let sop = a.map(|v| v.op().0).unwrap_or_default() as u64;
    let all = u64::from(a.map(|v| v.all()).unwrap_or_default());
    let l = a.and_then(|v| Child::node_opt(v.larg())).as_ptr() as u64;
    let r = a.and_then(|v| Child::node_opt(v.rarg())).as_ptr() as u64;
    Ok([u64::from(sop == 1 && all != 0), l, r, 0])
}
pub fn cte(
    a: Option<PgRef<'_, sys::CommonTableExpr>>,
    b: Option<PgRef<'_, core::ffi::c_char>>,
) -> Result<[u64; 4], SiftError> {
    let cq = a.and_then(|v| Child::node_opt(v.ctequery())).as_ptr() as u64;
    let cn = a.and_then(|v| Child::node_opt(v.ctename())).as_ptr();
    let eq = if b.is_some() && !cn.is_null() {
        unsafe { CStr::from_ptr(cn.cast::<c_char>()) == CStr::from_ptr(b.as_ptr().cast::<c_char>()) }
    } else {
        false
    };
    Ok([cq, u64::from(eq), 0, 0])
}
#[inline]
pub fn restriction(a: Option<PgRef<'_, sys::RestrictInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let cl = a.and_then(|v| Child::node_opt(v.clause())).as_ptr() as u64;
    let cj = u64::from(a.map(|v| v.can_join()).unwrap_or_default());
    let hj = a.map(|v| v.hashjoinoperator()).unwrap_or_default() as u64;
    let mop = a.and_then(|v| Child::node_opt(v.mergeopfamilies())).as_ptr() as u64;
    let ipd = u64::from(a.map(|v| v.is_pushed_down()).unwrap_or_default());
    let pc = u64::from(a.map(|v| v.pseudoconstant()).unwrap_or_default());
    let icl = u64::from(a.map(|v| v.is_clone()).unwrap_or_default());
    let cr = a.and_then(|v| Child::node_opt(v.clause_relids())).as_ptr() as u64;
    let rr = a.and_then(|v| Child::node_opt(v.required_relids())).as_ptr() as u64;
    let rpd = if b != 0 {
        let ap = pg::pushed_down(p, u2p(b))?;
        ap
    } else {
        0
    };
    Ok([
        cl,
        u64::from(cj != 0)
            | (u64::from(hj != 0 || mop != 0) << 1)
            | (u64::from(ipd != 0) << 2)
            | (u64::from(pc != 0) << 3)
            | (u64::from(icl != 0) << 4)
            | (u64::from(rpd != 0) << 5),
        cr,
        rr,
    ])
}
pub fn restriction_relids(a: Option<PgRef<'_, sys::RestrictInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let or = a.and_then(|v| Child::node_opt(v.outer_relids())).as_ptr() as u64;
    let lr = a.and_then(|v| Child::node_opt(v.left_relids())).as_ptr() as u64;
    let rr = a.and_then(|v| Child::node_opt(v.right_relids())).as_ptr() as u64;
    let o3 = a.map_or(0, |v| match b {
        1 => v.hashjoinoperator() as u64,
        2 => v.mergeopfamilies().as_ptr() as u64,
        _ => v.parent_ec().as_ptr() as u64,
    });
    Ok([or, lr, rr, o3])
}
#[inline]
pub fn equivalence(a: Option<PgRef<'_, sys::EquivalenceClass>>) -> Result<[u64; 4], SiftError> {
    let hc = u64::from(a.map(|v| v.ec_has_const()).unwrap_or_default());
    let hv = u64::from(a.map(|v| v.ec_has_volatile()).unwrap_or_default());
    let bk = u64::from(a.map(|v| v.ec_broken()).unwrap_or_default());
    let co = a.map(|v| v.ec_collation()).unwrap_or_default() as u64;
    let ms = a.and_then(|v| Child::node_opt(v.ec_members())).as_ptr() as u64;
    let opf = a.and_then(|v| Child::node_opt(v.ec_opfamilies())).as_ptr() as u64;
    let src = a.and_then(|v| Child::node_opt(v.ec_sources())).as_ptr() as u64;
    Ok([u64::from(hc != 0) | (u64::from(hv != 0) << 1) | (u64::from(bk != 0) << 2) | (co << 32), ms, opf, src])
}
#[inline]
pub fn member(a: Option<PgRef<'_, sys::EquivalenceMember>>) -> Result<[u64; 4], SiftError> {
    let ex = a.and_then(|v| Child::node_opt(v.em_expr())).as_ptr() as u64;
    let ic = u64::from(a.map(|v| v.em_is_child()).unwrap_or_default());
    Ok([ex, ic, 0, 0])
}
#[inline]
pub fn planner(a: Option<PgRef<'_, sys::PlannerInfo>>) -> Result<[u64; 4], SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    use crate::plan::join::pg::u64_p;
    let p = a;
    let pr = u64_p(read::planner_parse(planner_node(&p)));
    let par = u64_p(read::planner_parent(planner_node(&p)));
    let sz = if p.is_null() { 0 } else { unsafe { sift_pg_sys::pg_planner_rel_count(p.cast()) as u64 } };
    let p_planner_info = required_node::<sys::PlannerInfo>(&p)?;
    let hl = u64::from(p_planner_info.has_lateral_rtes());
    let hpc = u64::from(p_planner_info.has_pseudo_constant_quals());
    let qsl = p_planner_info.qual_security_level() as u64;
    Ok([pr, par, sz, u64::from(hl != 0) | (u64::from(hpc != 0) << 1) | (u64::from(qsl > 0) << 2)])
}
pub fn planner_relids(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    Ok(planner_relids_ptrs(crate::pg::tagged(a).and_then(PgRef::cast)).map(|p| p.as_ptr() as u64))
}
#[inline]
pub(crate) fn planner_relids_ptrs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> [NodeOpt<'_>; 4] {
    let Some(v) = a else { return [None; 4] };
    [
        v.all_baserels().node_opt(),
        v.outer_join_rels().node_opt(),
        v.join_info_list().node_opt(),
        v.eq_classes().node_opt(),
    ]
}
pub fn planner_costs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> Result<[u64; 4], SiftError> {
    let Some(v) = a else { return Ok([0; 4]) };
    Ok([
        v.tuple_fraction().to_bits(),
        v.placeholder_list().as_ptr() as u64,
        v.planner_cxt() as u64,
        v.glob().as_ptr() as u64,
    ])
}
pub fn planner_keys(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let Some(v) = crate::plan::fields::typed::<sys::PlannerInfo>(a) else { return Ok([0; 4]) };
    Ok([v.window_pathkeys(), v.distinct_pathkeys(), v.sort_pathkeys(), v.group_pathkeys()].map(|l| l.as_ptr() as u64))
}
pub fn planner_params(a: Option<PgRef<'_, sys::PlannerInfo>>) -> Result<[u64; 4], SiftError> {
    Ok(planner_params_ptrs(a).map(|p| p.as_ptr() as u64))
}
#[inline]
pub(crate) fn planner_params_ptrs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> [NodeOpt<'_>; 4] {
    let Some(v) = a else { return [None; 4] };
    [v.query_pathkeys().node_opt(), v.plan_params().node_opt(), v.init_plans().node_opt(), v.cte_plan_ids().node_opt()]
}
pub fn relation(a: Option<PgRef<'_, sys::RelOptInfo>>) -> Result<[u64; 4], SiftError> {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    use crate::plan::join::pg::u64_p;
    let rok = read::relopt_reloptkind(borrowed);
    let ctp = read::relopt_cheapest_total_path(borrowed);
    let baserestrict = if a.is_null() {
        0
    } else {
        // SAFETY: `a` is a live `RelOptInfo`.
        u64_p(unsafe { sift_pg_sys::pg_relopt_baserestrictinfo(a.cast()) })
    };
    Ok([
        rok | (read::relopt_rtekind(borrowed) << 8)
            | (u64::from(!read::relopt_lateral_relids(borrowed).is_null()) << 16)
            | (u64::from(!ctp.is_null()) << 17)
            | (u64::from(!read::path_param(planner_node(&ctp.cast())).is_null()) << 18)
            | (read::relopt_parallel(borrowed) << 19)
            | (u64::from(matches!(rok, 2 | 3)) << 20)
            | (read::relopt_relid(borrowed) << 32),
        u64_p(read::relopt_relids(borrowed)),
        baserestrict,
        u64_p(read::target_exprs(planner_node(&read::relopt_reltarget(borrowed).cast()))),
    ])
}
#[inline]
pub fn relation_size(a: Option<PgRef<'_, sys::RelOptInfo>>) -> Result<[u64; 4], SiftError> {
    use crate::plan::join::pg::u64_p;
    let other = matches!(read::relopt_reloptkind(a), 2 | 3);
    Ok([
        read::relopt_rows(a),
        read::relopt_tuples(a),
        read::target_width(planner_node(&read::relopt_reltarget(a).cast())),
        if other { u64_p(read::relopt_top_parent_relids(a)) } else { u64_p(read::relopt_relids(a)) },
    ])
}
pub fn relation_paths(a: Option<PgRef<'_, sys::RelOptInfo>>) -> Result<[u64; 4], SiftError> {
    Ok(relation_paths_ptrs(a).map(|p| crate::plan::join::pg::u64_p(p)))
}
#[inline]
pub(crate) fn relation_paths_ptrs(a: Option<PgRef<'_, sys::RelOptInfo>>) -> [*mut PgNode; 4] {
    let Some(rel) = a else { return [ptr::null_mut(); 4] };
    pg::RelationPaths::inspect(rel, |lists| {
        [
            lists.paths().as_ptr().cast(),
            lists.partial().as_ptr().cast(),
            read::relopt_cheapest_total_path(a).cast(),
            read::relopt_joininfo(a).cast(),
        ]
    })
}
pub fn relation_subquery(a: Option<PgRef<'_, sys::RelOptInfo>>) -> Result<[u64; 4], SiftError> {
    Ok(relation_subquery_ptrs(a).map(|p| p.as_ptr() as u64))
}
#[inline]
pub(crate) fn relation_subquery_ptrs(a: Option<PgRef<'_, sys::RelOptInfo>>) -> [NodeOpt<'_>; 4] {
    let Some(v) = a else { return [None; 4] };
    [v.subroot().node_opt(), v.lateral_relids().node_opt(), v.indexlist().node_opt(), v.live_parts().node_opt()]
}
pub fn relation_partitions(a: Option<PgRef<'_, sys::RelOptInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let Some(rel) = a else { return Ok([0; 4]) };
    let pr = rel.part_rels().cast::<PgNode>();
    let tp = rel.top_parent().as_ptr() as u64;
    let av = rel.allvisfrac().to_bits();
    let rt = rel.reltarget().as_ptr() as u64;
    Ok([if b > 0 && !pr.is_null() { ap_host::arr_rw(pr, 8, b - 1, false, 0) } else { 0 }, tp, av, rt])
}
