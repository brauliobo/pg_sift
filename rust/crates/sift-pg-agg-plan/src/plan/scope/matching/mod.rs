use sift_abi::PgNode;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::planner;
use sift_pg_base::pg::{borrow::PgRef, exprs};
use sift_pg_sys::pg as sys;
pub(super) type Query<'p> = PgRef<'p, sys::Query>;
type Expr<'p> = PgRef<'p, sys::Node>;

#[cfg(feature = "host-pg")]
pub mod arms;
#[cfg(feature = "host-pg")]
pub mod pairs;
use crate::guard;
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan};
use crate::plan::join::pg::u64_p;
use crate::plan::scope::dim_compose::pack_special_joins;
use crate::plan::scope::keys_cube::given_keys::pairs_attno;
use crate::plan::scope::match_driver::match_two_paths;
use crate::plan::scope::periods::cover::reads_rel;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_NO_LOCK, bms_add, bms_copy, bms_count, bms_equal, bms_free, bms_is_empty, bms_is_member, bms_is_subset,
    bms_overlap, bms_singleton, bms_singleton_member, copy_obj, cstr_to_pg, expr_eq, lappend, list_first, list_len,
    list_make1, list_member_oid, rel_at, rte_fetch, strip_relabel, tag, u2p,
};
use core::ffi::c_char;
use core::{mem, ptr};
use sift_host::SiftError;
use sift_scope_plan::join_graph::classify_pairs_sjs;
use sift_scope_plan::match_core::{classify_arm_roles, key_equality_ok, key_operand_ok, plain_select_flags_ok};
#[inline]
pub fn scope_quals(quals: *mut PgNode) -> Result<u64, SiftError> {
    Ok(if quals.is_null() { 0 } else { (nodes::ands_implicit(quals)?) as usize as u64 })
}
fn plain_select(q: Query<'_>, allow_sublinks: bool, allow_distinct: bool) -> bool {
    plain_select_flags_ok(
        q.command_type() == sys::CmdType::CMD_SELECT,
        q.target_list().of::<sys::TargetEntry>().any(|entry| entry.resjunk()),
        q.has_aggs(),
        q.has_window_funcs(),
        q.has_sub_links(),
        allow_sublinks,
        q.has_target_srfs(),
        q.has_row_security(),
        !q.group_clause().is_empty(),
        !q.sort_clause().is_empty(),
        q.limit_count().is_some(),
        q.limit_offset().is_some(),
        !q.cte_list().is_empty(),
        !q.row_marks().is_empty(),
        q.having_qual().is_some(),
        !q.distinct_clause().is_empty(),
        allow_distinct,
        q.set_operations().is_some(),
    )
}

fn is_column(expr: Expr<'_>, rel: i32, att: i16) -> bool {
    exprs::unrelabeled(expr)
        .and_then(PgRef::cast::<sys::Var>)
        .is_some_and(|v| v.varno() as i32 == rel && v.varattno() == att && v.varlevelsup() == 0)
}

