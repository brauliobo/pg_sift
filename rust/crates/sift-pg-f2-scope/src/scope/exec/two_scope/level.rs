//! Answers a two-level aggregate from the summary of a scope.
use super::bind::{Filters, OuterCalls, OuterKeys, ScopeJoins};
use super::collect::{CollectStage, Collector};
use super::emit::Emitter;
use super::groups::CellGroups;
use super::plan::CollectPlan;
use super::query::{AskedKeys, Inner, Query, Refusal, needs, served};
use crate::abi::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM};
use crate::f2::consts::SIFT_AGG_JOINED_DIM;
use crate::f2::scope::exec::cube::OpenKey;
use crate::f2::scope::exec::run::abi::{SIFT_SMETA_DUAL_EXCL, to_f2b_span};
use crate::f2::scope::exec::run::pg::{PV_TWO_LEVEL, child_context, f2s_pg_phase_visit};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::unnest::run::abi::CScanKeyData;
use crate::scope::store::open::{OpenRequest, ScopeSource};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CSiftAggSpec, CSiftStarDim, CSiftTwoExtPlan, SSC_INT};
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, HostSnap};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::DaySpan;
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;
use sift_host::SiftError;
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::two::hash::CTwoHash;
use sift_pg_agg_plan::plan::abi::unnest::SIFT_TWO_EXT_MAGIC;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::mcxt::mcxt_current;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel};
use sift_pg_base::sys::pg::PlanState;

fn open_index(oid: u32) -> Result<Option<OpenRel>, SiftError> {
    Ok(OpenRel::existing(oid, LockMode::ACCESS_SHARE)?)
}

/// Whether the scope that a plan names may answer it, as far as the declaration of the index tells.
fn eligible(inner: &Inner<'_>) -> Result<(), Refusal> {
    let (spec, route) = (inner.spec, inner.route);
    needs(!spec.is_table && spec.relid != 0 && route.summary_oid != 0 && !route.joined)?;
    needs(matches!(inner.planned_keys()?, None | Some(AskedKeys::One(_))))?;
    let joined = |dim| dim == SIFT_AGG_JOINED_DIM;
    let of_element = |src, dim| src == SAGG_SRC_ELEM || (src == SAGG_SRC_DIM && joined(dim));
    needs(!inner.keys().iter().any(|key| of_element(key.src, key.dim)))?;
    let (_, leaf) = inner.value_column().ok_or(Refusal::Unserved)?;
    let index = open_index(spec.relid)?.ok_or(Refusal::Unserved)?;
    let summary = open_index(route.summary_oid)?.ok_or(Refusal::Unserved)?;
    let source = ScopeSource::of(&index, Some(&summary), route.ord)?;
    let layout = source.declared(leaf)?.ok_or(Refusal::Unserved)?;
    needs(ScopeJoins::of(inner, &source, &layout).is_some())
}

