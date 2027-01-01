use crate::ile::exists_split::{exists_test_dim_of_impl, test_dim_of_sp_impl};
use crate::ile::exists_split::{sift_agg_exists_filters_late, sift_agg_exists_split_values};
use crate::ile::safety::planned_clauses_raise;
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::cte::cols_api::plan_column_rs;
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::qual::filter::guarded_qual_impl;
use crate::plan::qual::jsonb::eval::json_presence;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::tail::rows_out::placeholder_unwrap_impl;
use crate::plan::unnest::host::{
    TAG_AGGREF, TAG_BOOLEANTEST, TAG_BOOLEXPR, TAG_CASEEXPR, TAG_OPEXPR, TAG_PARAM, TAG_SUBPLAN, TAG_VAR, cb_finish,
    get_commutator, get_negator, lappend, list_first, list_len, list_make2, list_member_ptr, list_nth, list_ptrs,
    make_ands_explicit, make_ands_implicit, mutator_recurse, node_children, node_inspect, pg_copy, pg_equal,
};
use crate::plan::unnest::host_plan::extra_having;
use crate::plan::unnest::{NodeList, PlanResult};
use sift_abi::{HostPlannerInfo, HostRel, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs, planner,
};
use sift_pg_sys::{Node, pg};
pub mod inits;
pub mod lookup;
pub mod plan;
use crate::hooks::{
    SiftRsUnExistsSubplanFlagsOkArgs, sift_rs_un_exists_cmp_op, sift_rs_un_exists_find_param,
    sift_rs_un_exists_outer_cmp_types_ok, sift_rs_un_exists_subplan_flags_ok,
};
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim};
use crate::plan::abi::unnest::{CSiftAggExistsSplit, IS_TRUE, NOT_EXPR, OR_EXPR, PARAM_EXEC, vatt_is_json};
use crate::plan::unnest::elements_quals::{elem_qual_inner, unnest_elem_clause_exec_inner};
use crate::plan::unnest::exists::inits::{InitPlans, exists_has_subplan_param_inner};
pub use crate::plan::unnest::exists::plan::{unnest_test_info_inner, unnest_test_ri_inner, unnest_tests_beside_inner};
use crate::plan::unnest::jsonb::unnest_exists_rte_inner;
use crate::plan::unnest::path::{unnest_path_call_inner, unnest_path_members_inner};
use crate::plan::unnest::test_eval::unnest_or_arms_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_abi::agg::{
    CSiftAggXCmp, CSiftAggXTest, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

pub const EXISTS_ROW_OPERATORS: f64 = 50.0;
pub const VECTOR_TEST_ROW_OPERATORS: f64 = 8.0;

#[derive(Copy, Clone, Debug)]
pub struct TestCand {
    pub node: *const PgNode,
    pub negated: bool,
    pub r#where: *const sift_pg_sys::pg::RestrictInfo,
    pub sp: *const sift_pg_sys::pg::SubPlan,
    pub sub: *const HostPlannerInfo,
    pub td: *const CSiftAggExistsTestDim,
    pub bind: *const sift_pg_sys::pg::CaseExpr,
    pub value: *const sift_pg_sys::pg::Const,
}

impl Default for TestCand {
    fn default() -> Self {
        Self {
            node: ptr::null(),
            negated: false,
            r#where: ptr::null(),
            sp: ptr::null(),
            sub: ptr::null(),
            td: ptr::null(),
            bind: ptr::null(),
            value: ptr::null(),
        }
    }
}

#[derive(Debug)]
pub struct TestBuilt {
    pub cand: TestCand,
    pub index: c_int,
    pub test: CSiftAggXTest,
    pub quals: *mut PgList,
    pub ors: *mut PgList,
    pub parts: *mut PgList,
    pub heap: *mut HostRel,
    pub map: [c_int; SIFT_AGG_XELEM_COLS],
    pub elem_rel: *mut sift_abi::HostRelOptInfo,
}

#[derive(Debug)]
pub struct TestStreams {
    pub n: usize,
    pub nfixed: usize,
    pub rte: [CSiftAggElemRte; SIFT_AGG_XSTREAMS],
}

impl TestStreams {
    pub fn new() -> Self {
        Self { n: 0, nfixed: 0, rte: [CSiftAggElemRte::default(); SIFT_AGG_XSTREAMS] }
    }
}

fn sub_rel(sub: PgRef<'_, pg::PlannerInfo>) -> Option<PgRef<'_, pg::RelOptInfo>> {
    let mut rels = (1..sub.simple_rel_array_size()).filter_map(|i| sub.rel(i as u32));
    let only = rels.next()?;
    (only.reloptkind() == pg::RelOptKind::RELOPT_BASEREL && rels.next().is_none()).then_some(only)
}
fn exists_subplan<'a>(
    root: PgRef<'a, pg::PlannerInfo>,
    sp: PgRef<'a, pg::SubPlan>,
) -> Option<PgRef<'a, pg::PlannerInfo>> {
    if sp.sub_link_type() != pg::SubLinkType::EXISTS_SUBLINK
        || sp.use_hash_table()
        || sp.testexpr().is_some()
        || sp.args().is_empty()
        || sp.args().len() != sp.par_param().len()
    {
        return None;
    }
    let (sub, q) = crate::ile::planned_as(root, sp)?;
    sift_rs_un_exists_subplan_flags_ok(SiftRsUnExistsSubplanFlagsOkArgs {
        has_sub_rel: sub_rel(sub).is_some(),
        has_aggs: q.has_aggs(),
        has_window_funcs: q.has_window_funcs(),
        has_target_srfs: q.has_target_srfs(),
        has_group_clause: !q.group_clause().is_empty(),
        has_having_qual: q.having_qual().is_some(),
        has_limit_count: q.limit_count().is_some(),
        has_limit_offset: q.limit_offset().is_some(),
        has_distinct_clause: !q.distinct_clause().is_empty(),
        has_row_marks: !q.row_marks().is_empty(),
        has_set_ops: q.set_operations().is_some(),
        has_cte_list: !q.cte_list().is_empty(),
    })
    .then_some(sub)
}

