use crate::ile::safety::{
    initplan_ok_impl, node_quiet_impl, outer_refs_node_impl, query_expr_may_raise_impl, query_outer_refs_impl,
    query_qual_may_raise_impl, query_reads_rls_impl,
};
use crate::ile::unique_key::unique_key;
use crate::ile::{init_plan_of, planned_as};
use crate::pg::{NodeOpt, PlanRootOpt, opt_abi, planner_list, planner_node, required_node};
use crate::plan::abi::unnest::{
    CSiftAggKey, F_JSONB_ARRAY_ELEMENTS, PVC_RECURSE_PLACEHOLDERS, RELKIND_PARTITIONED_TABLE, SIFT_AGG_UNIQUE_KEYS,
};
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::host::unnest::node_inspect_hint;
use crate::plan::host::unnest::ops::{
    make_lateral_rte, raise_var_level, set_join_quals, set_query_has_sublinks, set_query_limit, set_query_where,
    set_rte_perminfo, set_var_no, set_var_no_syn,
};
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::exists::lookup::{
    entry, fn_rte_ok, is_text_type, join_op_ok, lk_rte_ok, local_column, lookup_var_of, make_array_saop, op_strict,
    query_has_tablesample, single_function, try_rewrite_join,
};
use crate::plan::unnest::host::{
    TAG_VAR, cb_finish, check_stack_and_interrupts, contain_volatile, get_commutator, lappend, list_concat, list_make1,
    list_make2, list_ptrs, list_set_nth, make_ands_explicit, make_ands_implicit, make_const, mutator_recurse,
    node_inspect, pg_copy, pull_var_clause, pull_varnos_of_level, text_bytes_equal,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::{borrow::PgIntList, tree};
use sift_pg_sys::{Node, pg};
fn rewrite_in_sublink<'un>(
    sub: PgRef<'un, pg::Query>,
    sl: PgRef<'un, pg::SubLink>,
    fn_rti: u32,
) -> PlanResult<Option<PgRef<'un, pg::ScalarArrayOpExpr>>> {
    if sl.sub_link_type() != pg::SubLinkType::ANY_SUBLINK {
        return Ok(None);
    }
    let (Some(op), Some(query)) =
        (sl.testexpr().and_then(PgRef::cast::<pg::OpExpr>), sl.subselect().and_then(PgRef::cast::<pg::Query>))
    else {
        return Ok(None);
    };
    let args = op.args();
    if args.len() != 2 {
        return Ok(None);
    }
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else { return Ok(None) };
    let (v, param, opno) = if let (Some(v), Some(p)) = (l.cast::<pg::Var>(), r.cast::<pg::Param>()) {
        (v, p, op.opno())
    } else if let (Some(v), Some(p)) = (r.cast::<pg::Var>(), l.cast::<pg::Param>()) {
        (v, p, get_commutator(op.opno())?)
    } else {
        return Ok(None);
    };
    if opno == 0
        || !local_column(v, fn_rti)
        || param.paramkind() != pg::ParamKind::PARAM_SUBLINK
        || param.paramid() != 1
        || !select_ok(query)
        || query.has_target_srfs()
        || query.has_for_update()
    {
        return Ok(None);
    }
    let mut visible = query.target_list().of::<pg::TargetEntry>().filter(|te| !te.resjunk());
    let Some(expr) = visible.next().and_then(|te| te.expr()) else { return Ok(None) };
    if visible.next().is_some()
        || !join_op_ok(v.vartype(), expr, opno)?
        || (is_text_type(v.vartype()) && !text_bytes_equal(op.inputcollid())?)
    {
        return Ok(None);
    }
    let q = query.as_ptr().cast();
    if query_outer_refs_impl(opt_abi(Some(query)))?
        || contain_volatile(unsafe { PgRef::from_raw(q) })?
        || query_expr_may_raise_impl(sub, planner_node(&q))?
        || query_reads_rls_impl(planner_node(&q))?
        || query_has_tablesample(query, None)?
    {
        return Ok(None);
    }
    make_array_saop(
        Some(v),
        opno,
        op.inputcollid(),
        unsafe { PgRef::from_raw(pg_copy(PgRef::from_raw(q))?.as_ptr().cast()) },
        sl.location(),
    )
}
fn try_rewrite_in(sub: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> PlanResult<bool> {
    let from = jt.fromlist();
    if from.len() != 1 {
        return Ok(false);
    }
    let Some(r) = from.get(0).and_then(PgRef::cast::<pg::RangeTblRef>) else { return Ok(false) };
    let fn_rti = r.rtindex() as u32;
    let (Some(rte), Some(filter)) = (entry(sub, fn_rti), jt.quals()) else { return Ok(false) };
    if !fn_rte_ok(rte)? {
        return Ok(false);
    }
    let quals = make_ands_implicit(unsafe { PgRef::from_raw(filter.as_ptr().cast()) })?.as_ptr();
    // SAFETY: make_ands_implicit returns a live list of expressions.
    let clauses = unsafe { PgListRef::<Node>::from_raw(quals.cast()) };
    let mut out = ptr::null_mut();
    let mut changed = false;
    for c in clauses.iter().flatten() {
        let saop = if let Some(link) = c.cast::<pg::SubLink>() {
            rewrite_in_sublink(sub, link, fn_rti)?.as_ptr()
        } else {
            ptr::null_mut()
        };
        if !saop.is_null() {
            changed = true;
            out = lappend(out, saop.cast())?;
        } else {
            out = lappend(out, c.as_ptr().cast())?;
        }
    }
    if changed {
        let quals: *mut PgNode = make_ands_explicit(out.cast())?.cast();
        set_query_has_sublinks(required_node(&sub.as_ptr().cast())?, true);
        set_query_where(required_node(&sub.as_ptr().cast())?, unsafe { PgRef::from_raw(quals.cast()) });
    }
    Ok(changed)
}
fn lookup_probe_qual_node<'un>(n: NodeOpt<'un>, lookup: &mut u32) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n)?.as_ptr();
        if ni.i32s[2] == 0 && ni.i32s[0] as u32 == *lookup {
            set_var_no(required_node(&v)?, 1);
            set_var_no_syn(required_node(&v)?, 1);
        } else {
            raise_var_level(required_node(&v)?, 1);
        }
        return Ok(unsafe { PgRef::from_raw(v) });
    }
    mutator_recurse(n.as_ptr().cast(), lookup_probe_qual_cb, ptr::from_mut(lookup).cast())
        .map(|p| unsafe { PgRef::from_raw(p) })
}
unsafe extern "C" fn lookup_probe_qual_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut lookup = core::ptr::read_unaligned(ctx.cast::<u32>());
        cb_finish(
            || lookup_probe_qual_node(PgRef::from_raw(n.cast()), &mut lookup).map(|p| p.as_ptr().cast()),
            n.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
fn rewrite_unique_left_lookup(q: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> PlanResult<bool> {
    let from = jt.fromlist();
    if from.len() != 1 {
        return Ok(false);
    }
    let Some(join) =
        from.get(0).and_then(PgRef::cast::<pg::JoinExpr>).filter(|j| j.jointype() == pg::JoinType::JOIN_LEFT)
    else {
        return Ok(false);
    };
    let (Some(l), Some(r)) =
        (join.larg().and_then(PgRef::cast::<pg::RangeTblRef>), join.rarg().and_then(PgRef::cast::<pg::RangeTblRef>))
    else {
        return Ok(false);
    };
    let elem = l.rtindex() as u32;
    let mut lookup = r.rtindex() as u32;
    let (Some(rte), Some(f)) = (entry(q, lookup), entry(q, elem).and_then(single_function)) else { return Ok(false) };
    let filter = jt.quals().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let on = join.quals().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    if !lk_rte_ok(q, rte)?
        || query_qual_may_raise_impl(q, planner_node(&filter))?
        || i32::from(rte.relkind() as u8) == RELKIND_PARTITIONED_TABLE
        || (rte.inh() && crate::plan::host::pg::has_subclass(u64::from(rte.relid()))? != 0)
        || !node_quiet_impl(planner_node(&on))?
        || f.funcid() != F_JSONB_ARRAY_ELEMENTS
    {
        return Ok(false);
    }
    let mut keys = [CSiftAggKey { expr: ptr::null(), opno: 0, collid: 0, null_safe: false }; SIFT_AGG_UNIQUE_KEYS];
    let mut nkeys = 0usize;
    let jquals = make_ands_implicit(unsafe { PgRef::from_raw(on) })?.as_ptr();
    // SAFETY: make_ands_implicit returns a live list of expressions.
    let clauses = unsafe { PgListRef::<Node>::from_raw(jquals.cast()) };
    for clause in clauses.iter().flatten() {
        let Some(op) = clause.cast::<pg::OpExpr>() else { return Ok(false) };
        let args = op.args();
        if args.len() != 2 || crate::plan::host::pg::ast_sublink(clause.as_ptr().cast())? != 0 {
            return Ok(false);
        }
        let (Some(a0), Some(a1)) = (args.get(0), args.get(1)) else { return Ok(false) };
        let key = |v: &PgRef<'_, pg::Var>| v.varno() as u32 == lookup && v.varlevelsup() == 0;
        let (kv, probe, opno) = if let Some(kv) = lookup_var_of(a0).filter(key) {
            (kv, a1, op.opno())
        } else if let Some(kv) = lookup_var_of(a1).filter(key) {
            (kv, a0, get_commutator(op.opno())?)
        } else {
            return Ok(false);
        };
        // SAFETY: pull_varnos_of_level returns a planner-owned set for the probe.
        if kv.varattno() <= 0
            || opno == 0
            || !op_strict(opno)?
            || nkeys == SIFT_AGG_UNIQUE_KEYS
            || !unsafe {
                PgSet::from_raw(pull_varnos_of_level(None, PgRef::from_raw(probe.as_ptr().cast()), 0)?.as_ptr().cast())
            }
            .iter()
            .eq([elem as u32])
        {
            return Ok(false);
        }
        keys[nkeys] = CSiftAggKey { expr: kv.as_ptr().cast(), opno, collid: op.inputcollid(), null_safe: false };
        nkeys += 1;
    }
    if nkeys == 0 {
        return Ok(false);
    }
    if !unique_key(rte.relid(), lookup, &keys[..nkeys])? {
        return Ok(false);
    }
    let vars = pull_var_clause(
        unsafe { PgRef::from_raw(list_make2(q.target_list().as_ptr().cast(), filter)?.cast()) },
        PVC_RECURSE_PLACEHOLDERS,
    )?
    .as_ptr();
    for item in list_ptrs(vars.cast()) {
        let vn = node_inspect(unsafe { PgRef::from_raw(item) })?;
        if vn.i32s[0] as u32 == lookup && vn.i32s[1] <= 0 {
            return Ok(false);
        }
    }
    let rte_ptr = rte.as_ptr().cast();
    let inner = pg_copy(unsafe { PgRef::from_raw(rte_ptr) })?.as_ptr();
    let perms = if rte.perminfoindex() != 0 {
        let p = list_make1(
            pg_copy(unsafe {
                PgRef::from_raw(crate::plan::host::pg::ast_permissions(q.rteperminfos().as_ptr().cast(), rte_ptr)?)
            })?
            .as_ptr(),
        )?;
        set_rte_perminfo(required_node(&inner)?, 1);
        p
    } else {
        ptr::null_mut()
    };
    let eo = crate::plan::host::pg::ast_expand_rte(unsafe { PgRef::from_raw(inner) }, 1)?;
    let (names, cols) = (eo.names, eo.columns);
    let mut tlist = ptr::null_mut();
    for (i, (name_node, col)) in list_ptrs(names.cast()).zip(list_ptrs(cols.cast())).enumerate() {
        let name = node_inspect(unsafe { PgRef::from_raw(name_node) })?.cstr as *mut PgNode;
        tlist = lappend(tlist, crate::plan::host::pg::target_entry(col, (i + 1) as i64, name, 0, 0)?)?;
    }
    let probe_q = lookup_probe_qual_node(unsafe { PgRef::from_raw(on) }, &mut lookup)?.as_ptr();
    let subq: *mut PgNode = single_rel_query_impl(
        unsafe { PgRef::from_raw(inner) },
        unsafe { PgRef::from_raw(perms) },
        probe_q as u64,
        planner_list(&tlist),
    )?
    .as_ptr()
    .cast();
    let lim1 = make_const(INT8OID, -1, 0, 8, 1, false, true)?.as_ptr();
    set_query_limit(required_node(&subq)?, planner_node(&lim1.cast()));
    let alias: *mut PgNode = rte.alias().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let eref: *mut PgNode = rte.eref().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let lateral =
        make_lateral_rte(planner_node(&alias.cast()), planner_node(&eref.cast()), planner_node(&subq.cast()))?
            .as_ptr()
            .cast::<PgNode>();
    list_set_nth(unsafe { PgRef::from_raw(q.rtable().as_ptr().cast()) }, (lookup - 1) as i32, unsafe {
        PgRef::from_raw(lateral.cast())
    })?;
    set_join_quals(required_node(&join.as_ptr().cast())?, None);
    Ok(true)
}
fn select_ok(q: PgRef<'_, pg::Query>) -> bool {
    q.command_type() == pg::CmdType::CMD_SELECT && !q.has_modifying_cte() && q.row_marks().is_empty()
}
fn rewrite_exists_sublink(query: PgRef<'_, pg::Query>) -> PlanResult<bool> {
    let Some(jt) = query.jointree() else { return Ok(false) };
    if !select_ok(query)
        || query.has_aggs()
        || query.has_window_funcs()
        || query.has_target_srfs()
        || query.has_for_update()
        || !query.group_clause().is_empty()
        || !query.grouping_sets().is_empty()
        || query.having_qual().is_some()
        || query.limit_count().is_some()
        || query.limit_offset().is_some()
        || !query.distinct_clause().is_empty()
        || query.set_operations().is_some()
        || !query.cte_list().is_empty()
    {
        return Ok(false);
    }
    let tl = query.target_list().as_ptr().cast();
    if crate::plan::host::pg::ast_sublink(tl)? != 0
        || outer_refs_node_impl(planner_node(&tl), 1)?
        || contain_volatile(unsafe { PgRef::from_raw(tl) })?
        || query_expr_may_raise_impl(query, planner_node(&tl))?
    {
        return Ok(false);
    }
    Ok(try_rewrite_join(query, jt)? || rewrite_unique_left_lookup(query, jt)? || try_rewrite_in(query, jt)?)
}
fn rewrite_walk(n: PgRef<'_, Node>, changed: &mut bool) -> PlanResult<()> {
    check_stack_and_interrupts()?;
    if let Some(link) = n.cast::<pg::SubLink>() {
        if let Some(sub) = link.subselect().and_then(PgRef::cast::<pg::Query>) {
            if link.sub_link_type() == pg::SubLinkType::EXISTS_SUBLINK && rewrite_exists_sublink(sub)? {
                *changed = true;
            } else {
                rewrite_query(sub, changed)?
            }
        }
        return Ok(());
    }
    if let Some(query) = n.cast::<pg::Query>() {
        return rewrite_query(query, changed);
    }
    sift_pg_base::pg::tree::any_child(n, |item| {
        rewrite_walk(item, changed)?;
        Ok(false)
    })?;
    Ok(())
}
fn rewrite_query(q: PgRef<'_, pg::Query>, changed: &mut bool) -> PlanResult<()> {
    for cte in q.cte_list().of::<pg::CommonTableExpr>() {
        if let Some(query) = cte.ctequery().and_then(PgRef::cast::<pg::Query>) {
            rewrite_query(query, changed)?
        }
    }
    for rte in q.rtable().of::<pg::RangeTblEntry>() {
        if rte.rtekind() == pg::RTEKind::RTE_SUBQUERY
            && let Some(sub) = rte.subquery()
        {
            rewrite_query(sub, changed)?
        }
    }
    for item in [q.jointree().and_then(|jt| jt.quals()), q.target_list().node(), q.having_qual()].into_iter().flatten()
    {
        rewrite_walk(item, changed)?;
    }
    Ok(())
}
pub(crate) fn exists_lookup_rewrite_impl(q: NodeOpt<'_>) -> PlanResult<bool> {
    // SAFETY: the rewrite pass receives a live query or NULL.
    let Some(query) = (unsafe { PgRef::<pg::Query>::from_raw(q.as_ptr().cast()) }).filter(|q| select_ok(*q)) else {
        return Ok(false);
    };
    let mut changed = false;
    rewrite_query(query, &mut changed)?;
    Ok(changed)
}
pub fn exists_has_subplan_param_inner(n: Option<PgRef<'_, Node>>, params: PgIntList<'_>) -> PlanResult<bool> {
    tree::finds(n, false, &mut |node| {
        check_stack_and_interrupts()?;
        Ok(node
            .cast::<pg::Param>()
            .map(|p| p.paramkind() == pg::ParamKind::PARAM_EXEC && params.iter().any(|id| id == p.paramid())))
    })
}
#[repr(C)]
struct CPlannerParamItem {
    r#type: pg::NodeTag,
    item: *mut pg::Node,
    param_id: i32,
}
fn outer_exec_param(root: PgRef<'_, pg::PlannerInfo>, id: i32) -> bool {
    core::iter::successors(root.parent_root(), |r| r.parent_root()).any(|r| {
        r.plan_params().iter().flatten().any(|p| unsafe { (*p.as_ptr().cast::<CPlannerParamItem>()).param_id == id })
    })
}
fn adopt_initplan_ok(
    root: PgRef<'_, pg::PlannerInfo>,
    param: PgRef<'_, pg::Param>,
    plan: PgRef<'_, pg::SubPlan>,
) -> PlanResult<bool> {
    let Some((sub, query)) = planned_as(root, plan) else { return Ok(false) };
    Ok(initplan_ok_impl(root, planner_node(&param.as_ptr().cast()))?
        && plan.sub_link_type() == pg::SubLinkType::ARRAY_SUBLINK
        && !query_reads_rls_impl(Some(query))?
        && !query_has_tablesample(query, Some(sub))?)
}
pub(super) struct InitPlans<'a> {
    pub root: PgRef<'a, pg::PlannerInfo>,
    pub sub: PgRef<'a, pg::PlannerInfo>,
    pub params: PgIntList<'a>,
    pub plans: Vec<PgRef<'a, pg::SubPlan>>,
}
impl InitPlans<'_> {
    pub fn collect(&mut self, clause: Option<PgRef<'_, Node>>) -> PlanResult<bool> {
        Ok(!tree::finds(clause, false, &mut |node| {
            check_stack_and_interrupts()?;
            if matches!(node.tag(), pg::NodeTag::T_SubPlan | pg::NodeTag::T_AlternativeSubPlan | pg::NodeTag::T_SubLink)
            {
                return Ok(Some(true));
            }
            let Some(param) = node.cast::<pg::Param>() else { return Ok(None) };
            Ok(Some(!self.accept_param(param)?))
        })?)
    }
    fn accept_param(&mut self, param: PgRef<'_, pg::Param>) -> PlanResult<bool> {
        if param.paramkind() == pg::ParamKind::PARAM_EXTERN {
            return Ok(true);
        }
        if param.paramkind() != pg::ParamKind::PARAM_EXEC || self.params.iter().any(|id| id == param.paramid()) {
            return Ok(false);
        }
        if let Some(plan) = init_plan_of(self.sub, param) {
            if !adopt_initplan_ok(self.sub, param, plan)? {
                return Ok(false);
            }
            if !self.plans.iter().any(|p| p.plan_id() == plan.plan_id()) {
                self.plans.push(plan)
            }
            return Ok(true);
        }
        if let Some(plan) = init_plan_of(self.root, param) {
            return adopt_initplan_ok(self.root, param, plan);
        }
        Ok(outer_exec_param(self.root, param.paramid()))
    }
}
pub fn exists_inits_cost_inner(root: PgRef<'_, pg::PlannerInfo>, inits: PgListRef<'_, Node>) -> PlanResult<f64> {
    let Some(glob) = root.glob() else { return Ok(0.0) };
    let mut cost = 0.0;
    for plan in inits.of::<pg::SubPlan>() {
        if let Some(ip) =
            usize::try_from(plan.plan_id()).ok().and_then(|id| id.checked_sub(1)).and_then(|at| glob.subplans().get(at))
        {
            cost += node_inspect_hint(unsafe { PgRef::from_raw(ip.as_ptr().cast()) }, 1)?.f64;
        }
    }
    Ok(cost)
}
pub(crate) unsafe fn exists_adopt_inits_impl(root: PlanRootOpt<'_>, ext: Option<&mut CSiftAggExt>) -> PlanResult<()> {
    let Some(ext) = ext else { return Ok(()) };
    // SAFETY: caller provides live `root` and `ext`.
    unsafe {
        if !(*ext).test_inits.is_null() {
            let planner = sift_pg_base::pg::planner::live::<pg::PlannerInfo, _>(root.as_ptr())?;
            let merged = list_concat(
                PgRef::from_raw(planner.init_plans().as_ptr().cast()),
                pg_copy(PgRef::from_raw((*ext).test_inits.cast()))?,
            )?
            .as_ptr();
            (*planner.as_ptr()).init_plans = merged.cast();
            (*ext).test_inits = ptr::null_mut();
        }
        Ok(())
    }
}
