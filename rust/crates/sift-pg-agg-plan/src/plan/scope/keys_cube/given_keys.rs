//! The keys that the query gives for a scope: the conditions on the pairs relation, and the scan by them.

use crate::plan::abi::scope::ScopePlan;
use crate::plan::consts::SCOPE_TOPK_MAX_KEYS;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{bms_is_member, cstr_to_pg, raw};
use core::ffi::{CStr, c_char};
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::tree::any_child;
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    Const, NodeTag, PathTarget, RelOptInfo, RestrictInfo, ScalarArrayOpExpr, SortGroupClause, TargetEntry, Var,
};

type Expr<'a> = PgRef<'a, Node>;

const NOT_BOUND: &CStr = c"the scope key is not bound by an equality or an IN list of constants or parameters";
const BOUND_TWICE: &CStr = c"the scope key is bound more than once";
const CONDITION_OUTSIDE: &CStr = c"the sub-select over the scope relation has a condition outside it";

/// The first reason stays.
fn refuse(plan: &mut ScopePlan<'_>, why: &CStr) {
    if plan.why.is_null() {
        plan.why = why.as_ptr();
    }
}
fn refuse_condition(plan: &mut ScopePlan<'_>, condition: Expr<'_>, inner: bool) -> Result<(), SiftError> {
    let text = condition_text(plan, condition, inner, true)?;
    refuse_with(plan, &format!("the scope relation has another condition: {text}"))
}
fn refuse_with(plan: &mut ScopePlan<'_>, why: &str) -> Result<(), SiftError> {
    if plan.why.is_null() {
        plan.why = cstr_to_pg(why)?;
    }
    Ok(())
}
fn condition_text(plan: &ScopePlan<'_>, condition: Expr<'_>, inner: bool, prefix: bool) -> Result<String, SiftError> {
    let condition = condition.as_ptr().cast();
    let text = if inner {
        cat::deparse(condition, u64::from(plan.leg.rel), u64::from(prefix))?
    } else {
        cat::deparse_planning(plan.root.as_ptr().cast(), condition, u64::from(prefix))?
    };
    // SAFETY: the text is a new string, or null.
    Ok(unsafe { crate::guard::cstr_or_empty(text.cast::<c_char>()) }.to_owned())
}

/// The column of the pairs table that column `att` of the pairs relation is; 0 for none.
pub fn pairs_col(plan: &ScopePlan<'_>, att: i16) -> i16 {
    if plan.pairs_member_att != 0 {
        return if att == plan.pairs_member_att { plan.leg.member } else { 0 };
    }
    let Some(query) = plan.pairs_query else { return att };
    let at = usize::try_from(att).ok().and_then(|att| att.checked_sub(1));
    let output = at.and_then(|at| query.target_list().get(at)).and_then(PgRef::cast::<TargetEntry>);
    output.and_then(|output| output.expr()?.cast::<Var>()).map_or(0, |column| column.varattno())
}
/// The column of the pairs table that `column` reads; 0 for none.
pub fn pairs_attno(plan: &ScopePlan<'_>, column: PgRef<'_, Var>) -> i16 {
    let known = plan.pairs.is_some_and(|pairs| pairs.relid() == column.varno() as u32) && column.varlevelsup() == 0;
    if known { pairs_col(plan, column.varattno()) } else { 0 }
}
pub fn is_key(plan: &ScopePlan<'_>, expr: Expr<'_>) -> bool {
    expr.cast::<Var>().is_some_and(|column| pairs_attno(plan, column) == plan.leg.key)
}

/// Whether the expression has one value for the whole run of the query.
pub fn is_runtime_stable(expr: Expr<'_>) -> Result<bool, SiftError> {
    let expr = Some(expr);
    Ok(!planner::reads_level(expr, 0)?
        && !planner::is_volatile(expr)?
        && !planner::has_subplans(expr)?
        && !planner::has_aggregates(expr)?)
}

/// A comparison of the scope key with a value, or with each item of an array.
struct KeyTest<'a> {
    sides: [Expr<'a>; 2],
    operator: u32,
    collation: u32,
    array: bool,
}
impl<'a> KeyTest<'a> {
    fn of(clause: Expr<'a>) -> Option<Self> {
        let (args, operator, collation, array) = if let Some((OperatorKind::Call, call)) = clause.operator() {
            (call.args(), call.opno(), call.inputcollid(), false)
        } else {
            let test = clause.cast::<ScalarArrayOpExpr>().filter(|test| test.use_or())?;
            (test.args(), test.opno(), test.inputcollid(), true)
        };
        let [left, right] = [args.get(0), args.get(1)].map(|side| side.and_then(exprs::unrelabeled));
        (args.len() == 2).then_some(Self { sides: [left?, right?], operator, collation, array })
    }