pub fn test_node<'un>(
    root: PlanRootOpt<'un>,
    c_in: NodeOpt<'un>,
    table: bool,
    negated: &mut bool,
) -> PlanResult<NodeOpt<'un>> {
    let mut c = placeholder_unwrap_impl(crate::pg::opt_abi(root), c_in)?.as_ptr();
    let mut cn = node_inspect(unsafe { PgRef::from_raw(c) })?;
    if cn.tag == TAG_BOOLEANTEST && cn.i32s[0] == IS_TRUE {
        c = placeholder_unwrap_impl(crate::pg::opt_abi(root), cn.child(0))?.as_ptr();
        cn = node_inspect(unsafe { PgRef::from_raw(c) })?;
    }
    *negated = cn.tag == TAG_BOOLEXPR && cn.i32s[0] == NOT_EXPR;
    if *negated {
        c = placeholder_unwrap_impl(crate::pg::opt_abi(root), list_first(cn.child(0))?)?.as_ptr();
        cn = node_inspect(unsafe { PgRef::from_raw(c) })?;
    }
    if cn.tag == TAG_SUBPLAN || unnest_path_call_inner(unsafe { PgRef::from_raw(c) }, table)? {
        Ok(unsafe { PgRef::from_raw(c.cast()) })
    } else {
        Ok(None)
    }
}

