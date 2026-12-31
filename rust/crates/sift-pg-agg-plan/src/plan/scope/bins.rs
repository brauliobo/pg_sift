//! Filters and groups on the bands of a measure, and the totals per member.
use crate::abi::consts::SCOPE_MAX_BIN_BANDS;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::host::pg as host;
use crate::plan::scope::keys_cube::mm_test;
use crate::plan::scope::lookup_map::map_each::{const_double, match_map_val_extract};
use crate::plan::scope::periods::period_slot;
use crate::plan::scope::pg::nodes::default_operator_strategy;
use crate::plan::scope::pg_leaf::p2u;
use crate::plan::scope::plan_path::{index_col, measure_of};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_sys::pg::{
    BoolExpr, BoolExprType, CaseExpr, CaseWhen, Const, Node, NullTest, NullTestType, SortGroupClause, Var,
};
use sift_scope_plan::map_each::map_bin_cmp_mask;
use sift_scope_plan::spec::SCOPE_COL_KEYS;
use sift_scope_plan::{BinBandFinalizeArgs, bin_band_arm_eff, bin_band_finalize, bin_band_remainder};
use std::collections::BTreeSet;

type Expr<'a> = PgRef<'a, Node>;

/// The bins of a measure that a filter keeps; the values of a map are measure -1.
#[derive(Clone, Copy, Debug)]
pub struct BinFilter {
    pub measure: i32,
    pub bins: i32,
}
/// What a filter tests: a measure of the summary, or the values of its map.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Binned {
    Measure,
    MapValue,
}
/// The bins of the values, and the bin of a missing one.
const VALUE_BINS: i32 = 31;
const NULL_BIN: i32 = 32;

/// The measure that `expr` reads, with the cuts between its bins.
fn binned(plan: &mut ScopePlan<'_>, of: Binned, expr: Option<Expr<'_>>) -> Result<Option<(i32, [f64; 2])>, SiftError> {
    let Some(expr) = expr else { return Ok(None) };
    if of == Binned::MapValue {
        let is_value = plan.map_has_cuts && match_map_val_extract(plan, p2u(expr.as_ptr()))?.is_some();
        return Ok(is_value.then_some((-1, plan.map_cuts)));
    }
    let measure = measure_of(plan, expr.as_ptr().cast())?;
    let has_bins = measure >= 0 && mm_test(&plan.layout.bin_meas.w, measure as u32);
    Ok(has_bins.then(|| (measure, plan.layout.bin_cut[measure as usize])))
}
/// Reads a filter on the bins of one measure.
pub fn bin_filter(plan: &mut ScopePlan<'_>, of: Binned, filter: Expr<'_>) -> Result<Option<BinFilter>, SiftError> {
    if let Some(test) = filter.cast::<NullTest>().filter(|test| !test.argisrow()) {
        let null = if of == Binned::MapValue { 0 } else { NULL_BIN };
        let bins = if test.nulltesttype() == NullTestType::IS_NULL { null } else { VALUE_BINS };
        return Ok(binned(plan, of, test.arg())?.map(|(measure, _)| BinFilter { measure, bins }));
    }
    if let Some((OperatorKind::Call, call)) = filter.operator() {
        let (left, right) = (call.args().get(0), call.args().get(1));
        let swapped = left.is_some_and(|left| left.cast::<Const>().is_some());
        let (value, limit) = if swapped { (right, left) } else { (left, right) };
        let limit = limit.and_then(|limit| const_double(limit.cast::<Const>()?));
        let (Some(limit), 2) = (limit, call.args().len()) else { return Ok(None) };
        let Some((measure, [low, high])) = binned(plan, of, value)? else { return Ok(None) };
        let strategy = default_operator_strategy(u64::from(call.opno()), u64::from(exprs::type_of(value)?))?;
        let bins = map_bin_cmp_mask(limit, low, high, strategy as i32, swapped);
        return Ok(bins.map(|bins| BinFilter { measure, bins }));
    }
    let Some(test) = filter.cast::<BoolExpr>().filter(|test| test.boolop() != BoolExprType::NOT_EXPR) else {
        return Ok(None);
    };
    let is_and = test.boolop() == BoolExprType::AND_EXPR;
    let mut all: Option<BinFilter> = None;
    for arg in test.args().iter().flatten() {
        let Some(BinFilter { measure, bins }) = bin_filter(plan, of, arg)? else { return Ok(None) };
        let known = all.get_or_insert(BinFilter { measure, bins });
        if known.measure != measure {
            return Ok(None);
        }
        known.bins = if is_and { known.bins & bins } else { known.bins | bins };
    }
    Ok(all)
}

#[derive(Default)]
struct Bands<'p> {
    values: Vec<PgRef<'p, Const>>,
    masks: Vec<u8>,
}

impl<'p> Bands<'p> {
    fn add(&mut self, value: PgRef<'p, Const>, bins: u8) -> Result<bool, SiftError> {
        if bins == 0 {
            return Ok(true);
        }
        for (known, mask) in self.values.iter().zip(&mut self.masks) {
            if exprs::same_value(*known, value)? {
                *mask |= bins;
                return Ok(true);
            }
        }
        self.values.push(value);
        self.masks.push(bins);
        Ok(self.masks.len() <= SCOPE_MAX_BIN_BANDS)
    }
}

pub fn compile_bin_qual(plan: &mut ScopePlan<'_>, clause: PgRef<'_, Node>) -> Result<bool, SiftError> {
    if plan.spec.map_each {
        return Ok(false);
    }
    let Some(BinFilter { measure, bins }) = bin_filter(plan, Binned::Measure, clause)? else {
        return Ok(false);
    };
    if plan.bin_qual_meas >= 0 && plan.bin_qual_meas != measure {
        return Ok(false);
    }
    plan.bin_qual_meas = measure;
    plan.bin_qual_mask &= bins;
    Ok(true)
}

