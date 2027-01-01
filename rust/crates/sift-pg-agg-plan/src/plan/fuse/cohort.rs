use crate::plan::group::driver::lifecycle::{group_finish_run, group_new_run};
use crate::plan::node::ca::{self, RetainOp};
use crate::plan::node::{SSO_SCAN, direct, pg_gucs, pg_mcxt_create, slot_descriptor, snapshot};
use core::ptr;
use sift_abi::PgExecutorState;
use sift_abi::handles::{SiftAggFuseCohort, SiftAggState};
use sift_host::SiftError;
use sift_pg_agg_abi::CSiftAggScanArm;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::build::PgSetBuf;

pub(crate) fn cohort_owner<'a>(cohort: &'a SiftAggFuseCohort, idx: i32) -> Result<&'a SiftAggState, SiftError> {
    let raw = direct::cohort_arm_owner(unsafe { PgRef::from_raw(cohort.as_ptr().cast()) }, idx).cast::<SiftAggState>();
    // SAFETY: each arm owner in a live cohort is a live `SiftAggState`.
    unsafe { raw.as_ref() }.ok_or_else(|| SiftError::invariant("missing cohort arm owner"))
}

fn cohort_keep(st: &SiftAggState, cohort: &SiftAggFuseCohort, flags: &[bool], invert: bool) -> Result<bool, SiftError> {
    let mut keep = PgSetBuf::new_in(ca::keys(st)?.query_context);
    for (i, &f) in flags.iter().enumerate() {
        if f != invert {
            keep.insert(i as u32)?;
        }
    }
    let set = keep.into_set();
    let fk = ca::retain(RetainOp::Cohort(st, cohort, set))?;
    unsafe { sift_pg_base::pg::externs::bms_free(set.as_ptr().cast()) };
    Ok(fk)
}

fn star_abort_owner(owner: &SiftAggState) -> Result<(), SiftError> {
    ca::bind_star(false, owner, None)?;
    direct::star_close(owner.as_ptr().cast())
}

pub fn fused_cohort_info(st: &SiftAggState, cohort: &SiftAggFuseCohort) -> Result<(i32, u64, bool), SiftError> {
    let ca = snapshot::cohort_state(st, cohort)?;
    Ok((ca.arms, pg_gucs()?.value0, ca.unnest))
}

pub fn fused_arm_info(cohort: &SiftAggFuseCohort, idx: i32) -> Result<(Option<&CSiftAggSpec>, bool, bool), SiftError> {
    let os = ca::execution(cohort_owner(cohort, idx)?)?;
    Ok((os.spec.map(|s| unsafe { &*s.as_ptr() }), os.detached, os.star.is_some()))
}

pub fn fused_try_arm<'a>(
    st: &SiftAggState,
    cohort: &'a SiftAggFuseCohort,
    estate: &PgExecutorState,
    lead_kept: Option<&'a SiftAggState>,
    idx: i32,
) -> Result<(bool, Option<&'a SiftAggState>), SiftError> {
    let owner = cohort_owner(cohort, idx)?;
    ca::enter_source(false, owner, Some(estate))?;
    let os = ca::execution(owner)?;
    let mut star_ok = true;
    if os.star.is_some() {
        if ca::star_open(owner, 0)? == SSO_SCAN && snapshot::star_budget_one_pass(owner, os.budget)? {
            ca::bind_star(true, owner, Some(estate))?;
        } else {
            star_abort_owner(owner)?;
            star_ok = false;
        }
    }
    let same_parts = if star_ok { direct::fuse_same_parts(st.as_ptr().cast(), owner.as_ptr().cast())? } else { false };
    let routers_ok = if same_parts && let Some(lead) = lead_kept {
        direct::scope_routers_equal(owner.as_ptr().cast(), lead.as_ptr().cast())?
    } else {
        same_parts
    };
    if routers_ok {
        return Ok((true, Some(lead_kept.unwrap_or(owner))));
    }
    if os.star.is_some() && star_ok {
        star_abort_owner(owner)?;
    }
    Ok((false, lead_kept))
}

pub fn fused_apply_keep(st: &SiftAggState, cohort: &SiftAggFuseCohort, flags: &[bool]) -> Result<bool, SiftError> {
    cohort_keep(st, cohort, flags, false)
}