/// Puts the groups of the scope into those of the outer aggregate; `is_delta` tells whether changes were added.
fn level(
    query: &Query<'_>,
    group: &mut CSiftAggGroup,
    state: Option<&mut PlanState>,
    hash: Option<&mut CTwoHash>,
    cx: McxtRef<'_>,
    is_delta: &mut bool,
) -> Result<(), Refusal> {
    let route = query.inner.route;
    let summary = match route.summary_oid {
        0 => None,
        oid => Some(open_index(oid)?.ok_or(Refusal::Unserved)?),
    };
    let mut source = query.scope(summary.as_deref())?;
    let layout = source.stored()?.ok_or(Refusal::Unserved)?;
    let joins = ScopeJoins::of(&query.inner, &source, &layout).ok_or(Refusal::Unserved)?.rows(query)?;
    let calls = OuterCalls::bind(query, &source, &layout)?;
    let filters = Filters::bind(query.quals(&layout, cx)?, &source, &layout)?;
    let keys = OuterKeys::bind(query, &source, &layout, joins.periods.as_ref(), cx)?;
    let asked = match query.asked_keys(state)? {
        AskedKeys::None => return Ok(()),
        AskedKeys::One(key) => key,
        AskedKeys::NotInteger | AskedKeys::Many => return Err(Refusal::Unserved),
    };
    let (dims, members) = (filters.dims() | keys.dims(false), !calls.members.is_empty());
    let request = OpenRequest {
        live: true,
        distinct: members,
        complete_maps: false,
        dim_bins: calls.measures.bins,
        measures: calls.requested.to_wire(),
        dim_mask: dims,
        nkeys: 1,
        retried: false,
    };
    let generation = source.generation();
    let scope =
        query.open((summary, generation), filters.excluded.unwrap_or(0), asked, request)?.ok_or(Refusal::Unserved)?;
    let answered = (|| {
        needs(joins.members.map_or(Ok(true), |dim| members_match(dim, &scope, asked))?)?;
        needs(scope.prepare_exclusions(to_f2b_span(ScopeSpanC::ALL))?)?;
        let key = OpenKey::find(&scope, asked)?;
        let plan = CollectPlan {
            dims,
            out_dims: keys.dims(false),
            text_dims: keys.dims(true),
            filters: filters.of_key(&key)?,
            members,
            by_month: keys.has_month(),
            day_unit: layout.time.map(|time| time.unit),
            all_rows: filters.excluded.is_none(),
            measures: calls.measures,
        };
        *is_delta = scope.is_delta();
        let stage = collect(&plan, &scope, key, &filters, joins.periods.as_ref(), cx)?;
        if stage.is_empty() {
            return Ok(());
        }
        let emitter = Emitter {
            scope: &scope,
            periods: joins.periods,
            keys: keys.outer,
            calls: calls.made,
            member_calls: calls.members,
            join: keys.join,
            spine: query.spine(hash, &keys.of_row, cx)?,
            groups: unsafe { CellGroups::new(group, keys.cells) }?,
        };
        Ok(emitter.emit(stage)?)
    })();
    match (answered, scope.close()) {
        (failed @ Err(Refusal::Failed(_)), _) => failed,
        (answered, closed) => closed.map_err(Refusal::from).and(answered),
    }
}

fn collect<'m>(
    plan: &CollectPlan,
    scope: &ScopeHandle,
    key: OpenKey<'_>,
    filters: &Filters<'_>,
    periods: Option<&StarDimView<'_>>,
    cx: McxtRef<'m>,
) -> Result<CollectStage<'m>, Refusal> {
    let needed = CSiftScopeQueryNeeds {
        minmax: plan.measures.minmax,
        distinct: plan.members,
        dim_bins: plan.dims != 0 && plan.measures.bins,
        month: SIFT_SCOPE_NO_MONTH,
        has_need: true,
        need: scope.need(),
        unfiltered_excl: plan.all_rows && (scope.meta().hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
        ..CSiftScopeQueryNeeds::default()
    };
    let budget = crate::host::sift_mem_raw_bytes(0) / 4;
    let months = if plan.by_month { key.months(&needed)?.ok_or(Refusal::Unserved)? } else { Vec::new() };
    let held = months.capacity() * size_of::<i32>();
    #[cfg(feature = "testing")]
    if plan.by_month {
        crate::scope::common::note_memory(c"two_scope_months", budget, held);
    }
    needs(held <= budget)?;
    let mut scratch = child_context(cx, c"sift two scope period")?;
    let mut found = Collector { plan, key, needs: needed, months, stage: CollectStage::new(cx, budget) };
    let mut read = |days: &[DaySpan], row| -> Result<(), Refusal> {
        needs(days.is_empty() || found.period(&mut scratch, days, row)?)
    };
    let Some(periods) = periods else {
        read(&filters.days, 0)?;
        return Ok(found.stage);
    };
    for (r, row) in periods.rng_ord().iter().enumerate() {
        if let Some((lo, hi)) = periods.period(r) {
            read(&filters.days_in(&[DaySpan { lo, hi }])?, *row)?;
        }
    }
    Ok(found.stage)
}

