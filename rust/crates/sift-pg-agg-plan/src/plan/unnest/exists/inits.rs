use crate::ile::{init_plan_of, planned_as};
use crate::pg::PlanRootOpt;
use crate::plan::abi::unnest::{
    CSiftAggKey, F_JSONB_ARRAY_ELEMENTS, PVC_RECURSE_PLACEHOLDERS, RELKIND_PARTITIONED_TABLE, SIFT_AGG_UNIQUE_KEYS,
};
use crate::plan::host::{client::fd_get, fields::FD_PLANNERPARAMITEM_PARAMID, unnest::node_inspect_hint};
use crate::plan::unnest::exists::lookup::{
    entry, fn_rte_ok, is_text_type, join_op_ok, lk_rte_ok, local_column, lookup_var_of, make_array_saop, op_strict,
    query_has_tablesample, single_function, try_rewrite_join,
};
use crate::plan::unnest::host::{
    UNNEST_TAG_VAR as TAG_VAR, cb_finish, check_stack_and_interrupts, contain_volatile, get_commutator, lappend,
    list_concat, list_make1, list_make2, list_set_nth, make_ands_explicit, make_ands_implicit, make_const,
    mutator_recurse, node_inspect, pg_copy, pull_var_clause, pull_varnos_of_level, requests, text_bytes_equal,
};
use crate::plan::unnest::host_plan::safety_flag;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::{borrow::PgIntList, tree};
use sift_pg_sys::{Node, pg};
fn rewrite_in_sublink(
    sub: PgRef<'_, pg::Query>,
    sl: PgRef<'_, pg::SubLink>,
    fn_rti: u32,
) -> Result<*mut pg::ScalarArrayOpExpr, SiftError> {
    if sl.sub_link_type() != pg::SubLinkType::ANY_SUBLINK {
        return Ok(ptr::null_mut());
    }
    let (Some(op), Some(query)) =
        (sl.testexpr().and_then(PgRef::cast::<pg::OpExpr>), sl.subselect().and_then(PgRef::cast::<pg::Query>))
    else {
        return Ok(ptr::null_mut());
    };
    let args = op.args();
    if args.len() != 2 {
        return Ok(ptr::null_mut());
    }
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else { return Ok(ptr::null_mut()) };
    let (v, param, opno) = if let (Some(v), Some(p)) = (l.cast::<pg::Var>(), r.cast::<pg::Param>()) {
        (v, p, op.opno())
    } else if let (Some(v), Some(p)) = (r.cast::<pg::Var>(), l.cast::<pg::Param>()) {
        (v, p, get_commutator(op.opno())?)
    } else {
        return Ok(ptr::null_mut());
    };
    if opno == 0
        || !local_column(v, fn_rti)
        || param.paramkind() != pg::ParamKind::PARAM_SUBLINK
        || param.paramid() != 1
        || !select_ok(query)
        || query.has_target_srfs()
        || query.has_for_update()
    {
        return Ok(ptr::null_mut());
    }
    let mut visible = query.target_list().of::<pg::TargetEntry>().filter(|te| !te.resjunk());
    let Some(expr) = visible.next().and_then(|te| te.expr()) else { return Ok(ptr::null_mut()) };
    if visible.next().is_some()
        || !join_op_ok(v.vartype(), expr, opno)?
        || (is_text_type(v.vartype()) && !text_bytes_equal(op.inputcollid())?)
    {
        return Ok(ptr::null_mut());
    }
    let q = query.as_ptr().cast();
    if safety_flag(11, q, ptr::null(), 0)?
        || contain_volatile(q)?
        || safety_flag(9, sub.as_ptr().cast(), q, 0)?
        || safety_flag(12, q, ptr::null(), 0)?
        || query_has_tablesample(query, None)?
    {
        return Ok(ptr::null_mut());
    }
    make_array_saop(v.as_ptr(), opno, op.inputcollid(), pg_copy(q)?.cast(), sl.location())
}
fn try_rewrite_in(sub: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> Result<bool, SiftError> {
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
    let quals = make_ands_implicit(filter.as_ptr().cast())?;
    // SAFETY: make_ands_implicit returns a live list of expressions.
    let clauses = unsafe { PgListRef::<Node>::from_raw(quals.cast()) };
    let mut out = ptr::null_mut();
    let mut changed = false;
    for c in clauses.iter().flatten() {
        let saop = if let Some(link) = c.cast::<pg::SubLink>() {
            rewrite_in_sublink(sub, link, fn_rti)?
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
        let mut qr = requests::EditNode::default();
        qr.i32s[0] = 8;
        qr.i32s[1] = 2 | 16;
        qr.i32s[2] = 1;
        qr.arg0 = sub.as_ptr().cast();
        qr.arg4 = make_ands_explicit(out.cast())?.cast();
        qr.execute(36)?;
    }
    Ok(changed)
}
fn lookup_probe_qual_node(n: *mut PgNode, lookup: &mut u32) -> Result<*mut PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n.cast())?;
        let mut mr = requests::EditNode::default();
        mr.i32s[0] = 1;
        if ni.i32s[2] == 0 && ni.i32s[0] as u32 == *lookup {
            mr.u32s[1] = 1 | 2;
            mr.i32s[1] = 1;
            mr.i32s[2] = 1;
        } else {
            mr.i32s[3] = 1;
        }
        mr.arg0 = v;
        mr.execute(36)?;
        return Ok(v);
    }
    mutator_recurse(n.cast(), (lookup_probe_qual_cb as *mut u8).cast(), ptr::from_mut(lookup).cast())
}
unsafe extern "C" fn lookup_probe_qual_cb(
    n: *mut PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut lookup = core::ptr::read_unaligned(ctx.cast::<u32>());
        cb_finish(|| lookup_probe_qual_node(n.cast(), &mut lookup).map(|p| p.cast()), n.cast(), st, err)
    }
}
fn rewrite_unique_left_lookup(q: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> Result<bool, SiftError> {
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
        || safety_flag(10, q.as_ptr().cast(), filter, 0)?
        || i32::from(rte.relkind() as u8) == RELKIND_PARTITIONED_TABLE
        || (rte.inh() && crate::plan::host::pg::has_subclass(u64::from(rte.relid()))? != 0)
        || !safety_flag(1, on, ptr::null(), 0)?
        || f.funcid() != F_JSONB_ARRAY_ELEMENTS
    {
        return Ok(false);
    }
    let mut keys = [CSiftAggKey { expr: ptr::null(), opno: 0, collid: 0, null_safe: false }; SIFT_AGG_UNIQUE_KEYS];
    let mut nkeys = 0usize;
    let jquals = make_ands_implicit(on)?;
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
                PgSet::from_raw(pull_varnos_of_level(None, PgRef::from_raw(probe.as_ptr().cast()), 0)?.cast())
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
    let mut uqr = requests::PlanAction::default();
    uqr.u32s[0] = rte.relid();
    uqr.u32s[1] = lookup;
    uqr.i32s[0] = nkeys as i32;
    uqr.arg0 = keys.as_ptr() as *mut PgNode;
    if uqr.execute(31)?.u64s[0] == 0 {
        return Ok(false);
    }
    let vars = pull_var_clause(list_make2(q.target_list().as_ptr().cast(), filter)?.cast(), PVC_RECURSE_PLACEHOLDERS)?;
    for item in crate::plan::unnest::host::list_ptrs(vars.cast()) {
        let vn = node_inspect(item)?;
        if vn.i32s[0] as u32 == lookup && vn.i32s[1] <= 0 {
            return Ok(false);
        }
    }
    let rte_ptr = rte.as_ptr().cast();
    let inner = pg_copy(rte_ptr)?;
    let perms = if rte.perminfoindex() != 0 {
        let p =
            list_make1(pg_copy(crate::plan::host::pg::ast_permissions(q.rteperminfos().as_ptr().cast(), rte_ptr)?)?)?;
        let mut ir = requests::EditNode::default();
        ir.i32s[0] = 9;
        ir.i32s[1] = 2;
        ir.i32s[3] = 1;
        ir.arg0 = inner;
        ir.execute(36)?;
        p
    } else {
        ptr::null_mut()
    };
    let eo = crate::plan::host::pg::ast_expand_rte(unsafe { PgRef::from_raw(inner) }, 1)?;
    let (names, cols) = (eo.names, eo.columns);
    let mut tlist = ptr::null_mut();
    for (i, (name_node, col)) in crate::plan::unnest::host::list_ptrs(names.cast())
        .zip(crate::plan::unnest::host::list_ptrs(cols.cast()))
        .enumerate()
    {
        let name = node_inspect(name_node)?.cstr as *mut PgNode;
        tlist = lappend(tlist, crate::plan::host::pg::target_entry(col, (i + 1) as i64, name, 0, 0)?)?;
    }
    let probe_q = lookup_probe_qual_node(on, &mut lookup)?;
    let subq =
        requests::PlanAction { arg0: inner, arg1: perms, arg2: probe_q.cast(), arg3: tlist, ..Default::default() }
            .execute(54)?
            .arg0;
    let lim1 = make_const(INT8OID, -1, 0, 8, 1, false, true)?;
    let mut qlr = requests::EditNode::default();
    qlr.i32s[0] = 8;
    qlr.i32s[1] = 8;
    qlr.arg0 = subq;
    qlr.arg3 = lim1;
    qlr.execute(36)?;
    let mut lrr = requests::EditNode::default();
    lrr.i32s[0] = 5;
    lrr.arg0 = rte.alias().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    lrr.arg1 = rte.eref().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    lrr.arg2 = subq;
    let lateral = lrr.execute(35)?.arg0;
    list_set_nth(q.rtable().as_ptr().cast(), (lookup - 1) as i32, lateral.cast())?;
    let mut jqr = requests::EditNode::default();
    jqr.i32s[0] = 10;
    jqr.arg0 = join.as_ptr().cast();
    jqr.execute(36)?;
    Ok(true)
}
fn select_ok(q: PgRef<'_, pg::Query>) -> bool {
    q.command_type() == pg::CmdType::CMD_SELECT && !q.has_modifying_cte() && q.row_marks().is_empty()
}
fn rewrite_exists_sublink(query: PgRef<'_, pg::Query>) -> Result<bool, SiftError> {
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
        || safety_flag(4, tl, ptr::null(), 1)?
        || contain_volatile(tl)?
        || safety_flag(9, query.as_ptr().cast(), tl, 0)?
    {
        return Ok(false);
    }
    Ok(try_rewrite_join(query, jt)? || rewrite_unique_left_lookup(query, jt)? || try_rewrite_in(query, jt)?)
}
fn rewrite_walk(n: PgRef<'_, Node>, changed: &mut bool) -> Result<(), SiftError> {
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
fn rewrite_query(q: PgRef<'_, pg::Query>, changed: &mut bool) -> Result<(), SiftError> {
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
pub(crate) fn exists_lookup_rewrite_impl(q: *mut PgNode) -> Result<bool, SiftError> {
    // SAFETY: the rewrite pass receives a live query or NULL.
    let Some(query) = (unsafe { PgRef::<pg::Query>::from_raw(q.cast()) }).filter(|q| select_ok(*q)) else {
        return Ok(false);
    };
    let mut changed = false;
    rewrite_query(query, &mut changed)?;
    Ok(changed)
}
pub fn exists_has_subplan_param_inner(n: Option<PgRef<'_, Node>>, params: PgIntList<'_>) -> Result<bool, SiftError> {
    tree::finds(n, false, &mut |node| {
        check_stack_and_interrupts()?;
        Ok(node
            .cast::<pg::Param>()
            .map(|p| p.paramkind() == pg::ParamKind::PARAM_EXEC && params.iter().any(|id| id == p.paramid())))
    })
}
fn outer_exec_param(root: PgRef<'_, pg::PlannerInfo>, id: i32) -> bool {
    core::iter::successors(root.parent_root(), |r| r.parent_root()).any(|r| {
        r.plan_params().iter().flatten().any(|p| fd_get(p.as_ptr().cast(), FD_PLANNERPARAMITEM_PARAMID) as i32 == id)
    })
}
fn adopt_initplan_ok(
    root: PgRef<'_, pg::PlannerInfo>,
    param: PgRef<'_, pg::Param>,
    plan: PgRef<'_, pg::SubPlan>,
) -> Result<bool, SiftError> {
    let Some((sub, query)) = planned_as(root, plan) else { return Ok(false) };
    Ok(safety_flag(16, root.as_ptr().cast(), param.as_ptr().cast(), 0)?
        && plan.sub_link_type() == pg::SubLinkType::ARRAY_SUBLINK
        && !safety_flag(12, query.as_ptr().cast(), ptr::null(), 0)?
        && !query_has_tablesample(query, Some(sub))?)
}
pub(super) struct InitPlans<'a> {
    pub root: PgRef<'a, pg::PlannerInfo>,
    pub sub: PgRef<'a, pg::PlannerInfo>,
    pub params: PgIntList<'a>,
    pub plans: Vec<PgRef<'a, pg::SubPlan>>,
}
impl InitPlans<'_> {
    pub fn collect(&mut self, clause: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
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
    fn accept_param(&mut self, param: PgRef<'_, pg::Param>) -> Result<bool, SiftError> {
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
pub fn exists_inits_cost_inner(root: PgRef<'_, pg::PlannerInfo>, inits: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    let Some(glob) = root.glob() else { return Ok(0.0) };
    let mut cost = 0.0;
    for plan in inits.of::<pg::SubPlan>() {
        if let Some(ip) =
            usize::try_from(plan.plan_id()).ok().and_then(|id| id.checked_sub(1)).and_then(|at| glob.subplans().get(at))
        {
            cost += node_inspect_hint(ip.as_ptr().cast(), 1)?.f64;
        }
    }
    Ok(cost)
}
pub(crate) unsafe fn exists_adopt_inits_impl(root: PlanRootOpt<'_>, ext: *mut CSiftAggExt) -> Result<(), SiftError> {
    if ext.is_null() {
        return Ok(());
    }
    // SAFETY: caller provides live `root` and `ext`.
    unsafe {
        if !(*ext).test_inits.is_null() {
            let cur_inits =
                crate::pg::u64_ptr::<u8>(crate::plan::unnest::host::planner_info(crate::pg::opt_abi(root))?.u64s[1]);
            let merged = list_concat(cur_inits.cast(), pg_copy((*ext).test_inits.cast())?)?;
            let mut sr = requests::PlannerRelation::default();
            sr.arg0 = root.as_ptr().cast();
            sr.i32s[0] = 3;
            sr.arg1 = merged;
            sr.execute()?;
            (*ext).test_inits = ptr::null_mut();
        }
        Ok(())
    }
}