unsafe fn cand_of(
    root: PlanRootOpt<'_>,
    clause: NodeOpt<'_>,
    table: bool,
    r#where: Option<PgRef<'_, sift_pg_sys::pg::RestrictInfo>>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
    test_dims: NodeList<'_>,
) -> PlanResult<Option<TestCand>> {
    let mut c = TestCand { r#where: r#where.as_ptr().cast(), ..Default::default() };
    let node = test_node(root, clause, table, &mut c.negated)?;
    c.node = node.as_ptr().cast();
    let tests = unsafe { PgListRef::from_raw(test_dims.as_ptr()) };
    let td = if let Some(clause) = r#where {
        exists_test_dim_of_impl(tests, clause)
    } else {
        crate::pg::tagged(node).and_then(|n| n.cast()).and_then(|plan| test_dim_of_sp_impl(tests, plan))
    }
    .as_ptr()
    .cast_const();
    c.td = td;
    // SAFETY: `td` returned by the dim lookup points to a live `CSiftAggExistsTestDim` in `test_dims`.
    if let Some(td_ref) = unsafe { td.as_ref() } {
        let ri = td_ref.ri;
        let bad_ri = if !ri.is_null() {
            let rin = node_inspect(unsafe { PgRef::from_raw(ri.cast()) })?;
            rin.i32s[1] == 0 || rin.i32s[2] != 0 || (c.negated && !rin.ptrs[1].is_null())
        } else {
            false
        };
        if bad_ri || c.node.is_null() || node_inspect(unsafe { PgRef::from_raw(c.node.cast()) })?.tag != TAG_SUBPLAN {
            return Ok(None);
        }
        c.sp = td_ref.sp;
        c.sub = td_ref.sub;
        return Ok(Some(c));
    }
    if c.node.is_null() {
        return Ok(None);
    }
    if node_inspect(unsafe { PgRef::from_raw(c.node.cast()) })?.tag == TAG_SUBPLAN {
        // SAFETY: the node was checked as a SubPlan of this planner.
        let (root, sp) = unsafe { (planner::live(root.as_ptr().cast_const())?, planner::live(c.node)?) };
        let Some(sub) = exists_subplan(root, sp) else { return Ok(None) };
        c.sp = sp.as_ptr();
        c.sub = sub.as_ptr().cast();
    }
    if !aggplan_for_pres.as_ptr().is_null() && c.sp.is_null() {
        // SAFETY: `aggplan_for_pres` is the live plan being compiled.
        let rel = plan_rel_impl(unsafe { &*aggplan_for_pres.as_ptr().cast_const().cast::<CAggPlan>() })?;
        if json_presence(Some(&rel), unsafe { PgRef::from_raw(c.node.cast()) })? != 0 {
            return Ok(None);
        }
    }
    Ok(Some(c))
}

fn case_conds_walk<'un>(n: NodeOpt<'un>, filters: &mut NodeOpt<'un>) -> PlanResult<()> {
    if n.is_none() {
        return Ok(());
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_CASEEXPR {
        for item in list_ptrs(ni.ptrs[1].cast()) {
            let w = node_inspect(unsafe { PgRef::from_raw(item) })?;
            *filters = unsafe { PgRef::from_raw(lappend(filters.as_ptr(), w.ptrs[0].cast())?) };
        }
    }
    let kids = node_children(n)?.as_ptr();
    for item in list_ptrs(kids.cast()) {
        case_conds_walk(unsafe { PgRef::from_raw(item.cast()) }, filters)?;
    }
    Ok(())
}

fn collect_filters_walk<'un>(n: NodeOpt<'un>, filters: &mut NodeOpt<'un>) -> PlanResult<()> {
    if n.is_none() {
        return Ok(());
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_CASEEXPR {
        for item in list_ptrs(ni.ptrs[1].cast()) {
            let w = node_inspect(unsafe { PgRef::from_raw(item) })?;
            *filters = unsafe { PgRef::from_raw(lappend(filters.as_ptr(), w.ptrs[0].cast())?) };
        }
    }
    if ni.tag != TAG_AGGREF {
        let kids = node_children(n)?.as_ptr();
        for item in list_ptrs(kids.cast()) {
            collect_filters_walk(unsafe { PgRef::from_raw(item.cast()) }, filters)?;
        }
        return Ok(());
    }
    if !ni.ptrs[1].is_null() {
        *filters = unsafe { PgRef::from_raw(lappend(filters.as_ptr(), ni.ptrs[1].cast())?) };
    }
    case_conds_walk(unsafe { PgRef::from_raw(ni.ptrs[0].cast()) }, filters)
}

fn push_unique_cand(cands: &mut Vec<TestCand>, cand: TestCand) -> PlanResult<()> {
    for o in cands.iter() {
        if o.r#where.is_null()
            && o.bind.is_null()
            && pg_equal(unsafe { PgRef::from_raw(o.node.cast()) }, unsafe { PgRef::from_raw(cand.node.cast()) })?
        {
            return Ok(());
        }
    }
    cands.push(cand);
    Ok(())
}