fn roles_of(q: Query<'_>, member_rel: i32, member: i16, key_rel: i32, key: i16) -> u8 {
    let targets = q.target_list();
    let role = |i| {
        let Some(entry) = targets.get(i).and_then(PgRef::cast::<sys::TargetEntry>) else {
            return (false, false, false);
        };
        (
            entry.expr().is_some_and(|e| is_column(e, member_rel, member)),
            entry.expr().is_some_and(|e| is_column(e, key_rel, key)),
            entry.resjunk(),
        )
    };
    let (m0, k0, j0) = role(0);
    let (m1, k1, j1) = role(1);
    classify_arm_roles(targets.len(), m0, k0, j0, m1, k1, j1)
}
pub fn key_clause(c: Expr<'_>, varno: i32, attno: i16) -> Result<Option<Expr<'_>>, SiftError> {
    let (array, args, mut operator, collation) = if let Some((OperatorKind::Call, op)) = c.operator() {
        (false, op.args(), op.opno(), op.inputcollid())
    } else if let Some(op) = c.cast::<sys::ScalarArrayOpExpr>().filter(|op| op.use_or()) {
        (true, op.args(), op.opno(), op.inputcollid())
    } else {
        return Ok(None);
    };
    if args.len() != 2 {
        return Ok(None);
    }
    let (Some(mut left), Some(mut right)) =
        (args.get(0).and_then(exprs::unrelabeled), args.get(1).and_then(exprs::unrelabeled))
    else {
        return Ok(None);
    };
    if !array && !is_column(left, varno, attno) && is_column(right, varno, attno) {
        mem::swap(&mut left, &mut right);
        operator = exprs::commutator(operator)?;
    }
    if operator == 0 || !is_column(left, varno, attno) {
        return Ok(None);
    }
    let ty = exprs::type_of(Some(left))?;
    let family = tail::type_operators(u64::from(ty), 0x200)?.0;
    let collatable = nodes::type_collatable(u64::from(ty))? & 1 != 0;
    let deterministic = exprs::is_deterministic(collation)?;
    let strategy = if family != 0 { nodes::operator_strategy(u64::from(operator), family)? as i32 } else { 0 };
    if !key_equality_ok(collatable, collation != 0, deterministic, family != 0, strategy) {
        return Ok(None);
    }
    let ty_right = exprs::type_of(Some(right))?;
    let elem = if array { exprs::element_type(ty_right)? } else { ty_right };
    let stable = nodes::has_vars(right.as_ptr().cast())? == 0
        && !planner::is_volatile(Some(right))?
        && !planner::has_subplans(Some(right))?;
    let constant = right.cast::<sys::Const>();
    Ok(key_operand_ok(ty, elem, constant.is_some(), constant.is_some_and(|c| c.constisnull()), stable).then_some(right))
}

fn not_null(expr: Expr<'_>, rel: i32, att: i16) -> bool {
    expr.cast::<sys::NullTest>().is_some_and(|test| {
        test.nulltesttype() == sys::NullTestType::IS_NOT_NULL
            && !test.argisrow()
            && test.arg().is_some_and(|arg| is_column(arg, rel, att))
    })
}

fn join_clause(c: Expr<'_>, v1: i32, a1: i16, v2: i32, a2: i16) -> Result<bool, SiftError> {
    let Some((OperatorKind::Call, op)) = c.operator() else { return Ok(false) };
    let args = op.args();
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else { return Ok(false) };
    let integer = crate::plan::scope::periods::is_int_type;
    Ok(args.len() == 2
        && integer(exprs::type_of(Some(l))?)
        && integer(exprs::type_of(Some(r))?)
        && nodes::operator_strategy(u64::from(op.opno()), 1976)? == 3
        && ((is_column(l, v1, a1) && is_column(r, v2, a2)) || (is_column(l, v2, a2) && is_column(r, v1, a1))))
}

fn only_relation(c: Expr<'_>, rti: i32) -> Result<bool, SiftError> {
    Ok(planner::varnos(None, c)?.iter().eq([rti as u32]))
}
pub(super) fn range_entry_at(q: Query<'_>, rtindex: i32) -> Option<PgRef<'_, sys::RangeTblEntry>> {
    q.rtable().get(usize::try_from(rtindex).ok()?.checked_sub(1)?)?.cast()
}

fn ordinary_table(entry: PgRef<'_, sys::RangeTblEntry>, expected_rel: u32) -> Result<bool, SiftError> {
    Ok(entry.rtekind() == sys::RTEKind::RTE_RELATION
        && entry.relkind() as u8 == b'r'
        && (expected_rel == 0 || entry.relid() == expected_rel)
        && entry.tablesample().is_none()
        && entry.security_quals().is_empty()
        && !(entry.inh() && tail::has_subclass(u64::from(entry.relid()))? != 0))
}

pub fn plain_rel_rte(q: Query<'_>, rtindex: i32, expected_rel: u32) -> Result<bool, SiftError> {
    let Some(entry) = range_entry_at(q, rtindex) else { return Ok(false) };
    Ok(ordinary_table(entry, expected_rel)? && nodes::relid_has_rls(u64::from(entry.relid()))? == 0)
}
#[derive(Default, Debug)]
struct Cond<'p> {
    clause: Option<Expr<'p>>,
    key: Option<Expr<'p>>,
    rest: Vec<Expr<'p>>,
}

fn split_conditions<'p>(quals: &[Expr<'p>], varno: i32, key: i16, member: i16) -> Result<Option<Cond<'p>>, SiftError> {
    let mut out = Cond::default();
    for &c in quals {
        if let Some(value) = key_clause(c, varno, key)? {
            if out.key.is_some() {
                if exprs::equal(Some(c), out.clause)? {
                    continue;
                }
                return Ok(None);
            }
            out.clause = Some(c);
            out.key = Some(value);
        } else if !not_null(c, varno, member) {
            out.rest.push(c);
        }
    }
    Ok(Some(out))
}