/// Whether the rows of a dimension are exactly the members of `key`.
fn members_match(dim: &CSiftStarDim, scope: &ScopeHandle, key: i64) -> Result<bool, SiftError> {
    let (rows, shape) = (StarDimView::new(dim), &dim.shape);
    let keys = 0..rows.nkeys();
    let plain = shape.null_safe == 0 && shape.date_to_ts_mask == 0 && shape.dim_date_to_ts_mask == 0;
    let same_keys = |row: usize| {
        let has_null = keys.clone().any(|k| rows.nulls(k).get(row).is_some_and(|null| *null != 0));
        has_null || keys.clone().all(|k| rows.cols(k).get(row) == rows.cols(0).get(row))
    };
    if !plain
        || keys.clone().any(|k| shape.kcls[k] != SSC_INT)
        || (keys.len() > 1 && !(0..dim.nrows as usize).all(same_keys))
    {
        return Ok(false);
    }
    let members = scope.key_members(key)?;
    // SAFETY: the scope gives `n` members.
    let held = unsafe { opt_slice(members.member, members.n as usize) };
    Ok(!members.member.is_null() && held.iter().map(|member| *member as i64).eq(rows.exact().iter().copied()))
}

/// # Safety
/// `inner_spec` is null or a planned aggregate.
pub unsafe extern "C" fn sift_agg_two_scope_eligible(inner_spec: *const CSiftAggSpec) -> bool {
    // SAFETY: the caller's promise, and an entry owns no values when an error leaves it.
    unsafe {
        pg_global::result_out(false, |ok| {
            let Some(inner) = inner_spec.as_ref().and_then(|spec| Inner::new(spec)) else { return Ok(()) };
            served(eligible(&inner)).map(|answer| *ok = answer)
        })
    }
}

/// # Safety
/// The arguments are those of one execution of a two-level aggregate.
pub unsafe extern "C" fn sift_agg_two_scope_level(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut CSiftAggGroup,
    ext: *const CSiftTwoExtPlan,
    inner_spec: *const CSiftAggSpec,
    inner_ps: *mut PlanState,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const CScanKeyData,
    nkeys: c_int,
    snap: *mut HostSnap,
    star: *mut c_void,
    spine_hash: *mut CTwoHash,
    arm_desc: *mut c_void,
    delta_mode_out: *mut bool,
) -> bool {
    f2s_pg_phase_visit(PV_TWO_LEVEL);
    // SAFETY: the caller's promise, and an entry owns no values when an error leaves it.
    unsafe {
        *delta_mode_out = false;
        pg_result_out(index, false, |ok| {
            let Some(group) = outer_group.as_mut() else { return Ok(()) };
            if !crate::host::sift_agg_group_takes_cells(group) {
                return Ok(());
            }
            let Some(ext) = ext.as_ref().filter(|e| e.magic == SIFT_TWO_EXT_MAGIC && e.base.inner_elem_dims == 0)
            else {
                return Ok(());
            };
            let Some(inner) = inner_spec.as_ref().and_then(|spec| Inner::new(spec)) else { return Ok(()) };
            let (Some(outer), Some(index), Some(snap)) = (outer_spec.as_ref(), index.as_ref(), snap.as_ref()) else {
                return Ok(());
            };
            let query = Query {
                inner,
                outer,
                ext,
                index,
                snap,
                heap: heap.as_ref(),
                scan_keys: opt_slice(keys, nkeys.max(0) as usize),
                star: star.cast::<sift_pg_agg_plan::plan::star::run::CSiftAggStarRun>().as_ref(),
                has_spine: !spine_hash.is_null(),
                arm: arm_desc.cast::<sift_abi::PgTupleDesc>().as_ref(),
            };
            let cx = child_context(McxtRef::from_raw(mcxt_current()), c"sift two scope")?;
            let answer = cx.mcxt().switch(|| {
                level(&query, group, inner_ps.as_mut(), spine_hash.as_mut(), cx.mcxt(), &mut *delta_mode_out)
            });
            served(answer).map(|answer| *ok = answer)
        })
    }
}