    /// The value that the test gives to the key of the scope.
    fn value(self, plan: &ScopePlan<'_>, inner: bool) -> Result<Option<Expr<'a>>, SiftError> {
        let ([mut left, mut right], mut operator) = (self.sides, self.operator);
        if !self.array && left.tag() != NodeTag::T_Var && right.tag() == NodeTag::T_Var {
            (left, right) = (right, left);
            operator = exprs::commutator(operator)?;
        }
        let key_type = plan.spec.key_type;
        let family = nodes::btree_family(u64::from(key_type))?;
        let is_equality = operator != 0
            && family != 0
            && nodes::operator_strategy(u64::from(operator), family)? == BTEQUAL_STRATEGY_NUMBER as u64;
        let attno = |column| if inner { PgRef::<Var>::varattno(column) } else { pairs_attno(plan, column) };
        let is_key = left.cast::<Var>().is_some_and(|column| attno(column) == plan.leg.key);
        let is_null = right.cast::<Const>().is_some_and(|value| value.constisnull());
        if !is_equality || !is_key || is_null || !exprs::is_deterministic(self.collation)? || !is_runtime_stable(right)?
        {
            return Ok(None);
        }
        let given = exprs::type_of(Some(right))?;
        let given = if self.array { exprs::element_type(given)? } else { given };
        Ok(plan.finds_key(key_type, given)?.then_some(right))
    }
}

/// What the conditions on the pairs relation say.
#[derive(Default)]
struct Conditions<'a> {
    value: Option<Expr<'a>>,
    keys: usize,
    rest: Vec<Expr<'a>>,
    reads_other: bool,
}
impl<'a> Conditions<'a> {
    fn add(&mut self, plan: &ScopePlan<'_>, clause: Expr<'a>, inner: bool) -> Result<(), SiftError> {
        let test = KeyTest::of(clause);
        if let Some(value) = test.map(|test| test.value(plan, inner)).transpose()?.flatten() {
            self.value = Some(value);
            self.keys += 1;
            return Ok(());
        }
        self.rest.push(clause);
        self.reads_other |= planner::vars(clause)?.of::<Var>().any(|column| {
            let attno = if inner { column.varattno() } else { pairs_attno(plan, column) };
            attno != plan.leg.key
        });
        Ok(())
    }
}

/// The rows of the scope are those of a partial index: the conditions have to be its predicate.
fn is_scope_predicate(plan: &mut ScopePlan<'_>, rest: &[Expr<'_>], inner: bool) -> Result<bool, SiftError> {
    let target = if inner { 1 } else { plan.pairs.map_or(0, |pairs| pairs.relid()) };
    // SAFETY: the relation cache keeps the predicate of an open index.
    let predicate: Option<Expr<'_>> = unsafe { PgRef::from_raw(plan.leg.pred.cast()) };
    let predicate = predicate.map(|predicate| exprs::copied_to_entry(predicate, target)).transpose()?;
    let known = predicate.and_then(PgRef::<Node>::list);
    for &condition in rest {
        let implied = known.map_or(Ok(false), |known| planner::implies(known, exprs::list_of(&[condition])?))?;
        if !implied {
            refuse_condition(plan, condition, inner)?;
            return Ok(false);
        }
    }
    let Some(known) = known else { return Ok(true) };
    if !rest.is_empty() && planner::implies(exprs::list_of(rest)?, known)? {
        return Ok(true);
    }
    if let Some(all) = exprs::conjunction(&known.iter().flatten().collect::<Vec<_>>())? {
        let text = condition_text(plan, all, inner, false)?;
        refuse_with(
            plan,
            &format!(
                "the pairs of the scope are the rows of its unique btree that satisfy {text}: the statement does not state it"
            ),
        )?;
    }
    Ok(false)
}

