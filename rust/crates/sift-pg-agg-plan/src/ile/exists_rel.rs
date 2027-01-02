use super::key_rels::{Clause, Expr, Rel, Root, may_raise};
use super::native;
use super::safety::planned_query_may_raise_impl;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::ile::leaf;
use crate::ile::pg::{MutAction, list_append, own_column, pg_globals, remap_var, reset_subquery, tree_mutate};
use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::abi::rewrite::AGG_REFUSE_JSON_ORDER;
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::consts::AGG_REFUSE_JOIN;
use crate::plan::expr::compile::pgexpr_plan_ok;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::{SAGG_RCAT_BUDGET, SAGG_RCAT_CHILD_UNAVAIL, SAGG_RCAT_EVAL_ORDER, u64_p};
use crate::plan::join::plan::{add_key_expr_mode, expr_role_impl, join_role};
use crate::plan::join::search::exports::join_dim_rel_ok;
use crate::plan::pb::refuse::single_refused;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::{
    PgBox,
    borrow::{PgListRef, PgRef},
    exprs, planner,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::{Node, pg};
use sift_planner::exists_rel_plan::{
    EXISTS_REL_ACT_ADD_ON, EXISTS_REL_ACT_EQUI_A, EXISTS_REL_ACT_EQUI_B, EXISTS_REL_ACT_PUSH_BASE,
    EXISTS_REL_ACT_SKIP_LATER_DIM, classify_exists_rel_clause, exists_rel_has_later_dim, exists_rel_match_or_resid,
    exists_rel_probe_ok, exists_rel_subquery_cost,
};
fn local_column(var: PgRef<'_, pg::Var>, relid: u32) -> bool {
    var.varlevelsup() == 0 && var.varno() as u32 == relid && var.varattno() > 0
}
fn remap_single_var(node: PgRef<'_, Node>, from: u32) -> Result<Expr<'_>, SiftError> {
    let mut valid = true;
    let out = tree_mutate(Some(node), false, 0, |cur| {
        let Some(expr) = cur else { return Err(SiftError::invariant("the mutator visits a node")) };

        if let Some(var) = expr.cast::<pg::Var>() {
            if local_column(var, from) {
                let mut copy = PgBox::copy_of(var)?;
                remap_var(&mut copy, Some(1), None, None);
                return Ok(MutAction::put(copy));
            }
        } else if let Some(param) = expr.cast::<pg::Param>() {
            if param.paramkind() == pg::ParamKind::PARAM_EXTERN {
                return Ok(MutAction::Replace(Some(sift_pg_base::pg::exprs::copy(expr)?)));
            }
        } else if !matches!(
            expr.tag(),
            pg::NodeTag::T_SubPlan | pg::NodeTag::T_AlternativeSubPlan | pg::NodeTag::T_PlaceHolderVar
        ) {
            return Ok(MutAction::Recurse);
        }
        valid = false;
        Ok(MutAction::Replace(None))
    })?;
    Ok(if valid { out } else { None })
}
fn only_relation(root: Root<'_>, node: PgRef<'_, Node>, relid: u32) -> Result<bool, SiftError> {
    let rels = planner::varnos(Some(root), node)?;
    let only = rels.iter().eq([relid]);
    bms_free(rels.as_ptr().cast())?;
    Ok(only)
}
struct ExistsLookupKey<'a> {
    column: PgRef<'a, pg::Var>,
    expression: Expr<'a>,
    probe: PgRef<'a, Node>,
    left: bool,
}
fn rel_key_side<'a>(
    root: Root<'_>,
    side: PgRef<'a, Node>,
    probe: PgRef<'a, Node>,
    relid: u32,
    left: bool,
) -> Result<Option<ExistsLookupKey<'a>>, SiftError> {
    if !only_relation(root, side, relid)? {
        return Ok(None);
    }
    if let Some(column) = side.cast::<pg::Var>().filter(|&v| local_column(v, relid)) {
        return Ok(Some(ExistsLookupKey { column, expression: None, probe, left }));
    }
    if may_raise(Some(side))?
        || planner::is_volatile(Some(side))?
        || !pgexpr_plan_ok(crate::ile::pg::host_root(root), crate::pg::opt_abi(Some(side)))?
    {
        return Ok(None);
    }
    let column = native::var_ref(
        u64::from(relid),
        0,
        u64::from(exprs::type_of(Some(side))?),
        native_ast::typmod(side.as_ptr().cast())?,
        native_ast::collation(side.as_ptr().cast())?,
        0,
    )?;
    Ok(Some(ExistsLookupKey { column, expression: Some(side), probe, left }))
}
fn clause_has_later_dim(
    sh: &CSiftAggJoinShape,
    clause: PgRef<'_, Node>,
    relid: u32,
    at: i32,
) -> Result<bool, SiftError> {
    let vars = planner::vars(clause)?;
    let mut roles = Vec::with_capacity(vars.len());
    for var in vars.of::<pg::Var>() {
        roles.push(if var.varno() as u32 == relid { at } else { join_role(sh, var.varno() as u32)? });
    }
    Ok(exists_rel_has_later_dim(&roles, at))
}
fn add_rel_equi_keys<'a>(
    root: Root<'a>,
    sh: &mut CSiftAggJoinShape,
    at: i32,
    relid: u32,
    sub_relid: u32,
    on: &[Clause<'a>],
    base: &mut Vec<Clause<'a>>,
    is_left: bool,
) -> Result<bool, SiftError> {
    let dim = at as usize;
    for &restriction in on {
        let Some(cl) = restriction.clause() else { return Ok(false) };
        let raises = may_raise(Some(cl))?;
        let volatile = planner::is_volatile(Some(cl))?;
        let singleton = only_relation(root, cl, relid)?;
        let op = cl.cast::<pg::OpExpr>();
        let (opno, coll, args) = op.map_or((0, 0, PgListRef::NIL), |op| (op.opno(), op.inputcollid(), op.args()));
        let deterministic = op.is_some() && native::guc_bool(2, u64::from(coll))?;
        let hashable = args.len() == 2
            && opno < FIRST_NORMAL_OID
            && deterministic
            && native::operand_bool(22, u64::from(opno), u64::from(exprs::type_of(args.get(0))?), 0, ptr::null_mut())?;
        let key = if !singleton
            && hashable
            && let (Some(a), Some(b)) = (args.get(0), args.get(1))
        {
            match rel_key_side(root, a, b, relid, true)? {
                Some(key) => Some(key),
                None => rel_key_side(root, b, a, relid, false)?,
            }
        } else {
            None
        };
        let later = !is_left && !singleton && key.is_none() && clause_has_later_dim(sh, cl, relid, at)?;
        let mut action = classify_exists_rel_clause(
            singleton,
            raises,
            volatile,
            op.is_some(),
            args.len() as i32,
            opno,
            false,
            deterministic,
            hashable,
            key.as_ref().is_some_and(|k| k.left),
            key.as_ref().is_some_and(|k| !k.left),
            is_left,
            later,
        );
        if matches!(action, EXISTS_REL_ACT_EQUI_A | EXISTS_REL_ACT_EQUI_B) {
            let key = key.ok_or_else(|| SiftError::invariant("missing equality key"))?;
            let eff_op = if key.left { opno } else { native_ast::commutator(opno)? as u32 };
            let role = expr_role_impl(sh, Some(key.probe), false)?;
            let plain = key.probe.tag() == pg::NodeTag::T_Var;
            let usable = plain || pgexpr_plan_ok(crate::ile::pg::host_root(root), crate::pg::opt_abi(Some(key.probe)))?;
            if exists_rel_probe_ok(eff_op, role, at, plain, usable)
                && add_key_expr_mode(
                    &mut sh.dim[dim],
                    Some(key.probe),
                    Some(key.column),
                    key.expression,
                    eff_op,
                    coll,
                    false,
                )?
            {
                continue;
            }
            action = exists_rel_match_or_resid(
                raises,
                volatile,
                is_left,
                !is_left && clause_has_later_dim(sh, cl, relid, at)?,
            );
        }
        match action {
            EXISTS_REL_ACT_PUSH_BASE => {
                let copy = tree_mutate(Some(cl), false, 0, |part| {
                    let Some(mut var) = own_column(part)? else { return Ok(MutAction::Recurse) };
                    remap_var(&mut var, Some(sub_relid), None, None);
                    Ok(MutAction::put(var))
                })?;
                let ri = native::change_ptr(
                    root.as_ptr().cast::<sift_abi::HostPlannerInfo>(),
                    8,
                    copy.as_ptr().cast::<sift_abi::PgNode>(),
                    0,
                )?;
                // SAFETY: make_simple_restrictinfo returns a new planner restriction.
                base.push(unsafe { planner::live(ri)? });
            }
            EXISTS_REL_ACT_ADD_ON => {
                sh.dim[dim].on =
                    crate::plan::host::pg::append(sh.dim[dim].on.cast(), restriction.as_ptr().cast())?.cast()
            }
            EXISTS_REL_ACT_SKIP_LATER_DIM => {}
            _ => return Ok(false),
        }
    }
    Ok(sh.dim[dim].nkeys > 0)
}
#[derive(Debug)]
pub(super) enum PlainRelDim<'a> {
    Refused,
    Joined,
    Anti(Clause<'a>),
}
pub(super) fn exists_plain_rel_dim_impl<'a>(
    root: Root<'a>,
    sub_home: Root<'a>,
    rel: Rel<'a>,
    relid: u32,
    on: &[Clause<'a>],
    mut base: Vec<Clause<'a>>,
    sh: &mut CSiftAggJoinShape,
    at: c_int,
    is_left: bool,
    ndims: c_int,
) -> Result<PlainRelDim<'a>, SiftError> {
    unsafe {
        let r_id = rel.relid();
        let Some(rte) = sub_home.rte(r_id) else { return Ok(PlainRelDim::Refused) };
        if rte.rtekind() != pg::RTEKind::RTE_RELATION
            || rte.inh()
            || !rte.security_quals().is_empty()
            || rte.tablesample().is_some()
        {
            return Ok(PlainRelDim::Refused);
        }
        for ri in &base {
            if planner::is_volatile(Some(ri.node()))? {
                return Ok(PlainRelDim::Refused);
            }
        }
        if !add_rel_equi_keys(root, sh, at, relid, r_id, on, &mut base, is_left)? {
            return Ok(PlainRelDim::Refused);
        }
        let mut quals = Vec::with_capacity(base.len());
        for ri in base {
            let Some(clause) = ri.clause() else { return Ok(PlainRelDim::Refused) };
            let Some(q) = remap_single_var(clause, r_id)? else { return Ok(PlainRelDim::Refused) };
            quals.push(q);
        }
        let quals = exprs::conjunction(&quals)?;
        let oid = u64::from(rte.relid());
        let tbl = native::close_ptr(0, oid, ACCESS_SHARE_LOCK as u64)?;
        let tw = native::close_raw(4, tbl, 0)?;
        let natts = tw[1] as i32;
        let desc = crate::pg::node_ptr(tw[2]);
        let mut first_not_null = None;
        let mut tlist = sift_pg_base::pg::borrow::PgListRef::NIL;
        for att in 1..=natts {
            let aw = native::close_raw(5, desc, att as u64)?;
            let ex = if aw[1] != 0 {
                native::operand_ptr(16, u64::from(INT4OID), -1i32 as i64 as u64, 0, ptr::null_mut())?
            } else {
                if first_not_null.is_none() && aw[2] != 0 {
                    first_not_null = Some(att);
                }
                let tm_c = native::atttype_raw(oid, att as u64)?;
                native::var_ptr(1, att as u64, tm_c[0], tm_c[1], tm_c[2], 0)?
            };
            let aname = if aw[1] != 0 {
                ptr::null_mut::<sift_abi::PgNode>()
            } else {
                (leaf::attribute_name(desc, att as u64)?).cast()
            };
            let te = native::state_ptr(ex, 8, att as u64, aname.cast(), 0)?;
            tlist = list_append(tlist, PgRef::from_raw(te.cast()))?;
        }
        leaf::close_table(tbl, NO_LOCK as u64)?;
        let mut own = PgBox::copy_of(rte)?;
        own.inFromCl = true;
        own.perminfoindex = u32::from(rte.perminfoindex() > 0);
        let perms = planner::copied_permissions(sub_home, rte)?;
        let qrte = own.into_raw().cast::<PgNode>();
        let (qrte_ref, perms_ref) = (PgRef::from_raw(qrte), PgRef::from_raw(perms.cast()));
        let dq = single_rel_query_impl(qrte_ref, perms_ref, u64_p(quals.as_ptr().cast::<sift_abi::PgNode>()), tlist)?;
        // SAFETY: the planner state, the new query and the entry it is named after are live.
        let planned = planner::plan_subquery(root, dq, planner::entry_name(rte)?)?;
        let sub: *mut sift_abi::PgNode = planned.as_ptr().cast();
        if planned_query_may_raise_impl(crate::pg::required_node(&sub.cast())?)? {
            single_refused(AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "plain relation lookup subquery may raise")?;
            return Ok(PlainRelDim::Refused);
        }
        let Some(subpath) = planner::final_path(planned, true)? else {
            single_refused(AGG_REFUSE_JOIN, SAGG_RCAT_CHILD_UNAVAIL, "plain relation lookup child has no path")?;
            return Ok(PlainRelDim::Refused);
        };
        let target = planner::empty_target()?;
        if let Some(source) = rel.reltarget() {
            for expr in source.exprs().iter() {
                let Some(var) = expr.and_then(PgRef::cast::<pg::Var>).filter(|v| v.varattno() > 0) else {
                    return Ok(PlainRelDim::Refused);
                };
                let mut column = PgBox::copy_of(var)?;
                remap_var(&mut column, Some(relid), None, None);
                planner::add_new_to_target(target, column.share().node())?;
            }
        }
        let jd = &mut sh.dim[at as usize];
        let add_columns = |expr: PgRef<'_, Node>| -> Result<(), SiftError> {
            for var in planner::vars(expr)?.of::<pg::Var>() {
                if var.varno() as u32 == relid && var.varattno() > 0 {
                    planner::add_new_to_target(target, exprs::copy(var.node())?)?;
                }
            }
            Ok(())
        };
        for k in 0..jd.nkeys.max(0) as usize {
            // SAFETY: each populated join key has a column and an optional expression.
            let (column, expr) = (planner::live::<Node, _>(jd.key[k])?, PgRef::from_raw(jd.kexpr[k].cast()));
            if let Some(expr) = expr {
                add_columns(expr)?
            } else {
                planner::add_new_to_target(target, exprs::copy(column)?)?
            }
        }
        // SAFETY: ON contains the planner restrictions retained for this join dimension.
        let on = PgListRef::<Node>::from_raw(jd.on.cast());
        for cl in on.of::<pg::RestrictInfo>().filter_map(|ri| ri.clause()) {
            add_columns(cl)?;
        }
        let mut joined = PlainRelDim::Joined;
        let is_anti = sub_home
            .join_info_list()
            .of::<pg::SpecialJoinInfo>()
            .any(|sj| sj.jointype() == pg::JoinType::JOIN_ANTI && sj.min_righthand().iter().eq([r_id]));
        if is_anti {
            let anti_var = if let Some(att) = first_not_null {
                let ty = native::atttype_raw(oid, att as u64)?;
                native::var_ref(u64::from(relid), att as u64, ty[0], ty[1], ty[2], 0)?.node()
            } else if jd.nkeys > 0 && !jd.null_safe[0] && jd.kexpr[0].is_null() {
                // SAFETY: the first key is a live planner expression.
                let key = planner::live::<Node, _>(jd.key[0])?;
                if key.tag() != pg::NodeTag::T_Var {
                    return Ok(PlainRelDim::Refused);
                }
                exprs::copy(key)?
            } else {
                return Ok(PlainRelDim::Refused);
            };
            planner::add_new_to_target(target, exprs::copy(anti_var)?)?;
            let nt = native::make_ptr(8, 1, anti_var.as_ptr(), 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let ri = native::change_ptr(root.as_ptr().cast::<sift_abi::HostPlannerInfo>(), 8, nt, 0)?;
            // SAFETY: the new restriction belongs to the root planner.
            joined = PlainRelDim::Anti(planner::live(ri)?);
        }
        let dim = crate::ile::pg::make_subquery_dim_rel(root, rel, relid, target, planned)?;
        let g = pg_globals()?;
        let tot = exists_rel_subquery_cost(subpath.total_cost(), subpath.rows(), g.cpu_tuple_cost);
        leaf::subquery_path(dim.as_ptr().cast(), subpath.as_ptr().cast(), tot)?;
        let rrte = native::rte_ptr(root.as_ptr().cast(), u64::from(relid))?;
        reset_subquery(&mut *rrte.cast());
        jd.rel = dim.as_ptr().cast();
        jd.lateral = false;
        if !join_dim_rel_ok(root, dim, ndims as i32)? {
            single_refused(AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "plain relation lookup dimension exceeds memory budget")?;
            return Ok(PlainRelDim::Refused);
        }
        Ok(joined)
    }
}