type Predicates<'p> = sift_pg_base::pg::borrow::PgListRef<'p, sys::Node>;

impl CSiftScopeLeg {
    fn predicates(&self) -> Predicates<'_> {
        // SAFETY: scope_legs returns planner expression lists or NIL for the duration of the match.
        unsafe { Predicates::from_raw(self.pred.cast()) }
    }

    pub(super) fn via_predicates(&self) -> Predicates<'_> {
        // SAFETY: this is the list for the second relation of the same leg.
        unsafe { Predicates::from_raw(self.via_pred.cast()) }
    }
}

fn mapped_predicates(pred: Predicates<'_>, varno: i32, nn1: i16, nn2: i16) -> Result<Vec<Expr<'_>>, SiftError> {
    pred.iter()
        .flatten()
        .filter(|&c| !(nn1 != 0 && not_null(c, 1, nn1) || nn2 != 0 && not_null(c, 1, nn2)))
        .map(|c| exprs::copied_to_entry(c, varno as u32))
        .collect()
}

pub fn pred_implied(pred: Predicates<'_>, clauses: &[Expr<'_>], varno: i32) -> Result<bool, SiftError> {
    if pred.is_empty() {
        return Ok(true);
    }
    let mapped = mapped_predicates(pred, varno, 0, 0)?;
    Ok(!clauses.is_empty() && planner::implies(exprs::list_of(clauses)?, exprs::list_of(&mapped)?)?)
}

enum Difference<'p> {
    Extra(Expr<'p>),
    Missing(Vec<Expr<'p>>),
}

fn difference<'p>(
    pred: Predicates<'p>,
    clauses: &[Expr<'p>],
    varno: i32,
    nn1: i16,
    nn2: i16,
) -> Result<Option<Difference<'p>>, SiftError> {
    let mapped = mapped_predicates(pred, varno, nn1, nn2)?;
    let conditions = exprs::list_of(&mapped)?;
    for &clause in clauses {
        if conditions.is_empty() || !planner::implies(conditions, exprs::list_of(&[clause])?)? {
            return Ok(Some(Difference::Extra(clause)));
        }
    }
    if !conditions.is_empty() && (clauses.is_empty() || !planner::implies(exprs::list_of(clauses)?, conditions)?) {
        return Ok(Some(Difference::Missing(mapped)));
    }
    Ok(None)
}

fn arm_text(c: *mut PgNode, varno: i32, rel: u32) -> Result<String, SiftError> {
    let e = copy_obj((c) as usize as u64)?;
    let _ = cat::change_vars(e, varno as u64, 1)?;
    let p = cat::cat_ap_deparse(crate::pg::node_ptr(e), u64::from(rel))?;
    Ok(unsafe { guard::cstr_or_empty(p.cast::<c_char>()) }.to_owned())
}
fn arm_predicate_why(
    pred: Predicates<'_>,
    rest: &[Expr<'_>],
    varno: i32,
    rel: u32,
    nn1: i16,
    nn2: i16,
) -> Result<*const c_char, SiftError> {
    let Some(diff) = difference(pred, rest, varno, nn1, nn2)? else { return Ok(ptr::null()) };
    let rn_ptr = tail::relation_name(u64::from(rel))?;
    let rname = unsafe { guard::cstr_or_empty(rn_ptr.cast::<c_char>()) };
    let msg = match diff {
        Difference::Extra(extra) => {
            let at = arm_text(extra.as_ptr().cast(), varno, rel)?;
            format!("an arm of the union on {rname}: the scope relation has another condition: {at}")
        }
        Difference::Missing(missing) => {
            let ex = exprs::conjunction(&missing)?;
            let at = arm_text(crate::plan::scope::pg_leaf::raw(ex), varno, rel)?;
            format!(
                "an arm of the union on {rname}: the pairs of the scope are the rows of its unique btree that satisfy {at}: the statement does not state it"
            )
        }
    };
    Ok(cstr_to_pg(&msg)?)
}
struct UnionArm<'p> {
    query: Query<'p>,
    tree: Option<arms::JoinTree<'p>>,
    first: Option<i32>,
    second: Option<(i32, i32)>,
}