/// Reads a group `CASE WHEN measure < cut THEN constant ... END`.
pub fn compile_bin_band<'p>(plan: &mut ScopePlan<'p>, group: PgRef<'p, Node>) -> Result<bool, SiftError> {
    let case = exprs::unrelabeled(group).and_then(|group| group.cast::<CaseExpr>());
    let Some(case) = case.filter(|case| case.arg().is_none() && plan.spec.nbin_bands == 0) else {
        return Ok(false);
    };
    let by_map = plan.spec.map_each;
    let (mut bands, mut seen, mut measure) = (Bands::default(), 0, None);
    for when in case.args().of::<CaseWhen>() {
        let value = when.result().and_then(|value| value.cast::<Const>());
        let (Some(filter), Some(value)) = (when.expr(), value) else {
            return Ok(false);
        };
        let of = if by_map { Binned::MapValue } else { Binned::Measure };
        let found = bin_filter(plan, of, filter)?;
        let Some(found) = found.filter(|found| *measure.get_or_insert(found.measure) == found.measure) else {
            return Ok(false);
        };
        if !bands.add(value, bin_band_arm_eff(found.bins as u8, by_map, &mut seen))? {
            return Ok(false);
        }
    }
    let Some(measure) = measure else {
        return Ok(false);
    };
    let rest = bin_band_remainder(by_map, seen);
    if rest != 0 {
        let value = match case.defresult() {
            Some(value) => value.cast(),
            None => {
                let null = host::null_const(u64::from(case.casetype()), -1, u64::from(case.casecollid()))?;
                // SAFETY: PostgreSQL made this constant in the memory of the planner.
                unsafe { PgRef::from_raw(null.cast()) }
            }
        };
        let Some(value) = value else {
            return Ok(false);
        };
        if !bands.add(value, rest)? {
            return Ok(false);
        }
    }
    let values = bands.values.iter().map(|value| exprs::copy(value.node())).collect::<Result<Vec<_>, _>>()?;
    plan.spec.bin_band_vals = exprs::list_of(&values)?.as_ptr().cast();
    plan.spec.bin_band_masks[..bands.masks.len()].copy_from_slice(&bands.masks);
    plan.spec.nbin_bands = bands.masks.len() as i32;
    plan.spec.bin_band_meas = measure;
    plan.bin_band_expr = group.as_ptr().cast();
    Ok(true)
}

pub fn finalize_bins(plan: &mut ScopePlan<'_>) -> bool {
    let spec = &mut plan.spec;
    let has_keys_col = spec.cols().contains(&SCOPE_COL_KEYS);
    let kinds: Vec<u32> = spec.aggs().iter().map(|agg| agg.kind).collect();
    let filters: Vec<i32> = spec.aggs().iter().map(|agg| agg.fclause).collect();
    let columns: Vec<i32> = spec.aggs().iter().map(|agg| agg.arg.attno).collect();
    bin_band_finalize(BinBandFinalizeArgs {
        nbin_bands: spec.nbin_bands as usize,
        bin_qual_meas: plan.bin_qual_meas,
        bin_band_meas: spec.bin_band_meas,
        bin_qual_mask: plan.bin_qual_mask as u8,
        map_each: spec.map_each,
        has_dim_usage: spec.has_dim_usage,
        nlookups: spec.nlookups,
        has_distinct_agg: plan.has_distinct_agg,
        has_keys_col,
        map_agg_mask: spec.map_agg_mask,
        agg_kinds: &kinds,
        agg_fclauses: &filters,
        agg_attnos: &columns,
        band_masks: &mut spec.bin_band_masks,
    })
}

/// Reads the two grouping sets `(member, periods)` and `(periods)` of a scope by member.
pub fn compile_member_rollup(plan: &mut ScopePlan<'_>, targets: PgListRef<'_, Node>) -> Result<bool, SiftError> {
    let spec = &plan.spec;
    let by_member_only = spec.by_member
        && !(spec.by_key || spec.by_month || spec.map_each || spec.grouped_const)
        && spec.ngroup_dims == 0
        && spec.nkey_rel_groups == 0
        && spec.nlookups == 0
        && plan.leaf.is_none();
    let Some(query) = plan.root.parse().filter(|query| by_member_only && query.grouping_sets().len() == 2) else {
        return Ok(false);
    };
    let (mut member, mut periods) = (None, BTreeSet::new());
    for clause in plan.root.processed_group_clause().of::<SortGroupClause>() {
        let reference = clause.tle_sort_group_ref() as i32;
        let Some(expr) = exprs::sorted_expr(clause, targets)? else {
            return Ok(false);
        };
        let column = exprs::unrelabeled(expr).and_then(|expr| expr.cast::<Var>());
        if let Some(column) = column
            && index_col(plan, column.as_ptr().cast())? == plan.layout.member_col
        {
            member = Some(reference);
        } else if period_slot(plan, expr.as_ptr().cast())?.is_some_and(|slot| slot != 0) {
            periods.insert(reference);
        } else {
            return Ok(false);
        }
    }
    let Some(member) = member else {
        return Ok(false);
    };
    let mut with_member = periods.clone();
    with_member.insert(member);
    let sets =
        query.grouping_sets().iter().map(|set| set?.cells::<i32>().map(|refs| refs.iter().collect::<BTreeSet<i32>>()));
    let sets: Vec<_> = sets.map(Option::unwrap_or_default).collect();
    plan.spec.member_rollup = sets.contains(&periods) && sets.contains(&with_member);
    Ok(plan.spec.member_rollup)
}
