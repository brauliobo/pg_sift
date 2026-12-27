use crate::plan::group::node::{sift_agg_group_finish, sift_agg_group_new_within};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::driver::CExecArgs;
use crate::plan::node::{
    SSO_SCAN, exec_slot_meta, pg_bms_add, pg_bms_free, pg_gucs, pg_mcxt_create,
};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::CSiftAggScanArm;
pub(crate) fn cohort_owner(
    st: *mut c_void,
    cohort: *mut c_void,
    idx: i32,
) -> Result<*mut c_void, SiftError> {
    Ok(ca::Parallel {
        oid0: 10,
        index0: 1,
        index1: idx,
        arg0: st,
        arg1: cohort,
        ..Default::default()
    }
    .run()?
    .arg2)
}
fn cohort_keep(
    st: *mut c_void,
    cohort: *mut c_void,
    flags: &[bool],
    invert: bool,
) -> Result<bool, SiftError> {
    let mut keep = ptr::null_mut();
    for (i, &f) in flags.iter().enumerate() {
        if f != invert {
            keep = pg_bms_add(keep, i as i32)?.cast();
        }
    }
    let mut fk = ca::Retain::default();
    fk.flag1 = true;
    fk.state = st;
    fk.estate = cohort;
    fk.arg2 = keep.cast();
    fk.execute()?;
    pg_bms_free(keep)?;
    Ok(fk.valid)
}
fn star_abort_owner(owner: *mut c_void) -> Result<(), SiftError> {
    crate::plan::node::snapshot::clear_star(owner)?;
    ca::Parallel {
        oid0: 8,
        index0: 4,
        arg0: owner,
        flag0: true,
        ..Default::default()
    }
    .execute()?;
    Ok(())
}
pub fn exec_host_fuse(op: u32, a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        match op {
            14 => {
                if !a.flag_a {
                    let ca = crate::plan::node::snapshot::cohort_state(st, a.ptr_a)?;
                    a.i32_a = ca.arms;
                    a.u64_a = pg_gucs()?.value0;
                    a.flag_a = ca.unnest;
                } else {
                    let owner = cohort_owner(st, a.ptr_a, a.i32_a)?;
                    let os = crate::plan::node::snapshot::aggregate(owner)?;
                    a.ptr_b = os.spec;
                    a.flag_b = os.detached;
                    a.flag_c = !os.star.is_null();
                }
                Ok(())
            }
            15 => {
                let owner = cohort_owner(st, a.ptr_a, a.i32_a)?;
                crate::plan::node::snapshot::enter_sources(owner, a.ptr_b)?;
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
                            arg1: a.ptr_b,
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
                    let mut sp = ca::Parallel::default();
                    sp.oid0 = 8;
                    sp.index0 = 6;
                    sp.flag2 = true;
                    sp.arg0 = st;
                    sp.arg1 = owner;
                    sp.execute()?;
                    sp.flag0
                } else {
                    false
                };
                let routers_ok = if same_parts && !a.ptr_c.is_null() {
                    ca::Parallel {
                        oid0: 8,
                        index0: 6,
                        arg0: owner,
                        arg1: a.ptr_c,
                        ..Default::default()
                    }
                    .run()?
                    .flag0
                } else {
                    same_parts
                };
                if routers_ok {
                    a.flag_a = true;
                    if a.ptr_c.is_null() {
                        a.ptr_c = owner;
                    }
                } else if !os.star.is_null() && star_ok {
                    star_abort_owner(owner)?;
                }
                Ok(())
            }
            16 => {
                let flags =
                    core::slice::from_raw_parts(a.ptr_b.cast::<bool>(), a.i32_a.max(0) as usize);
                a.flag_a = cohort_keep(st, a.ptr_a, flags, false)?;
                Ok(())
            }
            17 => {
                let owner = a.ptr_a;
                let m = crate::plan::node::snapshot::runtime_keys(owner)?;
                let rm = crate::plan::node::snapshot::fetch_state(owner)?;
                let gcx = if rm.context.is_null() {
                    pg_mcxt_create(0, m.query_context.cast(), c"sift agg groups")?
                } else {
                    ptr::null_mut()
                };
                ca::Parallel {
                    oid0: 10,
                    index0: 2,
                    arg0: owner,
                    arg2: gcx.cast(),
                    ..Default::default()
                }
                .execute()?;
                crate::plan::node::snapshot::scan(owner, a.ptr_b)?;
                Ok(())
            }
            18 | 19 => {
                let cm = crate::plan::node::snapshot::cohort_state(st, a.ptr_a)?;
                let narms = cm.arms.max(0) as usize;
                let shared_budget = cm.budget;
                let mut bi = ca::GroupUpdate::default();
                bi.oid0 = 15;
                bi.index0 = 4;
                bi.arg0 = shared_budget;
                bi.value0 = a.u64_a;
                bi.execute()?;
                let mut owners = Vec::with_capacity(narms);
                let mut arms = Vec::with_capacity(narms);
                for i in 0..narms {
                    let owner = cohort_owner(st, a.ptr_a, i as i32)?;
                    owners.push(owner);
                    crate::plan::node::snapshot::enter_sources(owner, a.ptr_b)?;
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
                    let (_, desc, _) =
                        exec_slot_meta(owner, a.ptr_b.cast(), n0.slot.cast(), n0.context)?;
                    let grp = sift_agg_group_new_within(os.spec.cast(), gcx, desc, a.u64_b);
                    crate::hooks::sift_agg_group_set_budget(grp.cast(), shared_budget.cast());
                    let mut su = ca::Parallel::default();
                    su.oid0 = 10;
                    su.index0 = 2;
                    su.arg0 = owner;
                    su.arg2 = gcx.cast();
                    su.arg3 = shared_budget;
                    su.arg4 = grp.cast();
                    su.execute()?;
                    let sp = crate::plan::node::snapshot::run_stats(owner)?;
                    arms.push(CSiftAggScanArm {
                        spec: os.spec.cast(),
                        group: grp.cast(),
                        stats: sp.stats.cast(),
                        gate: ptr::null(),
                        star: os.star,
                    });
                }
                if op == 18 {
                    let mut alone = vec![false; narms];
                    let mut ua = ca::Unnest::default();
                    ua.index0 = 0;
                    ua.arg0 = st;
                    ua.arg1 = a.ptr_b;
                    ua.arg2 = a.ptr_a;
                    ua.arg3 = arms.as_mut_ptr().cast();
                    ua.arg4 = alone.as_mut_ptr().cast();
                    ua.execute()?;
                    finish_arms(&arms, &owners)?;
                    if cohort_keep(st, a.ptr_a, &alone, true)? {
                        crate::plan::node::snapshot::mark_cohort_run(st, a.ptr_a)?;
                    }
                } else {
                    let snap = crate::plan::node::snapshot::aggregate(st)?;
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
                        let mut sa = ca::ScanArms::default();
                        sa.index0 = k;
                        sa.arg0 = st;
                        sa.arg1 = a.ptr_b;
                        sa.arg2 = a.ptr_a;
                        sa.arg3 = arms.as_mut_ptr().cast();
                        sa.execute()?;
                    }
                    finish_arms(&arms, &owners)?;
                    crate::plan::node::snapshot::mark_cohort_run(st, a.ptr_a)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
fn finish_arms(arms: &[CSiftAggScanArm], owners: &[*mut c_void]) -> Result<(), SiftError> {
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