impl<'p> UnionArm<'p> {
    fn read(query: Query<'p>, legs: &[CSiftScopeLeg; 2]) -> Result<Self, SiftError> {
        let tree = if plain_select(query, false, false) { arms::JoinTree::read(query, false) } else { None };
        let mut arm = Self { query, tree, first: None, second: None };
        if let Some(tree) = &arm.tree {
            match tree.rels.as_slice() {
                &[r] if plain_rel_rte(query, r, legs[0].rel)? => arm.first = Some(r),
                &[a, b] => {
                    for (g, m) in [(a, b), (b, a)] {
                        if plain_rel_rte(query, g, legs[1].rel)? && plain_rel_rte(query, m, legs[1].via_rel)? {
                            arm.second = Some((g, m));
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(arm)
    }
}
use crate::plan::scope::refusals::sift_rs_scope_match_why as why_cstr;
fn first_path<'p>(
    a: Query<'p>,
    r: i32,
    quals: &[Expr<'p>],
    leg: &CSiftScopeLeg,
) -> Result<Result<(u8, Cond<'p>), *const c_char>, SiftError> {
    let role = roles_of(a, r, leg.member, r, leg.key);
    if role == 0 {
        return Ok(Err(why_cstr(0)));
    }
    let Some(c) = split_conditions(quals, r, leg.key, leg.member)? else { return Ok(Err(why_cstr(3))) };
    let why = arm_predicate_why(leg.predicates(), &c.rest, r, leg.rel, leg.member, 0)?;
    Ok(if why.is_null() { Ok((role, c)) } else { Err(why) })
}

fn second_path<'p>(
    b: Query<'p>,
    g: i32,
    m: i32,
    quals: &[Expr<'p>],
    leg: &CSiftScopeLeg,
) -> Result<Result<(u8, Option<Expr<'p>>), *const c_char>, SiftError> {
    let role = roles_of(b, m, leg.via_member, g, leg.key);
    if role == 0 {
        return Ok(Err(why_cstr(0)));
    }
    let (mut on_group, mut on_via, mut joined) = (Vec::new(), Vec::new(), false);
    for &q in quals {
        if join_clause(q, g, leg.member, m, leg.via_join)? {
            joined = true
        } else if not_null(q, g, leg.member) || not_null(q, m, leg.via_join) || not_null(q, m, leg.via_member) {
            continue;
        } else if only_relation(q, m)? {
            on_via.push(q)
        } else if only_relation(q, g)? {
            on_group.push(q)
        } else {
            return Ok(Err(why_cstr(1)));
        }
    }
    if !joined {
        return Ok(Err(why_cstr(1)));
    }
    let Some(c) = split_conditions(&on_group, g, leg.key, 0)? else { return Ok(Err(why_cstr(3))) };
    let why = arm_predicate_why(leg.predicates(), &c.rest, g, leg.rel, leg.member, 0)?;
    if !why.is_null() {
        return Ok(Err(why));
    }
    let why = arm_predicate_why(leg.via_predicates(), &on_via, m, leg.via_rel, leg.via_join, leg.via_member)?;
    Ok(if why.is_null() { Ok((role, c.key)) } else { Err(why) })
}
fn one_path<'p>(a: Query<'p>, c: &Cond<'p>, varno: i32, leg: &CSiftScopeLeg) -> Result<Query<'p>, SiftError> {
    let s = exprs::copy(a.node())?
        .cast::<sys::Query>()
        .ok_or_else(|| SiftError::invariant("copy of a query is a query"))?;
    let mut quals = c.clause.into_iter().chain(c.rest.iter().copied()).collect::<Vec<_>>();
    for pc in leg.predicates().iter().flatten() {
        if not_null(pc, 1, leg.member) {
            quals.push(exprs::copied_to_entry(pc, varno as u32)?)
        }
    }
    let qn = exprs::conjunction(&quals)?;
    tail::set_query_jointree_fields(s.as_ptr().cast(), crate::plan::scope::pg_leaf::raw(qn))?;
    Ok(s)
}

pub(super) fn match_union<'p>(
    query: Query<'p>,
    legs: &[CSiftScopeLeg; 2],
    once: bool,
) -> Result<Result<Query<'p>, *const c_char>, SiftError> {
    use crate::plan::scope::match_driver::match_why_cstr;
    use sift_scope_plan::match_core::{
        WHY_NOT_UNION_TWO, check_union_arms_why, check_union_header_why, decide_union_arms,
    };
    let Some(op) = query.set_operations().and_then(PgRef::cast::<sys::SetOperationStmt>) else {
        return Ok(Err(match_why_cstr(WHY_NOT_UNION_TWO)));
    };
    let left = op.larg().and_then(PgRef::cast::<sys::RangeTblRef>);
    let right = op.rarg().and_then(PgRef::cast::<sys::RangeTblRef>);
    let simple = query.sort_clause().is_empty()
        && query.limit_count().is_none()
        && query.limit_offset().is_none()
        && query.cte_list().is_empty()
        && query.row_marks().is_empty();
    if let Some(why) = check_union_header_why(
        op.op() == sys::SetOperation::SETOP_UNION,
        left.is_some() && right.is_some(),
        simple,
        op.all(),
        once,
    ) {
        return Ok(Err(match_why_cstr(why)));
    }
    let subquery = |rt: Option<PgRef<'_, sys::RangeTblRef>>| range_entry_at(query, rt?.rtindex())?.subquery();
    let (Some(left), Some(right)) = (subquery(left), subquery(right)) else { return Ok(Err(why_cstr(2))) };
    let mut a = UnionArm::read(left, legs)?;
    let mut b = UnionArm::read(right, legs)?;
    let decision = decide_union_arms(
        a.tree.is_some(),
        b.tree.is_some(),
        a.first.is_some(),
        b.first.is_some(),
        a.second.is_some(),
        b.second.is_some(),
    );
    if !decision.ok {
        return Ok(Err(decision.why.map_or(ptr::null(), match_why_cstr)));
    }
    if decision.swapped {
        mem::swap(&mut a, &mut b)
    }
    let (Some(r), Some(tree)) = (a.first, a.tree) else { return Ok(Err(why_cstr(2))) };
    let (ra, cond) = match first_path(a.query, r, &tree.quals, &legs[0])? {
        Ok(value) => value,
        Err(why) => return Ok(Err(why)),
    };
    let (rb, kb) = if decision.nested {
        let Some(key) = arms::nested_arm(b.query, &legs[1])? else { return Ok(Err(why_cstr(2))) };
        (1, Some(key))
    } else {
        let (Some((g, m)), Some(tree)) = (b.second, b.tree) else { return Ok(Err(why_cstr(2))) };
        match second_path(b.query, g, m, &tree.quals, &legs[1])? {
            Ok(value) => value,
            Err(why) => return Ok(Err(why)),
        }
    };
    let same = cond.key.is_some() && kb.is_some() && exprs::equal(cond.key, kb)?;
    if let Some(why) = check_union_arms_why(ra, rb, cond.key.is_some(), kb.is_some(), same) {
        return Ok(Err(match_why_cstr(why)));
    }
    one_path(a.query, &cond, r, &legs[0]).map(Ok)
}
