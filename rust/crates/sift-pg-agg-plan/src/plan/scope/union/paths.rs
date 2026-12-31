//! Offers a join with the union of two scope lists of members as a probe of their indexes.
use super::node::PATH;
use super::{find_union_scope, union_open_scope_ix};
use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::host::scope::summary;
use crate::plan::scope::matching::{key_clause, pred_implied};
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{PG_LOCK_ACCESS_SHARE, cost_snapshot, guc_snapshot, scope_pg_call};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::build::PgListBuf;
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_base::pg::{exprs, planner, tree};
use sift_pg_sys::pg::{
    CmdType, Const, EquivalenceClass, EquivalenceMember, JoinPathExtraData, JoinType, NestPath, Node, OpExpr, Path,
    PlaceHolderVar, PlannerInfo, Query, RTEKind, RelOptInfo, RelOptKind, RestrictInfo, SetOperation, SetOperationStmt,
    SpecialJoinInfo, Var,
};
use sift_scope_plan::union_probe::{
    JT_INNER, JT_SEMI, JT_UNIQUE_INNER, JT_UNIQUE_OUTER, UnionProbeMemoEntry, UnionProbePlan, check_union_probe_cost,
    estimate_union_probe_rows, i64_eq_func, orient_union_semi_join,
};

type Expr<'p> = PgRef<'p, Node>;
type Rel<'p> = PgRef<'p, RelOptInfo>;
type Clause<'p> = PgRef<'p, RestrictInfo>;

fn address<T>(node: PgRef<'_, T>) -> u64 {
    node.as_ptr() as usize as u64
}

fn is_base(rel: Rel<'_>, kind: RTEKind) -> bool {
    rel.reloptkind() == RelOptKind::RELOPT_BASEREL && rel.rtekind() == kind
}

/// The query of a subquery with a set operation at its top.
fn union_query<'p>(rel: Rel<'p>) -> Option<(PgRef<'p, Query>, Option<PgRef<'p, SetOperationStmt>>)> {
    let query = rel.subroot().filter(|_| is_base(rel, RTEKind::RTE_SUBQUERY))?.parse()?;
    Some((query, query.set_operations()?.cast()))
}

fn is_column(expr: Expr<'_>, rti: u32, column: i16) -> bool {
    expr.cast::<Var>()
        .is_some_and(|var| var.varno() as u32 == rti && var.varattno() == column && var.varlevelsup() == 0)
}

fn same_var(a: Expr<'_>, b: Expr<'_>) -> Result<bool, SiftError> {
    Ok(a == b || (a.cast::<Var>().is_some() && b.cast::<Var>().is_some() && exprs::equal(Some(a), Some(b))?))
}

/// Both sides of `a = b` with the equality of integers of the type of `a`.
fn integer_equality<'p>(clause: Clause<'p>) -> Result<Option<[Expr<'p>; 2]>, SiftError> {
    let Some(operation) = clause.clause().and_then(|clause| clause.node().cast::<OpExpr>()) else {
        return Ok(None);
    };
    let (2, Some(a), Some(b)) = (operation.args().len(), operation.args().get(0), operation.args().get(1)) else {
        return Ok(None);
    };
    let (kind, other) = (exprs::type_of(Some(a))?, exprs::type_of(Some(b))?);
    let equality = i64_eq_func(kind);
    let known = equality != 0 && kind == other && nodes::operator_info(operation.opno().into())? as u32 == equality;
    Ok(known.then_some([a, b]))
}

/// The expression of `rows` that the join compares with the column of the union, and the relations it reads.
fn probed_key<'p>(
    clause: Clause<'p>,
    rows: Rel<'p>,
    union: Rel<'p>,
) -> Result<Option<(Expr<'p>, PgSet<'p>)>, SiftError> {
    let Some([left, right]) = integer_equality(clause)? else {
        return Ok(None);
    };
    let sides = [(left, right, clause.right_relids()), (right, left, clause.left_relids())];
    let own = |expr: Expr<'_>| {
        expr.cast::<Var>().is_some_and(|var| var.varno() as u32 == union.relid() && var.varattno() == 1)
    };
    let key = sides.into_iter().find(|&(member, _, relids)| own(member) && relids.is_subset(rows.relids()));
    Ok(key.map(|(_, key, relids)| (key, relids)))
}

