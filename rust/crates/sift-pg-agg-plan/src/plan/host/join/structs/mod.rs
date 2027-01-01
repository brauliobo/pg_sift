#[cfg(feature = "host-pg")]
pub mod tail;
use super::u2p;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{fd_addr, fd_batch, fd_get, fd_ptr, list_length, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg as sys;
pub fn datum_i64_leaf(ty: u32, v: u64) -> i64 {
    match ty {
        1082 | 3912 | 23 | 3904 => i64::from(v as u32 as i32),
        16 => i64::from((v & 0xFF) != 0),
        _ => v as i64,
    }
}
pub fn path_whole_sub(p: Option<PgRef<'_, sys::Path>>, mode: u64) -> Result<u64, SiftError> {
    let p = p.as_ptr().cast::<PgNode>().cast_const();
    let ap = pg::unique_subpath(p.cast_mut())?;
    if !ap.is_null() {
        return Ok((ap) as usize as u64);
    }
    let pt = node_tags(p, false).3;
    Ok(match pt {
        28 => fd_get(p, FD_AGGPATH_SUBPATH),
        26 => fd_get(p, FD_GROUPPATH_SUBPATH),
        29 => fd_get(p, FD_GROUPINGSETSPATH_SUBPATH),
        31 => fd_get(p, FD_WINDOWAGGPATH_SUBPATH),
        24 => fd_get(p, FD_SORTPATH_SUBPATH),
        25 => fd_get(p, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
        22 => fd_get(p, FD_PROJECTIONPATH_SUBPATH),
        23 => fd_get(p, FD_PROJECTSETPATH_SUBPATH),
        17 => fd_get(p, FD_MATERIALPATH_SUBPATH),
        19 => fd_get(p, FD_UNIQUEPATH_SUBPATH),
        20 => fd_get(p, FD_GATHERPATH_SUBPATH),
        21 => fd_get(p, FD_GATHERMERGEPATH_SUBPATH),
        18 if mode == 1 => fd_get(p, FD_MEMOIZEPATH_SUBPATH),
        36 if mode == 2 => fd_get(p, FD_LIMITPATH_SUBPATH),
        _ => 0,
    })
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
    let a = a.as_ptr().cast::<PgNode>();
    let on = read::op_no(a);
    let ic = read::op_inputcollid(a);
    let args = read::op_args(a).cast::<PgNode>();
    let len = list_length(args.cast());
    let a0 = if len >= 1 { list_ptr(args.cast(), 0).cast::<PgNode>() } else { ptr::null_mut() };
    let a1 = if len >= 2 { list_ptr(args.cast(), 1).cast::<PgNode>() } else { ptr::null_mut() };
    Ok([on, (len & 0xFFFF_FFFF) | (ic << 32), (a0) as usize as u64, (a1) as usize as u64])
}
pub fn function(a: Option<PgRef<'_, sys::FuncExpr>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let fid = fd_get(p, FD_FUNCEXPR_FUNCID);
    let va = fd_get(p, FD_FUNCEXPR_FUNCVARIADIC);
    let args = fd_ptr(p, FD_FUNCEXPR_ARGS);
    let len = list_length(args.cast());
    let a0 = if !args.is_null() { list_ptr(args.cast(), 0).cast::<PgNode>() } else { ptr::null_mut() };
    Ok([fid | (u64::from(va != 0) << 32), len, (args) as usize as u64, (a0) as usize as u64])
}
pub fn parameter(a: u64, b: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let [pk, pid, pty, pco] = if a != 0 {
        fd_batch(p, [FD_PARAM_PARAMKIND, FD_PARAM_PARAMID, FD_PARAM_PARAMTYPE, FD_PARAM_PARAMCOLLID])
    } else {
        [0; 4]
    };
    let [narg, nir] = if b.is_some() { fd_batch(b.as_ptr(), [FD_NULLTEST_ARG, FD_NULLTEST_ARGISROW]) } else { [0; 2] };
    Ok([
        if a != 0 { pk | ((pid & 0xFFFF_FFFF) << 32) } else { 0 },
        if a != 0 { pty | (pco << 32) } else { 0 },
        narg,
        nir,
    ])
}
pub fn case_expr(a: Option<PgRef<'_, sys::CaseExpr>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let args = fd_get(p, FD_CASEEXPR_ARGS);
    let arg = fd_get(p, FD_CASEEXPR_ARG);
    let def = fd_get(p, FD_CASEEXPR_DEFRESULT);
    let ct = fd_get(p, FD_CASEEXPR_CASETYPE);
    let cc = fd_get(p, FD_CASEEXPR_CASECOLLID);
    Ok([args, arg, def, ct | (cc << 32)])
}
pub fn case_when(a: Option<PgRef<'_, sys::CaseWhen>>, b: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let [ce, cr] = if a.is_some() { fd_batch(p, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]) } else { [0; 2] };
    let [rl, rr] =
        if b.is_some() { fd_batch(b.as_ptr(), [FD_ROWCOMPAREEXPR_LARGS, FD_ROWCOMPAREEXPR_RARGS]) } else { [0; 2] };
    Ok([ce, cr, rl, rr])
}
#[inline]
pub fn target(a: Option<PgRef<'_, sys::TargetEntry>>) -> Result<[u64; 4], SiftError> {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    Ok([
        fd_get(a, FD_TARGETENTRY_EXPR),
        read::tle_resno(borrowed),
        read::tle_resjunk(borrowed),
        read::tle_sortgroupref(borrowed),
    ])
}
#[inline]
pub(crate) fn target_fields(a: Option<PgRef<'_, sys::TargetEntry>>) -> (*mut PgNode, u64, u64, u64) {
    (read::tle_expr(a), read::tle_resno(a), read::tle_resjunk(a), read::tle_sortgroupref(a))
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
fn query_fields<T>(a: u64, fields: [fn(Option<PgRef<'_, sys::Query>>) -> *mut T; 4]) -> [u64; 4] {
    let p = u2p(a);
    let query = planner_node(&p);
    fields.map(|field| crate::plan::join::pg::u64_p(field(query)))
}
pub fn query_clauses(a: u64) -> Result<[u64; 4], SiftError> {
    Ok(query_fields(
        a,
        [read::query_sort_clause, read::query_group_clause, read::query_distinct_clause, read::query_grouping_sets],
    ))
}
pub fn query_limits(a: u64) -> Result<[u64; 4], SiftError> {
    Ok(query_fields(
        a,
        [read::query_having_qual, read::query_limit_count, read::query_limit_offset, read::query_set_operations],
    ))
}
pub fn query_tree(a: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let p = u2p(a);
    let ct = read::query_cte_list(planner_node(&p)).cast::<PgNode>();
    let jt = read::query_jointree(planner_node(&p));
    let (fl, ql) = if !jt.is_null() {
        (read::from_list(planner_node(&jt.cast())).cast::<PgNode>(), read::from_quals(planner_node(&jt.cast())).cast())
    } else {
        (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>())
    };
    Ok([ct, fl, ql, ptr::null_mut()])
}
pub fn set_operation(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let sop = fd_get(p, FD_SETOPERATIONSTMT_OP);
    let all = fd_get(p, FD_SETOPERATIONSTMT_ALL);
    let l = fd_get(p, FD_SETOPERATIONSTMT_LARG);
    let r = fd_get(p, FD_SETOPERATIONSTMT_RARG);
    Ok([u64::from(sop == 1 && all != 0), l, r, 0])
}
pub fn cte(a: Option<PgRef<'_, sys::CommonTableExpr>>, b: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let cq = fd_get(p, FD_COMMONTABLEEXPR_CTEQUERY);
    let cn = fd_ptr(p, FD_COMMONTABLEEXPR_CTENAME);
    let eq = if !b.is_null() && !cn.is_null() {
        unsafe { CStr::from_ptr(cn.cast::<c_char>()) == CStr::from_ptr(b.cast::<c_char>()) }
    } else {
        false
    };
    Ok([cq, u64::from(eq), 0, 0])
}
#[inline]
pub fn restriction(a: Option<PgRef<'_, sys::RestrictInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let cl = fd_get(p, FD_RESTRICTINFO_CLAUSE);
    let cj = fd_get(p, FD_RESTRICTINFO_CAN_JOIN);
    let hj = fd_get(p, FD_RESTRICTINFO_HASHJOINOPERATOR);
    let mop = fd_get(p, FD_RESTRICTINFO_MERGEOPFAMILIES);
    let ipd = fd_get(p, FD_RESTRICTINFO_IS_PUSHED_DOWN);
    let pc = fd_get(p, FD_RESTRICTINFO_PSEUDOCONSTANT);
    let icl = fd_get(p, FD_RESTRICTINFO_IS_CLONE);
    let cr = fd_get(p, FD_RESTRICTINFO_CLAUSE_RELIDS);
    let rr = fd_get(p, FD_RESTRICTINFO_REQUIRED_RELIDS);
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
    let p = a.as_ptr().cast::<PgNode>();
    let or = fd_get(p, FD_RESTRICTINFO_OUTER_RELIDS);
    let lr = fd_get(p, FD_RESTRICTINFO_LEFT_RELIDS);
    let rr = fd_get(p, FD_RESTRICTINFO_RIGHT_RELIDS);
    let o3 = fd_get(
        p,
        if b == 1 {
            FD_RESTRICTINFO_HASHJOINOPERATOR
        } else if b == 2 {
            FD_RESTRICTINFO_MERGEOPFAMILIES
        } else {
            FD_RESTRICTINFO_PARENT_EC
        },
    );
    Ok([or, lr, rr, o3])
}
#[inline]
pub fn equivalence(a: Option<PgRef<'_, sys::EquivalenceClass>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let hc = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_CONST);
    let hv = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
    let bk = fd_get(p, FD_EQUIVALENCECLASS_EC_BROKEN);
    let co = fd_get(p, FD_EQUIVALENCECLASS_EC_COLLATION);
    let ms = fd_get(p, FD_EQUIVALENCECLASS_EC_MEMBERS);
    let opf = fd_get(p, FD_EQUIVALENCECLASS_EC_OPFAMILIES);
    let src = fd_get(p, FD_EQUIVALENCECLASS_EC_SOURCES);
    Ok([u64::from(hc != 0) | (u64::from(hv != 0) << 1) | (u64::from(bk != 0) << 2) | (co << 32), ms, opf, src])
}
#[inline]
pub fn member(a: Option<PgRef<'_, sys::EquivalenceMember>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let ex = fd_get(p, FD_EQUIVALENCEMEMBER_EM_EXPR);
    let ic = fd_get(p, FD_EQUIVALENCEMEMBER_EM_IS_CHILD);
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
    let hl = fd_get(p, FD_PLANNERINFO_HASLATERALRTES);
    let hpc = fd_get(p, FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS);
    let qsl = fd_get(p, FD_PLANNERINFO_QUAL_SECURITY_LEVEL);
    Ok([pr, par, sz, u64::from(hl != 0) | (u64::from(hpc != 0) << 1) | (u64::from(qsl > 0) << 2)])
}
pub fn planner_relids(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    Ok(planner_relids_ptrs(crate::pg::tagged(a).and_then(PgRef::cast)).map(|p| crate::plan::join::pg::u64_p(p)))
}
#[inline]
pub(crate) fn planner_relids_ptrs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> [*mut PgNode; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    ap_host::fd_ptrs(
        a,
        [
            FD_PLANNERINFO_ALL_BASERELS,
            FD_PLANNERINFO_OUTER_JOIN_RELS,
            FD_PLANNERINFO_JOIN_INFO_LIST,
            FD_PLANNERINFO_EQ_CLASSES,
        ],
    )
}
pub fn planner_costs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    Ok(fd_batch(
        p,
        [
            FD_PLANNERINFO_TUPLE_FRACTION,
            FD_PLANNERINFO_PLACEHOLDER_LIST,
            FD_PLANNERINFO_PLANNER_CXT,
            FD_PLANNERINFO_GLOB,
        ],
    ))
}
pub fn planner_keys(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr();
    Ok(fd_batch(p, PLANNER_KEYS_FIELDS))
}
pub fn planner_params(a: Option<PgRef<'_, sys::PlannerInfo>>) -> Result<[u64; 4], SiftError> {
    Ok(planner_params_ptrs(a).map(|p| crate::plan::join::pg::u64_p(p)))
}
#[inline]
pub(crate) fn planner_params_ptrs(a: Option<PgRef<'_, sys::PlannerInfo>>) -> [*mut PgNode; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    ap_host::fd_ptrs(
        a,
        [
            FD_PLANNERINFO_QUERY_PATHKEYS,
            FD_PLANNERINFO_PLAN_PARAMS,
            FD_PLANNERINFO_INIT_PLANS,
            FD_PLANNERINFO_CTE_PLAN_IDS,
        ],
    )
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
    Ok(relation_subquery_ptrs(a).map(|p| crate::plan::join::pg::u64_p(p)))
}
#[inline]
pub(crate) fn relation_subquery_ptrs(a: Option<PgRef<'_, sys::RelOptInfo>>) -> [*mut PgNode; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    ap_host::fd_ptrs(
        a,
        [FD_RELOPTINFO_SUBROOT, FD_RELOPTINFO_LATERAL_RELIDS, FD_RELOPTINFO_INDEXLIST, FD_RELOPTINFO_LIVE_PARTS],
    )
}
pub fn relation_partitions(a: Option<PgRef<'_, sys::RelOptInfo>>, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a.as_ptr().cast::<PgNode>();
    let pr = fd_ptr(p, FD_RELOPTINFO_PART_RELS);
    let tp = fd_get(p, FD_RELOPTINFO_ROOT_PARENT);
    let av = fd_get(p, FD_RELOPTINFO_ALLVISFRAC);
    let rt = fd_get(p, FD_RELOPTINFO_RELTARGET);
    Ok([if b > 0 && !pr.is_null() { ap_host::arr_rw(pr, 8, b - 1, false, 0) } else { 0 }, tp, av, rt])
}
const PLANNER_KEYS_FIELDS: [u16; 4] = [
    FD_PLANNERINFO_WINDOW_PATHKEYS,
    FD_PLANNERINFO_DISTINCT_PATHKEYS,
    FD_PLANNERINFO_SORT_PATHKEYS,
    FD_PLANNERINFO_GROUP_PATHKEYS,
];
