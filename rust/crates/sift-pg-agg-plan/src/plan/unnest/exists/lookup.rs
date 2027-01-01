use crate::hooks::sift_rs_un_exists_types_compat;
use crate::ile::safety::op_strategy_impl;
use crate::ile::safety::{node_quiet_impl, outer_refs_node_impl, query_qual_may_raise_impl, rte_has_rls_impl};
use crate::ile::{init_plan_of, planned_as};
use crate::pg::{NodeOpt, planner_list, planner_node, required_node};
use crate::plan::abi::unnest::{
    F_JSONB_TO_RECORDSET, IS_NOT_NULL, JOIN_INNER, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::host::pg as host_pg;
use crate::plan::host::unnest::ops::{
    drop_placeholder_nulling, drop_var_nulling, make_any_sublink, make_null_test, make_range_table_ref,
    set_placeholder_expr, set_query_has_sublinks, set_query_jointree, set_query_targets, set_rte_in_from,
    set_rte_join_type, set_rte_perminfo,
};
use crate::plan::unnest::host::{
    TAG_PHV, TAG_QUERY, TAG_VAR, cb_finish, check_stack_and_interrupts, contain_volatile, get_base_type,
    get_commutator, get_opcode, lappend, list_concat, list_copy, list_make1, list_nth, make_ands_explicit,
    make_ands_implicit, make_const, mutator_recurse, node_inspect, pg_copy, pull_varnos_of_level, text_bytes_equal,
};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT4OID, TEXTOID, VARCHAROID};
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::tree;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs,
};
use sift_pg_sys::{Node, pg};
pub(super) fn query_has_tablesample(
    query: PgRef<'_, pg::Query>,
    root: Option<PgRef<'_, pg::PlannerInfo>>,
) -> PlanResult<bool> {
    check_stack_and_interrupts()?;
    let callback = tablesample_walk_cb;
    let context = root.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
    Ok(host_pg::walk_query(query.as_ptr().cast(), callback, context, QTW_EXAMINE_RTES_BEFORE)? != 0)
}
unsafe extern "C" fn tablesample_walk_cb(
    node: *mut c_void,
    root: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: the synchronous query walk supplies a live node and the optional planner passed above.
    unsafe {
        cb_finish(
            || {
                let Some(node) = PgRef::from_raw(node.cast()) else { return Ok(false) };
                has_tablesample(node, PgRef::from_raw(root.cast()))
            },
            true,
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
fn has_tablesample(node: PgRef<'_, Node>, root: Option<PgRef<'_, pg::PlannerInfo>>) -> PlanResult<bool> {
    if let Some(entry) = node.cast::<pg::RangeTblEntry>() {
        return Ok(entry.tablesample().is_some());
    }
    if let Some(query) = node.cast::<pg::Query>() {
        return query_has_tablesample(query, root);
    }
    let subquery = |plan| {
        let Some((sub, query)) = root.and_then(|root| planned_as(root, plan)) else { return Ok(true) };
        query_has_tablesample(query, Some(sub))
    };
    if let Some(plan) = node.cast::<pg::SubPlan>()
        && subquery(plan)?
    {
        return Ok(true);
    }
    if let Some(param) = node.cast::<pg::Param>() {
        if param.paramkind() == pg::ParamKind::PARAM_EXEC
            && let Some(plan) = root.and_then(|r| init_plan_of(r, param))
        {
            return subquery(plan);
        }
        return Ok(false);
    }
    tree::any_child(node, |child| has_tablesample(child, root))
}
pub fn lookup_var_of(n: PgRef<'_, Node>) -> Option<PgRef<'_, pg::Var>> {
    if let Some(cast) = n.cast::<pg::RelabelType>() {
        return cast.arg()?.cast::<pg::Var>().filter(|v| cast.resulttype() == TEXTOID && v.vartype() == VARCHAROID);
    }
    n.cast()
}
pub fn join_op_ok(fn_type: u32, lk_expr: PgRef<'_, Node>, opno: u32) -> PlanResult<bool> {
    let lk_type = exprs::type_of(Some(lk_expr))?;
    if !sift_rs_un_exists_types_compat(fn_type, get_base_type(fn_type)?, lk_type, get_base_type(lk_type)?) {
        return Ok(false);
    }
    if get_opcode(opno)? == 0 {
        return Ok(false);
    }
    if crate::plan::host::pg::type_array(lk_type)? == 0 {
        return Ok(false);
    }
    if (crate::plan::host::pg::join_support(u64::from(opno), u64::from(fn_type))?.flags & 2) == 0 {
        return Ok(false);
    }
    Ok(op_strategy_impl(opno, fn_type)? == BTEQUAL_STRATEGY_NUMBER)
}
pub fn entry(query: PgRef<'_, pg::Query>, index: u32) -> Option<PgRef<'_, pg::RangeTblEntry>> {
    query.rtable().get(index.checked_sub(1)? as usize)?.cast()
}
pub fn single_function(rte: PgRef<'_, pg::RangeTblEntry>) -> Option<PgRef<'_, pg::FuncExpr>> {
    if rte.rtekind() != pg::RTEKind::RTE_FUNCTION || rte.funcordinality() || rte.functions().len() != 1 {
        return None;
    }
    rte.functions().get(0)?.cast::<pg::RangeTblFunction>()?.funcexpr()?.cast()
}
pub fn fn_rte_ok(rte: PgRef<'_, pg::RangeTblEntry>) -> PlanResult<bool> {
    let Some(f) = single_function(rte).filter(|f| f.funcid() == F_JSONB_TO_RECORDSET && f.args().len() == 1) else {
        return Ok(false);
    };
    let Some(arg) = f.args().get(0) else { return Ok(false) };
    let arg = arg.as_ptr().cast();
    if crate::plan::host::pg::ast_sublink(arg)? != 0 || outer_refs_node_impl(planner_node(&arg), 1)? {
        return Ok(false);
    }
    Ok(pull_varnos_of_level(None, unsafe { PgRef::from_raw(arg.cast()) }, 0)?.as_ptr().is_null())
}
pub fn lk_rte_ok(sub: PgRef<'_, pg::Query>, rte: PgRef<'_, pg::RangeTblEntry>) -> PlanResult<bool> {
    Ok(rte.rtekind() == pg::RTEKind::RTE_RELATION
        && matches!(i32::from(rte.relkind() as u8), RELKIND_RELATION | RELKIND_PARTITIONED_TABLE | RELKIND_MATVIEW)
        && rte.tablesample().is_none()
        && !rte.security_barrier()
        && rte.security_quals().is_empty()
        && !rte_has_rls_impl(sub, Some(rte), false)?)
}
#[repr(C)]
struct StripNullingCtx {
    join_rti: u32,
    depth: i32,
}
fn run_strip_nulling<'un>(n: NodeOpt<'un>, c: &mut StripNullingCtx) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_VAR {
        let v = pg_copy(n)?.as_ptr();
        if c.join_rti > 0 && ni.i32s[2] == c.depth {
            drop_var_nulling(required_node(&v)?, c.join_rti)?;
        }
        return Ok(unsafe { PgRef::from_raw(v) });
    }
    if ni.tag == TAG_PHV {
        let phv = pg_copy(n)?.as_ptr();
        let inner = run_strip_nulling(ni.child(0), c)?.as_ptr();
        if c.join_rti > 0 && ni.i32s[0] == c.depth {
            drop_placeholder_nulling(required_node(&phv)?, c.join_rti)?;
        }
        set_placeholder_expr(required_node(&phv)?, planner_node(&inner.cast()));
        return Ok(unsafe { PgRef::from_raw(phv) });
    }
    if ni.tag == TAG_QUERY {
        let mut nested = StripNullingCtx { join_rti: c.join_rti, depth: c.depth + 1 };
        return host_pg::mutate_query(n.as_ptr().cast(), strip_nulling_cb, (&raw mut nested).cast(), 0)
            .map(|p| unsafe { PgRef::from_raw(p) });
    }
    mutator_recurse(n.as_ptr().cast(), strip_nulling_cb, ptr::from_mut(c).cast()).map(|p| unsafe { PgRef::from_raw(p) })
}
unsafe extern "C" fn strip_nulling_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || {
                run_strip_nulling(PgRef::from_raw(n.cast()), &mut *ctx.cast::<StripNullingCtx>())
                    .map(|p| p.as_ptr().cast())
            },
            n.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
pub(super) fn local_column(v: PgRef<'_, pg::Var>, rti: u32) -> bool {
    v.varno() as u32 == rti && v.varlevelsup() == 0 && v.varattno() > 0
}
fn clause_null_on_rel(expr: Option<PgRef<'_, Node>>, lk_rti: u32) -> PlanResult<bool> {
    let Some(node) = expr.and_then(exprs::unrelabeled) else { return Ok(false) };
    if let Some(v) = node.cast::<pg::Var>() {
        return Ok(local_column(v, lk_rti));
    }
    if let Some(b) = node.cast::<pg::BoolExpr>() {
        let args = b.args();
        if b.boolop() == pg::BoolExprType::NOT_EXPR {
            return clause_null_on_rel(args.get(0), lk_rti);
        }
        for arg in args.iter() {
            if !clause_null_on_rel(arg, lk_rti)? {
                return Ok(false);
            }
        }
        return Ok(!args.is_empty());
    }
    let args = if let Some(op) = node.cast::<pg::OpExpr>() {
        if !op_strict(op.opno())? {
            return Ok(false);
        }
        op.args()
    } else if let Some(f) = node.cast::<pg::FuncExpr>() {
        if !func_strict(f.funcid())? {
            return Ok(false);
        }
        f.args()
    } else {
        return Ok(false);
    };
    for arg in args.iter() {
        if clause_null_on_rel(arg, lk_rti)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn clause_rejects_null_rel(clause: Option<PgRef<'_, Node>>, lk_rti: u32) -> PlanResult<bool> {
    let Some(node) = clause.and_then(exprs::unrelabeled) else { return Ok(false) };
    if let Some(b) = node.cast::<pg::BoolExpr>() {
        let args = b.args();
        if b.boolop() == pg::BoolExprType::NOT_EXPR {
            return clause_null_on_rel(args.get(0), lk_rti);
        }
        let any = b.boolop() == pg::BoolExprType::AND_EXPR;
        for arg in args.iter() {
            if clause_rejects_null_rel(arg, lk_rti)? == any {
                return Ok(any);
            }
        }
        return Ok(!any && !args.is_empty());
    }
    if let Some(t) = node.cast::<pg::NullTest>() {
        return Ok(!t.argisrow()
            && t.nulltesttype() == pg::NullTestType::IS_NOT_NULL
            && clause_null_on_rel(t.arg(), lk_rti)?);
    }
    if let Some(t) = node.cast::<pg::BooleanTest>() {
        return match t.booltesttype() {
            pg::BoolTestType::IS_TRUE => clause_rejects_null_rel(t.arg(), lk_rti),
            pg::BoolTestType::IS_FALSE | pg::BoolTestType::IS_NOT_UNKNOWN => clause_null_on_rel(t.arg(), lk_rti),
            _ => Ok(false),
        };
    }
    if let Some(op) = node.cast::<pg::ScalarArrayOpExpr>() {
        let args = op.args();
        return Ok(op.use_or()
            && args.len() == 2
            && ((op_strict(op.opno())? && clause_null_on_rel(args.get(0), lk_rti)?)
                || clause_null_on_rel(args.get(1), lk_rti)?));
    }
    clause_null_on_rel(Some(node), lk_rti)
}
pub fn make_array_saop<'un>(
    e_var: Option<PgRef<'un, sift_pg_sys::pg::Var>>,
    eq_opno: u32,
    inputcollid: u32,
    arr_q: Option<PgRef<'un, sift_pg_sys::pg::Query>>,
    location: i32,
) -> PlanResult<Option<PgRef<'un, sift_pg_sys::pg::ScalarArrayOpExpr>>> {
    Ok(unsafe {
        PgRef::from_raw(
            make_any_sublink(
                planner_node(&(e_var.as_ptr().cast_const() as *mut PgNode).cast()),
                planner_node(&arr_q.as_ptr().cast()),
                eq_opno,
                inputcollid,
                location,
            )?
            .as_ptr()
            .cast::<PgNode>()
            .cast(),
        )
    })
}
fn remap_lk_node<'un>(node: NodeOpt<'un>, lk_rti: u32, sn: &mut StripNullingCtx) -> PlanResult<NodeOpt<'un>> {
    crate::plan::host::pg::ast_change_vars(node.as_ptr().cast(), u64::from(lk_rti), 1, 0)?;
    run_strip_nulling(node, sn)
}
fn build_array_saop<'un>(
    e_var: Option<PgRef<'un, sift_pg_sys::pg::Var>>,
    eq_opno: u32,
    inputcollid: u32,
    lk_expr: NodeOpt<'un>,
    lk_rte: PgRef<'un, pg::RangeTblEntry>,
    sub_rteperminfos: Option<PgRef<'un, sift_pg_sys::pg::Query>>,
    lk_rti: u32,
    join_rti: u32,
    lk_quals: NodeList<'un>,
) -> PlanResult<Option<PgRef<'un, sift_pg_sys::pg::ScalarArrayOpExpr>>> {
    let lk_copy = pg_copy(unsafe { PgRef::from_raw(lk_rte.as_ptr().cast()) })?.as_ptr();
    let mut sn = StripNullingCtx { join_rti, depth: 0 };
    let mut quals =
        remap_lk_node(pg_copy(unsafe { PgRef::from_raw(lk_quals.as_ptr().cast()) })?, lk_rti, &mut sn)?.as_ptr();
    let target = remap_lk_node(pg_copy(lk_expr)?, lk_rti, &mut sn)?.as_ptr();
    let nonnull =
        make_null_test(planner_node(&(pg_copy(unsafe { PgRef::from_raw(target) })?.as_ptr()).cast()), IS_NOT_NULL)?
            .as_ptr()
            .cast::<PgNode>();
    quals = lappend(quals, nonnull)?;
    let perm_idx = lk_rte.perminfoindex();
    set_rte_in_from(required_node(&lk_copy)?, true);
    set_rte_perminfo(required_node(&lk_copy)?, u32::from(perm_idx != 0));
    let perms = if perm_idx == 0 {
        ptr::null_mut()
    } else {
        list_make1(
            pg_copy(unsafe {
                PgRef::from_raw(crate::plan::host::pg::ast_permissions(
                    sub_rteperminfos.as_ptr().cast(),
                    lk_rte.as_ptr().cast(),
                )?)
            })?
            .as_ptr(),
        )?
    };
    let te = crate::plan::host::pg::target_entry(target, 1, c"k".as_ptr() as *mut PgNode, 0, 0)?;
    let quals = make_ands_explicit(quals.cast())? as u64;
    let arr_q =
        single_rel_query_impl(unsafe { PgRef::from_raw(lk_copy) }, unsafe { PgRef::from_raw(perms) }, quals, unsafe {
            PgListRef::from_raw(list_make1(te)?.cast())
        })?;
    make_array_saop(e_var, eq_opno, inputcollid, Some(arr_q), -1)
}
struct JoinEq<'a> {
    element: PgRef<'a, pg::Var>,
    lookup: PgRef<'a, Node>,
    operator: u32,
    collation: u32,
}
fn match_join_eq(c: PgRef<'_, Node>, fn_rti: u32, lk_rti: u32) -> PlanResult<Option<JoinEq<'_>>> {
    let Some(op) = c.cast::<pg::OpExpr>() else { return Ok(None) };
    let args = op.args();
    if args.len() != 2
        || crate::plan::host::pg::ast_sublink(c.as_ptr().cast())? != 0
        || outer_refs_node_impl(Some(c), 0)?
        || !node_quiet_impl(Some(c))?
    {
        return Ok(None);
    }
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else { return Ok(None) };
    let element_var = |v: &PgRef<'_, pg::Var>| local_column(*v, fn_rti);
    let (element, lookup, operator) = if let Some(v) = l.cast::<pg::Var>().filter(element_var) {
        (v, r, op.opno())
    } else if let Some(v) = r.cast::<pg::Var>().filter(element_var) {
        (v, l, get_commutator(op.opno())?)
    } else {
        return Ok(None);
    };
    let collation = op.inputcollid();
    if !lookup_var_of(lookup).is_some_and(|v| local_column(v, lk_rti))
        || operator == 0
        || !join_op_ok(element.vartype(), lookup, operator)?
        || (is_text_type(element.vartype()) && !text_bytes_equal(collation)?)
    {
        return Ok(None);
    }
    Ok(Some(JoinEq { element, lookup, operator, collation }))
}
#[derive(Default)]
struct RelUse {
    element: bool,
    lookup: bool,
    join: bool,
}
impl RelUse {
    fn walk(&mut self, n: PgRef<'_, Node>, fn_rti: u32, lk_rti: u32, join_rti: u32) -> PlanResult<()> {
        if let Some(v) = n.cast::<pg::Var>() {
            if v.varlevelsup() == 0 {
                let vn = v.varno() as u32;
                self.element |= vn == fn_rti;
                self.lookup |= vn == lk_rti;
                self.join |= join_rti > 0 && vn == join_rti;
            }
            return Ok(());
        }
        sift_pg_base::pg::tree::any_child(n, |item| {
            self.walk(item, fn_rti, lk_rti, join_rti)?;
            Ok(false)
        })?;
        Ok(())
    }
}
pub fn try_rewrite_join(sub: PgRef<'_, pg::Query>, jt: PgRef<'_, pg::FromExpr>) -> PlanResult<bool> {
    let from = jt.fromlist();
    let (left, right, outer, join_rti, on) = match from.len() {
        1 => {
            let Some(j) = from.get(0).and_then(PgRef::cast::<pg::JoinExpr>) else { return Ok(false) };
            if !matches!(j.jointype(), pg::JoinType::JOIN_INNER | pg::JoinType::JOIN_LEFT) {
                return Ok(false);
            }
            (j.larg(), j.rarg(), j.jointype() == pg::JoinType::JOIN_LEFT, j.rtindex() as u32, j.quals())
        }
        2 => (from.get(0), from.get(1), false, 0, None),
        _ => return Ok(false),
    };
    let (Some(l), Some(r)) =
        (left.and_then(PgRef::cast::<pg::RangeTblRef>), right.and_then(PgRef::cast::<pg::RangeTblRef>))
    else {
        return Ok(false);
    };
    let (mut fn_rti, mut lk_rti) = (l.rtindex() as u32, r.rtindex() as u32);
    let (Some(mut fn_rte), Some(mut lk_rte)) = (entry(sub, fn_rti), entry(sub, lk_rti)) else { return Ok(false) };
    if !outer && fn_rte.rtekind() != pg::RTEKind::RTE_FUNCTION {
        core::mem::swap(&mut fn_rti, &mut lk_rti);
        core::mem::swap(&mut fn_rte, &mut lk_rte);
    }
    if !fn_rte_ok(fn_rte)? || !lk_rte_ok(sub, lk_rte)? {
        return Ok(false);
    }
    let implicit = |node: PgRef<'_, Node>| make_ands_implicit(unsafe { PgRef::from_raw(node.as_ptr().cast()) });
    let on_quals = on.map(implicit).transpose()?.unwrap_or(None);
    let where_quals = jt.quals().map(implicit).transpose()?.unwrap_or(None);
    let all_quals = list_concat(list_copy(unsafe { PgRef::from_raw(on_quals.as_ptr().cast()) })?, unsafe {
        PgRef::from_raw(where_quals.as_ptr().cast())
    })?
    .as_ptr();
    let mut lk_quals = ptr::null_mut();
    let mut elem_quals = ptr::null_mut();
    let mut eq_match = None;
    // SAFETY: the planner owns both lists of clauses throughout the rewrite.
    let (clauses, filters) = unsafe {
        (PgListRef::<Node>::from_raw(all_quals.cast()), PgListRef::<Node>::from_raw(where_quals.as_ptr().cast()))
    };
    for clause in clauses.iter().flatten() {
        let c = clause.as_ptr().cast();
        if crate::plan::host::pg::ast_sublink(c)? != 0 {
            return Ok(false);
        }
        let mut used = RelUse::default();
        used.walk(clause, fn_rti, lk_rti, join_rti)?;
        if used.join || outer_refs_node_impl(planner_node(&c), 1)? {
            return Ok(false);
        }
        if used.lookup {
            if used.element {
                if eq_match.is_some() {
                    return Ok(false);
                }
                eq_match = match_join_eq(clause, fn_rti, lk_rti)?;
                if eq_match.is_none() {
                    return Ok(false);
                }
            } else {
                if outer_refs_node_impl(planner_node(&c), 0)?
                    || contain_volatile(unsafe { PgRef::from_raw(c) })?
                    || query_qual_may_raise_impl(sub, planner_node(&c))?
                {
                    return Ok(false);
                }
                lk_quals = lappend(lk_quals, c)?;
            }
        } else {
            elem_quals = lappend(elem_quals, c)?;
        }
    }
    let Some(eq) = eq_match else { return Ok(false) };
    if outer {
        let mut strict = false;
        for item in filters.iter() {
            strict |= clause_rejects_null_rel(item, lk_rti)?;
        }
        if !strict {
            return Ok(false);
        }
    }
    let fn_rtr = make_range_table_ref(fn_rti)?.as_ptr().cast::<PgNode>();
    let mut sn = StripNullingCtx { join_rti, depth: 0 };
    let saop = build_array_saop(
        unsafe { PgRef::from_raw(eq.element.as_ptr()) },
        eq.operator,
        eq.collation,
        unsafe { PgRef::from_raw(eq.lookup.as_ptr().cast()) },
        lk_rte,
        unsafe { PgRef::from_raw(sub.rteperminfos().as_ptr().cast()) },
        lk_rti,
        join_rti,
        unsafe { PgListRef::from_raw(lk_quals.cast()) },
    )?
    .as_ptr();
    elem_quals = run_strip_nulling(unsafe { PgRef::from_raw(elem_quals) }, &mut sn)?.as_ptr();
    let new_jt = crate::plan::host::pg::from_expr(
        list_make1(fn_rtr)?,
        make_ands_explicit(lappend(elem_quals, saop.cast())?.cast())?.cast(),
    )?;
    set_rte_in_from(required_node(&lk_rte.as_ptr().cast())?, false);
    if join_rti > 0 {
        let jrte = list_nth(unsafe { PgRef::from_raw(sub.rtable().as_ptr().cast()) }, (join_rti - 1) as i32)?.as_ptr();
        set_rte_in_from(required_node(&jrte)?, false);
        set_rte_join_type(required_node(&jrte)?, JOIN_INNER);
    }
    let c1 = make_const(INT4OID, -1, 0, 4, 1, false, true)?.as_ptr();
    let te = crate::plan::host::pg::target_entry(c1, 1, ptr::null_mut(), 0, 0)?;
    let targets = list_make1(te)?;
    set_query_jointree(sub, planner_node(&new_jt.cast()));
    set_query_has_sublinks(sub, true);
    set_query_targets(sub, planner_list(&targets.cast()));
    Ok(true)
}
pub fn is_text_type(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}
pub fn op_strict(opno: u32) -> PlanResult<bool> {
    Ok(crate::plan::host::pg::operator_info(u64::from(opno))?.strict != 0)
}
fn func_strict(fnid: u32) -> PlanResult<bool> {
    Ok(crate::plan::host::pg::function_info(u64::from(fnid))?.strict != 0)
}
