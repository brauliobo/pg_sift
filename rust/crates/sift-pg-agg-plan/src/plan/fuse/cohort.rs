use crate::plan::group::node::{sift_agg_group_finish, sift_agg_group_new_within};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::direct;
use crate::plan::node::driver::CExecArgs;
use crate::plan::node::{
    SSO_SCAN, exec_slot_meta, pg_bms_add, pg_bms_free, pg_gucs, pg_mcxt_create,
};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::CSiftAggScanArm;
pub(crate) fn cohort_owner(
    _st: *mut sift_abi::PgNode,
    cohort: *mut sift_abi::PgNode,
    idx: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(direct::cohort_arm_owner(cohort, idx))
}
fn cohort_keep(
    st: *mut sift_abi::PgNode,
    cohort: *mut sift_abi::PgNode,
    flags: &[bool],
    invert: bool,
) -> Result<bool, SiftError> {
    let mut keep = ptr::null_mut();
    for (i, &f) in flags.iter().enumerate() {
        if f != invert {
            keep = pg_bms_add(keep, i as i32)?.cast();
        }
    }
    let fk =
        sift_pg_base::req!(ca::Retain; flag1: true, state: st, estate: cohort, arg2: keep.cast())
            .run()?;
    pg_bms_free(keep)?;
    Ok(fk.valid)
}
fn star_abort_owner(owner: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    crate::plan::node::snapshot::clear_star(owner)?;
    direct::star_close(owner)
}
pub fn fused_info(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    if !a.flag_a {
        let ca = crate::plan::node::snapshot::cohort_state(st.cast(), a.ptr_a.cast())?;
        a.i32_a = ca.arms;
        a.u64_a = pg_gucs()?.value0;
        a.flag_a = ca.unnest;
    } else {
        let owner = cohort_owner(st.cast(), a.ptr_a.cast(), a.i32_a)?;
        let os = crate::plan::node::snapshot::aggregate(owner)?;
        a.ptr_b = os.spec.cast();
        a.flag_b = os.detached;
        a.flag_c = !os.star.is_null();
    }
    Ok(())
}
pub fn fused_try_arm(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    let owner = cohort_owner(st.cast(), a.ptr_a.cast(), a.i32_a)?;
    crate::plan::node::snapshot::enter_sources(owner, a.ptr_b.cast())?;
    let os = crate::plan::node::snapshot::aggregate(owner)?;
    let mut star_ok = true;
    if !os.star.is_null() {
        let so = ca::StarOpen {
            arg0: owner,
            ..Default::default()
        }
        .run()?;
        let op1 = crate::plan::node::snapshot::star_budget(owner, os.budget)?;
        if so.index1 == SSO_SCAN && op1.one_pass {
            ca::BindStar {
                arg0: owner,
                arg1: a.ptr_b.cast(),
                flag0: true,
                ..Default::default()
            }
            .execute()?;
        } else {
            star_abort_owner(owner)?;
            star_ok = false;
        }
    }
    let same_parts = if star_ok {
        direct::fuse_same_parts(st.cast(), owner)?
    } else {
        false
    };
    let routers_ok = if same_parts && !a.ptr_c.is_null() {
        direct::scope_routers_equal(owner, a.ptr_c.cast())?
    } else {
        same_parts
    };
    if routers_ok {
        a.flag_a = true;
        if a.ptr_c.is_null() {
            a.ptr_c = owner.cast();
        }
    } else if !os.star.is_null() && star_ok {
        star_abort_owner(owner)?;
    }
    Ok(())
}
pub fn fused_apply_keep(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let flags = core::slice::from_raw_parts(a.ptr_b.cast::<bool>(), a.i32_a.max(0) as usize);
        a.flag_a = cohort_keep(st.cast(), a.ptr_a.cast(), flags, false)?;
        Ok(())
    }
}
pub fn fused_run_alone(a: &mut CExecArgs) -> Result<(), SiftError> {
    let owner = a.ptr_a;
    let m = crate::plan::node::snapshot::runtime_keys(owner.cast())?;
    let rm = crate::plan::node::snapshot::fetch_state(owner.cast())?;
    let gcx = if rm.context.is_null() {
        pg_mcxt_create(0, m.query_context.cast(), c"sift agg groups")?
    } else {
        ptr::null_mut()
    };
    direct::state_attach_cohort(owner.cast(), gcx.cast(), ptr::null_mut(), ptr::null_mut());
    crate::plan::node::snapshot::scan(owner.cast(), a.ptr_b.cast())?;
    Ok(())
}
type CohortArms = (Vec<*mut sift_abi::PgNode>, Vec<CSiftAggScanArm>);
fn begin_arms(a: &CExecArgs) -> Result<CohortArms, SiftError> {
    unsafe {
        let st = a.st;
        let cm = crate::plan::node::snapshot::cohort_state(st.cast(), a.ptr_a.cast())?;
        let narms = cm.arms.max(0) as usize;
        let shared_budget = cm.budget;
        direct::budget_reset(shared_budget, a.u64_a);
        let mut owners = Vec::with_capacity(narms);
        let mut arms = Vec::with_capacity(narms);
        for i in 0..narms {
            let owner = cohort_owner(st.cast(), a.ptr_a.cast(), i as i32)?;
            owners.push(owner);
            crate::plan::node::snapshot::enter_sources(owner, a.ptr_b.cast())?;
            let m = crate::plan::node::snapshot::runtime_keys(owner)?;
            let rm = crate::plan::node::snapshot::fetch_state(owner)?;
            let gcx = if rm.context.is_null() {
                pg_mcxt_create(0, m.query_context.cast(), c"sift agg groups")?
            } else {
                rm.context.cast()
            };
            let os = crate::plan::node::snapshot::aggregate(owner)?;
            if !os.star.is_null() {
                crate::plan::node::snapshot::star_budget(owner, shared_budget)?;
            }
            let n0 = crate::plan::node::snapshot::scan_node(owner)?;
            let (_, desc, _) = exec_slot_meta(owner, a.ptr_b.cast(), n0.slot.cast(), n0.context)?;
            let grp = sift_agg_group_new_within(os.spec.cast(), gcx, desc.cast(), a.u64_b);
            crate::hooks::sift_agg_group_set_budget(grp.cast(), shared_budget.cast());
            direct::state_attach_cohort(owner, gcx.cast(), shared_budget, grp.cast());
            let sp = crate::plan::node::snapshot::run_stats(owner)?;
            arms.push(CSiftAggScanArm {
                spec: os.spec.cast(),
                group: grp.cast(),
                stats: sp.stats.cast(),
                gate: ptr::null(),
                star: os.star.cast(),
            });
        }
        Ok((owners, arms))
    }
}
pub fn fused_unnest(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    let (owners, mut arms) = begin_arms(a)?;
    let narms = arms.len();
    {
        let mut alone = vec![false; narms];
        sift_pg_base::req!(ca::Unnest; index0: 0, arg0: st.cast(), arg1: a.ptr_b.cast(), arg2: a.ptr_a.cast(), arg3: arms.as_mut_ptr().cast(), arg4: alone.as_mut_ptr().cast()).execute()?;
        finish_arms(&arms, &owners)?;
        if cohort_keep(st.cast(), a.ptr_a.cast(), &alone, true)? {
            crate::plan::node::snapshot::mark_cohort_run(st.cast(), a.ptr_a.cast())?;
        }
    }
    Ok(())
}
pub fn fused_scan_passes(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    let (owners, mut arms) = begin_arms(a)?;
    let narms = arms.len();
    {
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        for k in 0..snap.sources {
            for i in 0..narms {
                let ss = ca::SourceInfo {
                    index0: 4,
                    index: k,
                    state: owners[i],
                    ..Default::default()
                }
                .run()?;
                arms[i].spec = ss.spec.cast();
            }
            sift_pg_base::req!(ca::ScanArms; index0: k, arg0: st.cast(), arg1: a.ptr_b.cast(), arg2: a.ptr_a.cast(), arg3: arms.as_mut_ptr().cast()).execute()?;
        }
        finish_arms(&arms, &owners)?;
        crate::plan::node::snapshot::mark_cohort_run(st.cast(), a.ptr_a.cast())?;
    }
    Ok(())
}

fn finish_arms(
    arms: &[CSiftAggScanArm],
    owners: &[*mut sift_abi::PgNode],
) -> Result<(), SiftError> {
    for (arm, &owner) in arms.iter().zip(owners) {
        if !arm.star.is_null() {
            ca::Finish {
                arg0: owner,
                flag0: true,
                ..Default::default()
            }
            .execute()?;
        }
        unsafe { sift_agg_group_finish(arm.group.cast()) };
    }
    Ok(())
}
