//! Puts the groups found in a scope into the groups of the outer aggregate.
use super::collect::CollectStage;
use super::groups::{CellGroups, CellValue};
use super::spine::Spine;
use crate::f2::scope::common::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_NULL, check_interrupts_rs};
use crate::f2::scope::exec::cube::scope_text;
use crate::f2::scope::exec::run::pg::{PV_TWO_EMIT, PV_TWO_TARGET, f2s_pg_phase_visit};
use crate::scope::store::structs::ScopeHandle;
use sift_abi::acc::Acc;
use sift_abi::pg::USECS_PER_DAY;
use sift_f2_agg::two_scope::{TwoScopeAccPlanC, TwoScopeCollectedGroup, build_one_group_acc};
use sift_f2_cube::shape::scope_month_first;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::views::StarDimView;

/// Where the value of a column comes from in a group.
pub(super) enum Source<'p> {
    Const(CellValue<'p>),
    /// A payload column of the period.
    Period(usize),
    /// The first day of the month.
    Month,
    Dim {
        dim: usize,
        text: bool,
    },
}

/// A key of the outer aggregate.
pub(super) enum OuterKey<'p> {
    /// An expression over the outer row, by its place in [`Spine`].
    Row(usize),
    Group(Source<'p>),
}

/// A column of the inner row that the join reads.
pub(super) struct AskedKey<'p> {
    pub(super) attno: i32,
    pub(super) typid: u32,
    pub(super) source: Source<'p>,
}

pub(super) struct Emitter<'p> {
    pub(super) scope: &'p ScopeHandle,
    pub(super) periods: Option<StarDimView<'p>>,
    pub(super) keys: Vec<OuterKey<'p>>,
    pub(super) calls: Vec<TwoScopeAccPlanC>,
    /// The calls that count the members of a group.
    pub(super) member_calls: Vec<usize>,
    pub(super) join: Vec<AskedKey<'p>>,
    pub(super) spine: Option<Spine<'p>>,
    pub(super) groups: CellGroups<'p>,
}

impl Emitter<'_> {
    pub(super) fn emit(mut self, stage: CollectStage<'_>) -> Result<(), SiftError> {
        f2s_pg_phase_visit(PV_TWO_EMIT);
        let mut states = vec![Acc::default(); self.calls.len()];
        stage.drain(|group, members| {
            check_interrupts_rs()?;
            states.iter_mut().zip(&self.calls).for_each(|(state, call)| *state = build_one_group_acc(*call, group));
            self.emit_group(group, &states, members)
        })
    }
    fn emit_group(&mut self, group: &TwoScopeCollectedGroup, states: &[Acc], members: &[i64]) -> Result<(), SiftError> {
        let Self { scope, periods, keys, member_calls, join, spine, groups, .. } = self;
        let value = |source| value_in(source, scope, periods.as_ref(), group);
        let held = keys.iter().map(|key| match key {
            OuterKey::Row(_) => Ok(CellValue::Null),
            OuterKey::Group(source) => value(source),
        });
        let mut held = held.collect::<Result<Vec<_>, _>>()?;
        let Some(spine) = spine else {
            return add(groups, &held, states, member_calls, members);
        };
        spine.ask(join.iter().map(|key| Ok((key.attno, key.typid, value(&key.source)?))))?;
        while spine.next()? {
            let row = keys.iter().zip(&mut held).map(|(key, held)| match key {
                OuterKey::Row(i) => spine.key(*i),
                OuterKey::Group(_) => Ok(held.by_ref()),
            });
            let row = row.collect::<Result<Vec<_>, _>>()?;
            add(groups, &row, states, member_calls, members)?;
        }
        Ok(())
    }
}

/// A group comes first with its sums and no members, then with members alone.
fn add(
    groups: &mut CellGroups<'_>,
    keys: &[CellValue<'_>],
    states: &[Acc],
    member_calls: &[usize],
    members: &[i64],
) -> Result<(), SiftError> {
    f2s_pg_phase_visit(PV_TWO_TARGET);
    if members.is_empty() {
        return groups.add(keys, states);
    }
    member_calls.iter().try_for_each(|call| groups.add_members(keys, *call, members))
}

fn value_in<'v>(
    source: &'v Source<'_>,
    scope: &ScopeHandle,
    periods: Option<&StarDimView<'v>>,
    group: &TwoScopeCollectedGroup,
) -> Result<CellValue<'v>, SiftError> {
    Ok(match *source {
        Source::Const(ref value) => value.by_ref(),
        Source::Month => CellValue::Bits(scope_month_first(group.month_bucket) / USECS_PER_DAY),
        Source::Period(column) => match periods {
            None => return Err(SiftError::invariant("a period key without periods")),
            Some(periods) if periods.pay_null(column, group.period_row) => CellValue::Null,
            Some(periods) if periods.pay_is_text(column) => {
                CellValue::Text(periods.pay_text(column, group.period_row).into())
            }
            Some(periods) => CellValue::Bits(periods.pay_bits(column, group.period_row) as i64),
        },
        Source::Dim { dim, text: true } => match group.dim_keys[dim] {
            SIFT_SCOPE_DIM_DICT_NULL => CellValue::Null,
            code => scope_text(scope, code as u32)?.map_or(CellValue::Null, |text| CellValue::Text(text.into())),
        },
        Source::Dim { dim, text: false } => match group.dim_keys[dim] {
            SIFT_SCOPE_DIM_NULL => CellValue::Null,
            key => CellValue::Bits(key),
        },
    })
}