unsafe fn filter_cands(
    root: PlanRootOpt<'_>,
    clause: NodeOpt<'_>,
    table: bool,
    cands: &mut Vec<TestCand>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
    test_dims: NodeList<'_>,
) -> PlanResult<()> {
    let conjs = make_ands_implicit(clause)?.as_ptr();
    // SAFETY: caller provides live PG planner handles (`root`, `test_dims`, `aggplan_for_pres`).
    unsafe {
        for conj in list_ptrs(conjs.cast()) {
            let cn = node_inspect(PgRef::from_raw(conj))?;
            if cn.tag == TAG_BOOLEXPR && cn.i32s[0] == OR_EXPR {
                for ai_item in list_ptrs(cn.ptrs[0].cast()) {
                    filter_cands(root, PgRef::from_raw(ai_item.cast()), table, cands, aggplan_for_pres, test_dims)?;
                }
                continue;
            }
            if let Some(cand) = cand_of(root, PgRef::from_raw(conj.cast()), table, None, aggplan_for_pres, test_dims)? {
                push_unique_cand(cands, cand)?;
            } else {
                member_cands(root, PgRef::from_raw(conj.cast()), table, cands, aggplan_for_pres, test_dims)?;
            }
        }
    }
    Ok(())
}

unsafe fn where_or_cands(
    root: PlanRootOpt<'_>,
    clause: NodeOpt<'_>,
    table: bool,
    cands: &mut Vec<TestCand>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
) -> PlanResult<()> {
    let mut sub = Vec::new();
    // SAFETY: `root` and `aggplan_for_pres` are live planner handles.
    unsafe { filter_cands(root, clause, table, &mut sub, aggplan_for_pres, PgListRef::NIL)? };
    for c in sub {
        if c.sp.is_null() {
            push_unique_cand(cands, c)?;
        }
    }
    Ok(())
}

unsafe fn member_cands(
    root: PlanRootOpt<'_>,
    n: NodeOpt<'_>,
    table: bool,
    cands: &mut Vec<TestCand>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
    test_dims: NodeList<'_>,
) -> PlanResult<()> {
    if n.is_none() {
        return Ok(());
    }
    let mut rest = None;
    let members = unnest_path_members_inner(n, &mut rest)?.as_ptr();
    // SAFETY: caller provides live PG planner handles (`root`, `test_dims`, `aggplan_for_pres`).
    unsafe {
        if !members.is_null() {
            return filter_cands(
                root,
                PgRef::from_raw(make_ands_explicit(members.cast())?.cast()),
                table,
                cands,
                aggplan_for_pres,
                test_dims,
            );
        }
        let kids = node_children(n)?.as_ptr();
        for item in list_ptrs(kids.cast()) {
            member_cands(root, PgRef::from_raw(item.cast()), table, cands, aggplan_for_pres, test_dims)?;
        }
    }
    Ok(())
}

unsafe fn split_cands(
    root: PlanRootOpt<'_>,
    splits: PgListRef<'_, Node>,
    table: bool,
    cands: &mut Vec<TestCand>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
) -> PlanResult<bool> {
    // SAFETY: `splits` elements are live `CSiftAggExistsSplit` structs; `root` is live.
    unsafe {
        for item in list_ptrs(splits.as_ptr().cast()) {
            let sx_ptr = item.cast::<CSiftAggExistsSplit>();
            let sx = &*sx_ptr;
            let vals = sift_agg_exists_split_values(sx)?;
            for value in vals.iter() {
                let Some(mut c) =
                    cand_of(root, PgRef::from_raw(sx.sp.cast()), table, None, aggplan_for_pres, PgListRef::NIL)?
                else {
                    return Ok(false);
                };
                c.bind = sx.inner;
                c.value = value.as_ptr().cast();
                cands.push(c);
            }
        }
    }
    Ok(true)
}