pub fn fused_run_alone(owner: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    let m = ca::keys(owner)?;
    let gcx = if ca::skipped(owner)?.context.is_none() {
        pg_mcxt_create(0, Some(m.query_context), c"sift agg groups")?.as_ptr()
    } else {
        ptr::null_mut()
    };
    direct::state_attach_cohort(owner.as_ptr().cast(), gcx.cast(), None, None);
    ca::finish_scan(false, owner, Some(estate))
}

type CohortArms<'a> = (Vec<&'a SiftAggState>, Vec<CSiftAggScanArm>);

fn begin_arms<'a>(
    st: &SiftAggState,
    cohort: &'a SiftAggFuseCohort,
    estate: &PgExecutorState,
    total_budget: u64,
    share: u64,
) -> Result<CohortArms<'a>, SiftError> {
    unsafe {
        let cm = snapshot::cohort_state(st, cohort)?;
        let narms = cm.arms.max(0) as usize;
        let shared_budget = cm.budget;
        direct::budget_reset(&mut *shared_budget.cast(), total_budget);
        let (mut owners, mut arms) = (Vec::with_capacity(narms), Vec::with_capacity(narms));
        for i in 0..narms {
            let owner = cohort_owner(cohort, i as i32)?;
            owners.push(owner);
            ca::enter_source(false, owner, Some(estate))?;
            let m = ca::keys(owner)?;
            let gcx = match ca::skipped(owner)?.context {
                Some(cx) => cx.as_ptr(),
                None => pg_mcxt_create(0, Some(m.query_context), c"sift agg groups")?.as_ptr(),
            };
            let os = ca::execution(owner)?;
            if os.star.is_some() {
                snapshot::star_budget_one_pass(owner, PgRef::from_raw(shared_budget))?;
            }
            let n0 = snapshot::scan_node(owner.as_ptr().cast())?;
            let desc = slot_descriptor(&*n0.slot.cast())?;
            let spec = os.spec.ok_or_else(|| SiftError::invariant("missing aggregate spec"))?;
            let grp =
                group_new_run(&*spec.as_ptr(), &*gcx, PgRef::from_raw(desc.as_ptr().cast()), share, false)?.as_ptr();
            crate::hooks::sift_agg_group_set_budget(&mut *grp.cast(), shared_budget.cast());
            direct::state_attach_cohort(
                owner.as_ptr().cast(),
                gcx.cast(),
                PgRef::from_raw(shared_budget.cast()),
                PgRef::from_raw(grp.cast()),
            );
            let (_, stats) = ca::run_done(owner)?;
            arms.push(CSiftAggScanArm {
                spec: spec.as_ptr().cast(),
                group: grp.cast(),
                stats: ptr::from_ref(stats).cast_mut(),
                gate: ptr::null(),
                star: os.star.map_or(ptr::null_mut(), |s| s.as_ptr().cast()),
            });
        }
        Ok((owners, arms))
    }
}

pub fn fused_unnest(
    st: &SiftAggState,
    cohort: &SiftAggFuseCohort,
    estate: &PgExecutorState,
    total_budget: u64,
    share: u64,
) -> Result<(), SiftError> {
    let (owners, mut arms) = begin_arms(st, cohort, estate, total_budget, share)?;
    let mut alone = vec![false; arms.len()];
    ca::unnest_arms(st, estate, cohort, &mut arms, &mut alone, 0)?;
    finish_arms(&arms, &owners)?;
    if cohort_keep(st, cohort, &alone, true)? {
        snapshot::mark_cohort_run(cohort)?;
    }
    Ok(())
}

pub fn fused_scan_passes(
    st: &SiftAggState,
    cohort: &SiftAggFuseCohort,
    estate: &PgExecutorState,
    total_budget: u64,
    share: u64,
) -> Result<(), SiftError> {
    let (owners, mut arms) = begin_arms(st, cohort, estate, total_budget, share)?;
    for k in 0..ca::execution(st)?.sources {
        for (arm, &owner) in arms.iter_mut().zip(&owners) {
            arm.spec = ca::source_info(owner, k)?.0.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
        }
        ca::scan_arms(st, estate, cohort, &mut arms, k)?;
    }
    finish_arms(&arms, &owners)?;
    snapshot::mark_cohort_run(cohort)
}

fn finish_arms(arms: &[CSiftAggScanArm], owners: &[&SiftAggState]) -> Result<(), SiftError> {
    for (arm, &owner) in arms.iter().zip(owners) {
        if !arm.star.is_null() {
            ca::finish_scan(true, owner, None)?;
        }
        unsafe { group_finish_run(&mut *arm.group.cast()) }?;
    }
    Ok(())
}