/// Whether a lookup relation has the pairs in it.
fn is_looked_up(plan: &ScopePlan<'_>, pairs: PgRef<'_, RelOptInfo>) -> Result<bool, SiftError> {
    for lookup in plan.lookup_rels() {
        if lookup.rel != raw(Some(pairs))
            && bms_is_member(pairs.relid() as i32, scope_pg::relation_shape(lookup.rel.cast())?.1)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Takes the conditions on the pairs relation: the given keys, and the predicate of the scope.
pub fn key_filter(plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let (mut outside, mut inside) = (Conditions::default(), Conditions::default());
    let clauses = |list: Option<_>| list.into_iter().flat_map(sift_pg_base::pg::borrow::PgListRef::of::<RestrictInfo>);
    for restriction in clauses(plan.pairs.map(|pairs| pairs.baserestrictinfo())) {
        if let Some(clause) = restriction.clause() {
            outside.add(plan, clause, false)?;
        }
    }
    let inner = plan.pairs_query.is_some();
    if let Some(quals) = plan.pairs_query.and_then(|query| query.jointree()).and_then(|from| from.quals()) {
        for clause in exprs::implicit_ands(quals) {
            inside.add(plan, clause, true)?;
        }
    }
    let value = inside.value.or(outside.value);
    if value.is_none() && !plan.spec.by_key && !outside.reads_other && !inside.reads_other {
        refuse(plan, NOT_BOUND);
    }
    if outside.keys + inside.keys > 1 {
        refuse(plan, BOUND_TWICE);
        return Ok(false);
    }
    if let Some(pairs) = plan.pairs.filter(|_| !plan.outer && !plan.route)
        && let Some(join) = clauses(Some(pairs.joininfo())).next().and_then(|join| join.clause())
        && !is_looked_up(plan, pairs)?
    {
        refuse_condition(plan, join, false)?;
        return Ok(false);
    }
    if inner && !outside.rest.is_empty() {
        refuse(plan, CONDITION_OUTSIDE);
        return Ok(false);
    }
    if !is_scope_predicate(plan, if inner { &inside.rest } else { &outside.rest }, inner)? {
        return Ok(false);
    }
    if let Some(value) = value {
        plan.spec.key_array = exprs::is_array(exprs::type_of(Some(value))?)?;
        plan.spec.key_given = true;
        plan.key_expr = Some(value);
    }
    Ok(true)
}
pub fn key_bound(plan: &mut ScopePlan<'_>) -> bool {
    if !plan.spec.key_given {
        refuse(plan, NOT_BOUND);
    }
    plan.spec.key_given
}

/// Whether the expression reads a column of the pairs that a scan by `key` does not give.
fn reads_other_pairs(
    plan: &ScopePlan<'_>,
    key: PgRef<'_, Var>,
    expr: Expr<'_>,
    aggregated: bool,
) -> Result<bool, SiftError> {
    if let Some(column) = expr.cast::<Var>() {
        let is_pairs = plan.pairs.is_some_and(|pairs| pairs.relid() == column.varno() as u32);
        let known = is_pairs && column.varlevelsup() == 0;
        return Ok(known && (aggregated || !exprs::equal(Some(expr), Some(key.node()))?));
    }
    let aggregated =
        aggregated || matches!(expr.tag(), NodeTag::T_Aggref | NodeTag::T_WindowFunc | NodeTag::T_GroupingFunc);
    any_child(expr, |child| reads_other_pairs(plan, key, child, aggregated))
}

/// What a scan of the scope by its given keys groups by.
#[derive(Clone, Copy, Debug)]
pub enum ScanKey<'p> {
    None,
    Column(PgRef<'p, Var>),
}

/// `None` when the scan cannot give what the query reads of the pairs. `having` and `upper` are the other expressions
/// over the groups.
pub fn scan_key<'p>(
    plan: &ScopePlan<'p>,
    out: PgRef<'_, RelOptInfo>,
    having: Option<Expr<'_>>,
    upper: Option<PgRef<'_, PathTarget>>,
) -> Result<Option<ScanKey<'p>>, SiftError> {
    let Some(query) = plan.root.parse() else { return Ok(None) };
    let (mut key, mut others) = (None, Vec::new());
    for clause in plan.root.processed_group_clause().of::<SortGroupClause>() {
        let Some(group) = exprs::sorted_expr(clause, query.target_list())? else { continue };
        match group.cast::<Var>().filter(|_| is_key(plan, group)) {
            Some(column) => key = Some(column),
            None => others.push(group),
        }
    }
    let Some(key) = key else { return Ok(Some(ScanKey::None)) };
    let key_type = plan.spec.key_type;
    let Some(given) = plan.key_expr.filter(|_| plan.spec.key_array && key.vartype() == key_type) else {
        return Ok(None);
    };
    if nodes::type_collatable(u64::from(key_type))? & 2 == 0
        || exprs::type_of(Some(given))? != exprs::array_type(key_type)?
        || given.cast::<Const>().map_or(Ok(0), exprs::distinct_items)? > SCOPE_TOPK_MAX_KEYS
    {
        return Ok(None);
    }
    for group in others {
        if reads_other_pairs(plan, key, group, true)? {
            return Ok(None);
        }
    }
    let targets = [out.reltarget(), upper].into_iter().flatten().flat_map(|target| target.exprs().iter().flatten());
    for expr in targets.chain(having) {
        if reads_other_pairs(plan, key, expr, false)? {
            return Ok(None);
        }
    }
    Ok(Some(ScanKey::Column(key)))
}