unsafe fn exists_unnest(
    root: PlanRootOpt<'_>,
    n_in: NodeOpt<'_>,
    test_dims: NodeList<'_>,
    one: &mut CSiftAggElemRte,
    raises: &mut bool,
) -> PlanResult<bool> {
    let mut neg = false;
    let n = test_node(root, n_in, false, &mut neg)?.as_ptr();
    if n.is_null() {
        return Ok(false);
    }
    if node_inspect(unsafe { PgRef::from_raw(n.cast()) })?.tag == TAG_SUBPLAN {
        let td = test_dim_of_sp_impl(
            unsafe { PgListRef::from_raw(test_dims.as_ptr()) },
            crate::pg::required_node(&n.cast())?,
        )
        .as_ptr();
        // SAFETY: `td` returned by the dim lookup points to a live `CSiftAggExistsTestDim`.
        if let Some(td_ref) = unsafe { td.as_ref() } {
            *one = td_ref.rte;
            *raises = false;
            return Ok(true);
        }
    }
    // SAFETY: test_node yields a live expression in this planner.
    let (root, expr) = unsafe { (planner::live(root.as_ptr().cast_const())?, planner::live::<Node, _>(n)?) };
    let Some(sp) = expr.cast::<pg::SubPlan>() else { return Ok(false) };
    let Some(sub) = exists_subplan(root, sp) else { return Ok(false) };
    let Some(rel) = sub_rel(sub) else { return Ok(false) };
    *raises = planned_clauses_raise(sub, rel.baserestrictinfo())?;
    let Some(rte) = sub.rte(rel.relid()) else { return Ok(false) };
    unnest_exists_rte_inner(rte, sp, one)
}

unsafe fn test_first(root: PlanRootOpt<'_>, f: NodeOpt<'_>, test_dims: NodeList<'_>) -> PlanResult<bool> {
    let fn_node = node_inspect(f)?;
    let args = if fn_node.tag == TAG_BOOLEXPR
        && (fn_node.i32s[0] == crate::plan::abi::unnest::AND_EXPR || fn_node.i32s[0] == OR_EXPR)
    {
        fn_node.ptrs[0]
    } else {
        ptr::null_mut()
    };
    let mut first = CSiftAggElemRte::default();
    let mut raises = false;
    // SAFETY: `root` and `test_dims` are live planner handles.
    unsafe {
        let unnest = !args.is_null()
            && exists_unnest(root, list_first(PgRef::from_raw(args.cast()))?, test_dims, &mut first, &mut raises)?;
        let mut ok = if args.is_null() {
            let mut neg = false;
            !test_node(root, f, false, &mut neg)?.as_ptr().is_null()
        } else {
            test_first(root, list_first(PgRef::from_raw(args.cast()))?, test_dims)?
        };
        for a in list_ptrs(args.cast()).skip(1) {
            let mut one = CSiftAggElemRte::default();
            let mut r2 = false;
            let arm_ok = !crate::plan::unnest::host::contain_subplans(PgRef::from_raw(a.cast()))?
                || (unnest
                    && exists_unnest(root, PgRef::from_raw(a.cast()), test_dims, &mut one, &mut r2)?
                    && !r2
                    && one.r#fn == first.r#fn
                    && pg_equal(PgRef::from_raw(one.array.cast()), PgRef::from_raw(first.array.cast()))?
                    && pg_equal(PgRef::from_raw(one.names.cast()), PgRef::from_raw(first.names.cast()))?
                    && pg_equal(PgRef::from_raw(one.types.cast()), PgRef::from_raw(first.types.cast()))?);
            ok &= arm_ok;
        }
        Ok(ok)
    }
}