/// How often the key changes from row to row: a nested loop repeats it for each row of its inner side.
fn key_runs<'p>(path: PgRef<'p, Path>, key: Expr<'_>, relids: PgSet<'_>) -> f64 {
    let (mut path, mut runs) = (path, path.rows());
    if key.cast::<Var>().is_none() || relids.is_empty() {
        return runs;
    }
    while let Some(outer) = path.node().cast::<NestPath>().and_then(|join| join.jpath().outerjoinpath())
        && outer.parent().is_some_and(|rel| relids.is_subset(rel.relids()))
    {
        runs = runs.min(outer.rows());
        path = outer;
    }
    runs
}

/// Whether `expr` reads the union in another way than by its column, which goes to `member`.
fn reads_other_columns<'p>(expr: Expr<'p>, union: u32, member: &mut Option<Expr<'p>>) -> Result<bool, SiftError> {
    if let Some(var) = expr.cast::<Var>() {
        if var.varno() as u32 != union {
            return Ok(false);
        }
        member.get_or_insert(expr);
        return Ok(var.varattno() != 1 || var.varlevelsup() != 0 || !var.varnullingrels().is_empty());
    }
    if let Some(holder) = expr.cast::<PlaceHolderVar>() {
        return Ok(holder.phrels().contains(union));
    }
    tree::any_child(expr, |part| reads_other_columns(part, union, member))
}

