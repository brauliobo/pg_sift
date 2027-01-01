//! The aggregates that count keys, distinct values and the rows of a condition.

use super::given_keys::is_key;
use super::list_cube::aggregate_of;
use crate::plan::abi::scope::{ScopePlan, plain_agg_col};
use crate::plan::consts::OID_INT8;
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::pg::cat::tail::aggregate_kind;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::plan_path::{index_col, measure_of};
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_SUM};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::exprs;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{Aggref, CaseExpr, CaseWhen, Const, NullTest, NullTestType, TargetEntry, Var};
use sift_scope_plan::spec::{FCLAUSE_DIST_DIM, FCLAUSE_DIST_NOTNULL, SCOPE_COL_KEYS};

type Expr<'a> = PgRef<'a, Node>;

/// `CASE WHEN test THEN result [ELSE otherwise] END`: the test, the result and the other value.
fn single_case(expr: Expr<'_>) -> Option<(Expr<'_>, Expr<'_>, Option<Expr<'_>>)> {
    let case = expr.cast::<CaseExpr>().filter(|case| case.arg().is_none() && case.args().len() == 1)?;
    let when = case.args().get(0)?.cast::<CaseWhen>()?;
    Some((when.expr()?, when.result()?, case.defresult()))
}
/// Whether the expression is absent or a NULL constant.
fn is_null(expr: Option<Expr<'_>>) -> bool {
    expr.is_none_or(|expr| expr.cast::<Const>().is_some_and(|value| value.constisnull()))
}

/// Whether the aggregate is `count(DISTINCT key)` over the key of the scope.
pub fn is_key_count(plan: &ScopePlan<'_>, call: PgRef<'_, Aggref>) -> Result<bool, SiftError> {
    let argument = call.args().get(0).and_then(PgRef::cast::<TargetEntry>).and_then(|entry| entry.expr());
    if call.args().len() != 1 || !argument.is_some_and(|argument| is_key(plan, argument)) {
        return Ok(false);
    }
    let (is_known, kind) = aggregate_kind(crate::pg::opt_abi(Some(call)))?;
    Ok(is_known != 0 && kind as u32 == SAGG_COUNT_DISTINCT && exprs::is_deterministic(call.inputcollid())?)
}

/// `count(DISTINCT column)` over the members or a dimension of the summary, also with a test that a measure is present.
pub fn distinct_count(plan: &mut ScopePlan<'_>, call: PgRef<'_, Aggref>) -> Result<Option<CSiftAggCall>, SiftError> {
    let argument = aggregate_of(call)?.filter(|(kind, _)| *kind == SAGG_COUNT_DISTINCT);
    let Some(mut argument) = argument.and_then(|(_, argument)| exprs::unrelabeled(argument?)) else { return Ok(None) };
    let mut test = call.aggfilter();
    if test.is_none() && argument.cast::<CaseExpr>().is_some() {
        let Some((when, result, _)) = single_case(argument).filter(|(_, _, other)| is_null(*other)) else {
            return Ok(None);
        };
        let Some(result) = exprs::unrelabeled(result) else { return Ok(None) };
        (test, argument) = (Some(when), result);
    }
    let test = test.and_then(exprs::unrelabeled);
    let Some(column) = argument.cast::<Var>() else { return Ok(None) };
    let col = index_col(plan, argument.as_ptr().cast())?;
    if col <= 0 || !exprs::is_deterministic(call.inputcollid())? {
        return Ok(None);
    }
    let (slot, fclause) = if col != plan.layout.member_col {
        if test.is_some() || plan.spec.map_each || plan.leaf.is_some() {
            return Ok(None);
        }
        (scalar_dim(plan, argument.as_ptr().cast(), &mut 0)?, FCLAUSE_DIST_DIM)
    } else if !plan.layout.has_dsets {
        return Ok(None);
    } else if let Some(test) = test {
        let present = test
            .cast::<NullTest>()
            .filter(|test| test.nulltesttype() == NullTestType::IS_NOT_NULL && !test.argisrow())
            .and_then(|test| exprs::unrelabeled(test.arg()?));
        let Some(present) = present else { return Ok(None) };
        (measure_of(plan, present.as_ptr().cast())?, FCLAUSE_DIST_NOTNULL)
    } else {
        (0, 0)
    };
    let arg = plain_agg_col(slot, column.vartype(), 0);
    let (kind, restype) = (SAGG_COUNT_DISTINCT, call.aggtype());
    let count = CSiftAggCall { kind, arg, restype, fclause, ..CSiftAggCall::new_zeroed() };
    Ok((slot >= 0).then_some(count))
}

/// The test of `count(CASE WHEN test THEN 1 END)` or `sum(CASE WHEN test THEN 1 ELSE 0 END)`.
pub fn case_count(call: PgRef<'_, Aggref>, kind: u32) -> Option<PgRef<'_, Node>> {
    let is_sum = kind == SAGG_SUM && call.aggtype() == OID_INT8;
    if call.aggfilter().is_some() || call.args().len() != 1 || !(kind == SAGG_COUNT || is_sum) {
        return None;
    }
    let argument = call.args().get(0)?.cast::<TargetEntry>()?.expr()?;
    let (test, result, other) = single_case(exprs::unrelabeled(argument)?)?;
    let counts = if is_sum {
        exprs::integer(Some(result)) == Some(1) && exprs::integer(other) == Some(0)
    } else {
        is_null(other) && result.cast::<Const>().is_some_and(|value| !value.constisnull())
    };
    counts.then_some(test)
}

/// Whether the counts of the plan stay exact over `nparts` summaries.
pub fn key_count_ok(plan: &ScopePlan<'_>, nparts: i32) -> Result<bool, SiftError> {
    let (spec, is_single) = (&plan.spec, nparts == 1);
    for (at, call) in spec.aggs().iter().enumerate().filter(|(_, call)| call.kind == SAGG_COUNT_DISTINCT) {
        let is_keymap = nodes::keymap_type(u64::from(call.arg.typid))? != 0;
        let is_mapped = spec.map_each
            && is_single
            && plan.layout.has_entity_month
            && !is_keymap
            && at < 32
            && spec.map_agg_mask >> at & 1 != 0
            && call.fclause == FCLAUSE_DIST_NOTNULL;
        if (spec.has_dim_usage && !is_mapped) || (nparts > 1 && is_keymap) {
            return Ok(false);
        }
    }
    let has_one_key = if spec.key_given { !spec.key_array } else { spec.key_rel };
    let counts_keys = spec.cols().contains(&SCOPE_COL_KEYS);
    Ok(!counts_keys || (!spec.has_dim_usage && (is_single || spec.by_key || has_one_key)))
}