unsafe fn filter_exists_ordered(
    root: PlanRootOpt<'_>,
    filters: NodeList<'_>,
    exprs: NodeOpt<'_>,
    test_dims: NodeList<'_>,
) -> PlanResult<bool> {
    // SAFETY: `filters` and `exprs` are live planner lists.
    let late =
        sift_agg_exists_filters_late(unsafe { PgRef::from_raw(filters.as_ptr().cast()) }, crate::pg::tagged(exprs))?;
    let mut ordered = !late;
    for f in list_ptrs(filters.as_ptr().cast()) {
        // SAFETY: `root` and `test_dims` are live planner handles.
        ordered &= !crate::plan::unnest::host::contain_subplans(unsafe { PgRef::from_raw(f.cast()) })?
            || unsafe { test_first(root, PgRef::from_raw(f.cast()), test_dims)? };
    }
    Ok(ordered)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn collect_cands(
    root: PlanRootOpt<'_>,
    rel: Option<PgRef<'_, sift_abi::HostRel>>,
    out: PlanRelOpt<'_>,
    extra: NodeOpt<'_>,
    or_arms: bool,
    table: bool,
    splits: NodeList<'_>,
    aggplan_for_pres: Option<PgRef<'_, sift_abi::handles::SiftAggRel>>,
    test_dims: NodeList<'_>,
) -> PlanResult<Vec<TestCand>> {
    let mut cands = Vec::new();
    let mut filters = None;
    let br = crate::plan::unnest::host::rel_paths(unsafe { PgRef::from_raw(rel.as_ptr().cast()) })?.arg3;
    // SAFETY: caller provides live PG planner handles (`root`, `rel.as_ptr()`, `out`, `splits`, `test_dims`).
    unsafe {
        for ri_ptr in list_ptrs(br.cast()) {
            let ri = node_inspect(PgRef::from_raw(ri_ptr))?;
            let c = if ri.i32s[0] != 0 {
                None
            } else {
                let gq = guarded_qual_impl(
                    PgRef::from_raw(root.as_ptr().cast()),
                    PgRef::from_raw(rel.as_ptr().cast()),
                    PgRef::from_raw(ri_ptr.cast()),
                )?
                .as_ptr();
                cand_of(
                    root,
                    PgRef::from_raw(gq.cast()),
                    table,
                    PgRef::from_raw(ri_ptr.cast()),
                    aggplan_for_pres,
                    test_dims,
                )?
            };
            if let Some(cand) = c {
                cands.push(cand);
            } else if or_arms && ri.i32s[0] == 0 {
                let cln = node_inspect(ri.child(0))?;
                if cln.tag == TAG_BOOLEXPR && cln.i32s[0] == OR_EXPR {
                    where_or_cands(root, ri.child(0), table, &mut cands, aggplan_for_pres)?;
                }
                member_cands(root, ri.child(0), table, &mut cands, aggplan_for_pres, test_dims)?;
            }
        }
        for item in list_ptrs(test_dims.as_ptr().cast()) {
            let td = &*item.cast::<CSiftAggExistsTestDim>();
            if !td.ri.is_null() {
                let rin = node_inspect(PgRef::from_raw(td.ri.cast()))?;
                if rin.i32s[1] != 0
                    && rin.i32s[2] == 0
                    && rin.ptrs[1].is_null()
                    && !list_member_ptr(PgRef::from_raw(br.cast()), PgRef::from_raw(td.ri.cast()))?
                {
                    let gq = guarded_qual_impl(
                        PgRef::from_raw(root.as_ptr().cast()),
                        PgRef::from_raw(rel.as_ptr().cast()),
                        PgRef::from_raw(td.ri.cast()),
                    )?
                    .as_ptr();
                    if let Some(cand) = cand_of(
                        root,
                        PgRef::from_raw(gq.cast()),
                        table,
                        PgRef::from_raw(td.ri.cast()),
                        aggplan_for_pres,
                        test_dims,
                    )? {
                        cands.push(cand);
                    }
                }
            }
        }
        let out_exprs = crate::plan::unnest::host::rel_paths(PgRef::from_raw(out.as_ptr().cast()))?.arg5;
        collect_filters_walk(PgRef::from_raw(out_exprs.cast()), &mut filters)?;
        let parse = crate::plan::unnest::host::planner_info(crate::pg::opt_abi(root))?.arg0;
        if (node_inspect(PgRef::from_raw(parse))?.u32s[0] & 64) != 0 {
            collect_filters_walk(PgRef::from_raw(group_exprs_of_rs(root)?.as_ptr().cast()), &mut filters)?;
        }
        let having = extra_having(extra)?.as_ptr();
        if !having.is_null() {
            collect_filters_walk(PgRef::from_raw(having.cast()), &mut filters)?;
        }
        for f in list_ptrs(filters.as_ptr().cast()) {
            filter_cands(root, PgRef::from_raw(f.cast()), table, &mut cands, aggplan_for_pres, test_dims)?;
            member_cands(root, PgRef::from_raw(f.cast()), table, &mut cands, aggplan_for_pres, test_dims)?;
        }
        if !splits.is_empty()
            && !split_cands(root, PgListRef::from_raw(splits.as_ptr().cast()), table, &mut cands, aggplan_for_pres)?
        {
            return Ok(Vec::new());
        }
        if filter_exists_ordered(
            root,
            PgListRef::from_raw(filters.as_ptr().cast()),
            PgRef::from_raw(list_make2(out_exprs, having)?.cast()),
            test_dims,
        )? && (aggplan_for_pres.as_ptr().is_null() || cands.len() <= SIFT_AGG_XTESTS)
        {
            Ok(cands)
        } else {
            Ok(Vec::new())
        }
    }
}

fn cmp_op_of(opno: u32, op_out: &mut c_int) -> PlanResult<bool> {
    let neg = get_negator(opno)?;
    let (mut os, mut ns) = ([0i32; 16], [0i32; 16]);
    let l1 = crate::plan::host::inlines::sift_op_strategies(u64::from(opno))?;
    let mut no = 0usize;
    for s in crate::plan::unnest::host::list_ints(l1.cast()).take(16) {
        os[no] = s;
        no += 1;
    }
    let mut nn = 0usize;
    if neg != 0 {
        let l2 = crate::plan::host::inlines::sift_op_strategies(u64::from(neg))?;
        for s in crate::plan::unnest::host::list_ints(l2.cast()).take(16) {
            ns[nn] = s;
            nn += 1;
        }
    }
    Ok(sift_rs_un_exists_cmp_op(&os[..no], &ns[..nn], op_out))
}

fn outer_cmp(
    p: &mut CAggPlan,
    b: &TestBuilt,
    op_node: &crate::plan::unnest::host::SiftUnPgNode,
    out: &mut CSiftAggXCmp,
) -> PlanResult<bool> {
    let sp = node_inspect(unsafe { PgRef::from_raw(b.cand.sp.cast()) })?;
    let mut l = list_first(op_node.child(0))?.as_ptr();
    let mut r = list_nth(op_node.child(0), 1)?.as_ptr();
    let mut opno = op_node.u32s[0];
    if node_inspect(unsafe { PgRef::from_raw(l) })?.tag == TAG_PARAM
        && node_inspect(unsafe { PgRef::from_raw(r) })?.tag == TAG_VAR
    {
        core::mem::swap(&mut l, &mut r);
        opno = get_commutator(opno)?;
    }
    let (ln, rn) = (node_inspect(unsafe { PgRef::from_raw(l) })?, node_inspect(unsafe { PgRef::from_raw(r) })?);
    let elem_relid = crate::plan::unnest::host::rel_paths(unsafe { PgRef::from_raw(b.elem_rel.cast()) })?.i32s[0];
    if opno == 0
        || ln.tag != TAG_VAR
        || rn.tag != TAG_PARAM
        || ln.i32s[0] != elem_relid
        || ln.i32s[2] != 0
        || rn.i32s[0] != PARAM_EXEC
    {
        return Ok(false);
    }
    let pids: Vec<i32> = crate::plan::unnest::host::list_ints(sp.ptrs[1].cast()).collect();
    let k = sift_rs_un_exists_find_param(&pids, rn.i32s[1]);
    if k < 0 {
        return Ok(false);
    }
    let mut col = CSiftAggCol::default();
    let value = list_nth(sp.child(2), k)?.as_ptr();
    if !plan_column_rs(ptr::from_mut(p).cast(), value, false, &mut col)? || col.jmember > 0 || vatt_is_json(col.attno) {
        return Ok(false);
    }
    if !sift_rs_un_exists_outer_cmp_types_ok(ln.u32s[0], col.typid) || !cmp_op_of(opno, &mut out.op)? {
        return Ok(false);
    }
    out.elem = b.map[(ln.i32s[1] - 1) as usize];
    out.outer = col.attno;
    out.outer_type = col.typid;
    Ok(true)
}
fn elem_clause_ok(q: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(unnest_elem_clause_exec_inner(None, q, None, None, true)?.is_some())
}

fn add_cmp(p: &mut CAggPlan, b: &mut TestBuilt, clause: NodeOpt<'_>, group: c_int) -> PlanResult<bool> {
    let cn = node_inspect(clause)?;
    if cn.tag != TAG_OPEXPR || list_len(cn.child(0))? != 2 || b.test.ncmps as usize == SIFT_AGG_XCMPS {
        return Ok(false);
    }
    let mut cmp = CSiftAggXCmp { op: 0, elem: 0, outer: 0, outer_type: 0, group };
    if !outer_cmp(p, b, &cn, &mut cmp)? {
        return Ok(false);
    }
    b.test.cmp[b.test.ncmps as usize] = cmp;
    b.test.ncmps += 1;
    Ok(true)
}

unsafe fn add_or(
    p: &mut CAggPlan,
    b: &mut TestBuilt,
    or_args: PgListRef<'_, Node>,
    inits: &mut InitPlans<'_>,
) -> PlanResult<bool> {
    let group = list_len(unsafe { PgRef::from_raw(b.ors.cast()) })? + 1;
    let mut arms = ptr::null_mut();
    // SAFETY: the plan and OR arms are live throughout qualification.
    unsafe {
        for arm in or_args.iter().flatten() {
            let mut q = ptr::null_mut();
            if !exists_has_subplan_param_inner(Some(arm), inits.params)? && inits.collect(Some(arm))? {
                q = elem_qual_inner(p, PgRef::from_raw(arm.as_ptr().cast()), true)?.as_ptr();
            }
            if q.is_null() && !add_cmp(p, b, PgRef::from_raw(arm.as_ptr().cast()), group)? {
                return Ok(false);
            }
            if !q.is_null() {
                arms = lappend(arms, q)?;
            }
        }
        b.ors = lappend(b.ors.cast(), arms)?.cast();
        Ok(arms.is_null()
            || elem_clause_ok(PgRef::from_raw(
                unnest_or_arms_inner(PgListRef::from_raw(arms.cast()))?.as_ptr().cast(),
            ))?)
    }
}

fn bind_case_node<'un>(n: NodeOpt<'un>, c: &TestCand) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    if pg_equal(n, unsafe { PgRef::from_raw(c.bind.cast()) })? {
        return pg_copy(unsafe { PgRef::from_raw(c.value.cast()) });
    }
    mutator_recurse(n.as_ptr().cast(), bind_case_cb, ptr::from_ref(c).cast_mut().cast())
        .map(|p| unsafe { PgRef::from_raw(p) })
}