/// Whether a clause or an equivalence class says that `key` equals the column `column` of `rti` in these rows.
fn equals_column<'p>(
    root: PgRef<'p, PlannerInfo>,
    [rows, rel]: [Rel<'p>; 2],
    key: Expr<'p>,
    column: i16,
) -> Result<bool, SiftError> {
    let rti = rel.relid();
    if is_column(key, rti, column) {
        return Ok(true);
    }
    for clause in rel.joininfo().of::<RestrictInfo>().filter(|clause| clause.required_relids().is_subset(rows.relids()))
    {
        let Some([left, right]) = integer_equality(clause)? else {
            continue;
        };
        let other = if is_column(left, rti, column) { right } else { left };
        if (other != left || is_column(right, rti, column)) && same_var(other, key)? {
            return Ok(true);
        }
    }
    for class in root.eq_classes().of::<EquivalenceClass>() {
        if class.ec_broken() || class.ec_has_volatile() || !class.ec_relids().contains(rti) {
            continue;
        }
        let members =
            || class.ec_members().of::<EquivalenceMember>().filter_map(|member| Some(member.em_expr()?.node()));
        if !members().any(|member| is_column(member, rti, column)) {
            continue;
        }
        for member in members() {
            if same_var(member, key)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The key of the second path of the scope that a filter of the query fixes for all rows.
fn fixed_via_key<'p>(
    plan: Planning<'p>,
    rows: Rel<'p>,
    key: Expr<'p>,
    scope: &UnionProbeMemoEntry,
) -> Result<Option<i64>, SiftError> {
    let root = plan.root();
    let is_via = |&rti: &u32| root.rte(rti).is_some_and(|entry| entry.relid() == scope.via_rel);
    let candidates = rows.relids().iter().filter(is_via).filter_map(|rti| root.rel(rti)).collect::<Vec<_>>();
    if scope.via_rel == 0 || candidates.is_empty() {
        return Ok(None);
    }
    let index = union_open_scope_ix(scope.scope_ix)?;
    if index.is_null() {
        return Ok(None);
    }
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    let count = summary::scope_legs(index, scope.scope_ord as u64, legs.as_mut_ptr().cast())?;
    cat::index_close(index, PG_LOCK_ACCESS_SHARE)?;
    let via = legs[1];
    if count != 2 || via.via_rel != scope.via_rel {
        return Ok(None);
    }
    for rel in candidates {
        let rti = rel.relid();
        let nullable = root.join_info_list().of::<SpecialJoinInfo>().any(|join| {
            let sides = [join.min_lefthand(), join.syn_lefthand(), join.min_righthand(), join.syn_righthand()];
            join.jointype() != JoinType::JOIN_SEMI && sides.iter().any(|side| side.contains(rti))
        });
        if nullable || !equals_column(root, [rows, rel], key, via.via_member)? {
            continue;
        }
        let filters = rel.baserestrictinfo().of::<RestrictInfo>().filter_map(|filter| Some(filter.clause()?.node()));
        let filters = filters.collect::<Vec<_>>();
        let mut via_key = None;
        for &filter in &filters {
            let mut value = 0;
            if via_key.is_none() && key_clause(address(filter), rti as i32, via.via_join, &mut value)? {
                // SAFETY: the clause gave a part of itself.
                let value = unsafe { plan.given(crate::pg::node_ptr(value).cast::<Node>()) };
                via_key = exprs::integer(value.filter(|value| value.cast::<Const>().is_some()));
            }
        }
        if via_key.is_none() {
            continue;
        }
        let filters = filters.into_iter().map(Some).collect::<Vec<_>>();
        let filters = PgListBuf::<PgRef<'_, Node>>::list_in(plan.memory(), &filters)?;
        if via.via_pred.is_null() || pred_implied(via.via_pred.cast(), filters.as_ptr() as usize as u64, rti as i32)? {
            return Ok(via_key);
        }
    }
    Ok(None)
}

/// What the hook knows of the join.
struct Join<'p> {
    rel: Rel<'p>,
    outer: Rel<'p>,
    inner: Rel<'p>,
    kind: c_int,
    clauses: PgListRef<'p, Node>,
    special: Option<PgRef<'p, SpecialJoinInfo>>,
}

fn add_probe_path(plan: Planning<'_>, join: &Join<'_>) -> Result<(), SiftError> {
    let (root, settings) = (plan.root(), guc_snapshot()?.0);
    let (enabled, since_19, unique_outer) = (settings & 2 != 0, settings & 256 != 0, (settings >> 16 & 0xFF) as c_int);
    let selects = root.parse().is_some_and(|query| query.command_type() == CmdType::CMD_SELECT);
    if !enabled || !selects || !root.row_marks().is_empty() {
        return Ok(());
    }
    let kind = match join.kind {
        kind if kind == JoinType::JOIN_INNER.0 as c_int => JT_INNER,
        kind if kind == JoinType::JOIN_SEMI.0 as c_int => JT_SEMI,
        kind if kind == unique_outer => JT_UNIQUE_OUTER,
        kind if kind == unique_outer + 1 => JT_UNIQUE_INNER,
        _ => return Ok(()),
    };
    let unions = [join.outer, join.inner].map(|rel| union_query(rel).is_some());
    let turn = orient_union_semi_join(kind, unions[0], unions[1], join.special.is_some(), since_19);
    if !turn.ok {
        return Ok(());
    }
    let (rows, union) = if turn.swap_sides { (join.inner, join.outer) } else { (join.outer, join.inner) };
    let Some((query, Some(operation))) = union_query(union) else {
        return Ok(());
    };
    let (Some(mut input), Some(union_path)) = (rows.cheapest_total_path(), union.cheapest_total_path()) else {
        return Ok(());
    };
    let clause = join.clauses.get(0).filter(|_| join.clauses.len() == 1).and_then(|clause| clause.cast());
    let distinct = operation.op() == SetOperation::SETOP_UNION && !operation.all() && query.target_list().len() == 1;
    let (Some(clause), true, true) = (clause, distinct, input.param_info().is_none()) else {
        return Ok(());
    };
    let Some((key, key_relids)) = probed_key(clause, rows, union)? else {
        return Ok(());
    };
    let mut member = None;
    for expr in join.rel.reltarget().into_iter().flat_map(|target| target.exprs().iter().flatten()) {
        if reads_other_columns(expr, union.relid(), &mut member)? {
            return Ok(());
        }
    }
    if turn.need_unique_outer {
        let unique = cat::unique_path(
            root.as_ptr().cast(),
            rows.as_ptr().cast(),
            input.as_ptr().cast(),
            join.special.as_ptr().cast(),
        )?;
        // SAFETY: the planner made this path for the relation.
        let Some(unique) = (unsafe { plan.given(unique.cast::<Path>()) }) else {
            return Ok(());
        };
        input = unique;
    }
    let runs = key_runs(input, key, key_relids);
    let (operator_cost, _, index_cost, page_cost, ..) = cost_snapshot()?;
    let (members, union_cost) = (union_path.rows(), union_path.total_cost());
    let Some(cost) =
        check_union_probe_cost(input.rows(), runs, members, union_cost, page_cost, index_cost, operator_cost)
    else {
        return Ok(());
    };
    let Some(scope) = find_union_scope(query.as_ptr().cast())? else {
        return Ok(());
    };
    let reads_via = is_base(rows, RTEKind::RTE_RELATION)
        && scope.via_rel != 0
        && root.rte(rows.relid()).is_some_and(|entry| entry.relid() == scope.via_rel);
    let estimate = estimate_union_probe_rows(input.rows(), members, join.rel.rows(), reads_via);
    if estimate > join.rel.rows() {
        planner::set_rows(join.rel, estimate);
        // The paths that this join already has must not promise fewer rows to the joins above it.
        let paths = join.rel.pathlist().iter().flatten();
        // SAFETY: every node of the list begins with a `Path`.
        for path in paths.filter_map(|path| unsafe { plan.given(path.as_ptr().cast::<Path>()) }) {
            if path.param_info().is_none() && path.rows() < estimate {
                planner::set_path_rows(path, estimate);
            }
        }
    }
    let probe = UnionProbePlan {
        scope_ix: scope.scope_ix,
        scope_ord: scope.scope_ord,
        target_key: scope.target_key,
        probe_rows: runs,
        member_rows: members,
        via_key: fixed_via_key(plan, rows, key, &scope)?,
    };
    let words = PgListBuf::<c_int>::list_in(plan.memory(), &probe.to_words())?;
    let mut private = PgListBuf::<PgRef<'_, Node>>::new_in(plan.memory());
    // SAFETY: the list was just made, and is not empty.
    private.push(unsafe { plan.given(words.as_ptr().cast::<Node>()) })?;
    private.push(Some(key))?;
    if member.is_some() {
        private.push(member)?;
    }
    let inputs = PgListBuf::<PgRef<'_, Node>>::list_in(plan.memory(), &[Some(input.node())])?;
    let path = cat::custom_path(
        join.rel.as_ptr().cast(),
        input.startup_cost().to_bits(),
        (input.total_cost() + cost).to_bits(),
        estimate.to_bits(),
        ptr::null_mut(),
        private.into_list().as_ptr().cast(),
        inputs.as_ptr() as usize as u64,
        PATH.as_ptr().cast_mut().cast(),
    )?;
    cat::add_path(join.rel.as_ptr().cast(), path)
}

/// # Safety
/// The planner calls this for a join, with the objects of the join.
pub unsafe extern "C" fn sift_agg_union_semi_probe_paths(
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    outer: *mut HostRelOptInfo,
    inner: *mut HostRelOptInfo,
    kind: c_int,
    extra: *mut c_void,
) {
    // SAFETY: the planner gave the objects of the join, which live until the hook returns.
    unsafe {
        scope_pg_call((), || {
            planning(root.cast(), |plan| {
                let extra = &*extra.cast::<JoinPathExtraData>();
                let [Some(rel), Some(outer), Some(inner)] = [rel, outer, inner].map(|rel| plan.given(rel.cast()))
                else {
                    return Ok(());
                };
                let (clauses, special) = (PgListRef::from_raw(extra.restrictlist), plan.given(extra.sjinfo));
                add_probe_path(plan, &Join { rel, outer, inner, kind, clauses, special })
            })
        });
    }
}