unsafe extern "C" fn bind_case_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `bind_case_node` passes `&TestCand` as `ctx` for the mutation walk.
    unsafe {
        cb_finish(
            || bind_case_node(PgRef::from_raw(n.cast()), &*ctx.cast::<TestCand>()).map(|p| p.as_ptr().cast()),
            n,
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}

pub unsafe fn exists_quals(p: &mut CAggPlan, b: &mut TestBuilt) -> PlanResult<bool> {
    // SAFETY: `p.xseed` and `b.elem_rel` are live PG planner handles.
    unsafe {
        let cand = b.cand;
        let existing = PgListRef::<Node>::from_raw((*p.xseed).test_inits.cast());
        let mut inits = InitPlans {
            root: planner::live(p.root)?,
            sub: planner::live(cand.sub)?,
            params: planner::live::<pg::SubPlan, _>(cand.sp)?.par_param(),
            plans: existing.of::<pg::SubPlan>().collect(),
        };
        let rel = planner::live::<pg::RelOptInfo, _>(b.elem_rel)?;
        for ri in rel.baserestrictinfo().of::<pg::RestrictInfo>() {
            if ri.pseudoconstant() {
                return Ok(false);
            }
            let Some(mut clause) = ri.clause() else { return Ok(false) };
            if !cand.bind.is_null() {
                clause = planner::live(bind_case_node(PgRef::from_raw(clause.as_ptr().cast()), &cand)?.as_ptr())?
            }
            if exists_has_subplan_param_inner(Some(clause), inits.params)? {
                let ok = if let Some(or) =
                    clause.cast::<pg::BoolExpr>().filter(|b| b.boolop() == pg::BoolExprType::OR_EXPR)
                {
                    add_or(p, b, or.args(), &mut inits)?
                } else {
                    add_cmp(p, b, PgRef::from_raw(clause.as_ptr().cast()), 0)?
                };
                if !ok {
                    return Ok(false);
                }
                continue;
            }
            if !inits.collect(Some(clause))? {
                return Ok(false);
            }
            let q = elem_qual_inner(p, PgRef::from_raw(clause.as_ptr().cast()), true)?.as_ptr();
            if q.is_null() || !elem_clause_ok(PgRef::from_raw(q.cast()))? {
                return Ok(false);
            }
            b.quals = lappend(b.quals.cast(), q)?.cast();
        }
        if inits.plans.len() != existing.len() {
            let items: Vec<_> = inits.plans.into_iter().map(PgRef::node).collect();
            (*p.xseed).test_inits = exprs::list_of(&items)?.as_ptr().cast();
        }
        Ok(true)
    }
}
