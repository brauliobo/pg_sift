//! Fuse cohort orchestration (ops 14..19) for Sift Aggregate node.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::agg::plan::node::driver::CExecArgs;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_abi::CSiftAggGroup;

use crate::agg::plan::group::node::{sift_agg_group_finish, sift_agg_group_new_within};
use crate::agg::plan::node::scan::st_snap;
use crate::agg::plan::node::{
    CoreAArgs, SSO_SCAN, ca_call, ca_call_b, ca_call3, ca_op, exec_slot_meta, pg_bms_add,
    pg_bms_free, pg_gucs, pg_mcxt_create,
};

fn cohort_owner(st: *mut c_void, cohort: *mut c_void, idx: i32) -> Result<*mut c_void, SiftError> {
    Ok(ca_call3(35, 10, 1, idx, st, cohort, ptr::null_mut())?.p[2])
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
            keep = pg_bms_add(keep, i as i32)?;
        }
    }
    let mut fk = CoreAArgs::default();
    fk.w[0] = 6;
    fk.s[0] = 6;
    fk.b[1] = true;
    fk.p[0] = st;
    fk.p[1] = cohort;
    fk.p[2] = keep;
    ca_op(35, &mut fk)?;
    pg_bms_free(keep)?;
    Ok(fk.b[0])
}

fn star_abort_owner(owner: *mut c_void) -> Result<(), SiftError> {
    let _ = ca_call(35, 7, 1, owner, ptr::null_mut())?;
    let _ = ca_call_b(35, 8, 4, owner, ptr::null_mut(), true, false)?;
    Ok(())
}

pub(crate) fn exec_host_fuse(op: u32, a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    match op {
        14 => {
            if !a.flag_a {
                let ca = ca_call(35, 10, 0, st, a.ptr_a)?;
                a.i32_a = ca.s[1];
                a.u64_a = pg_gucs()?.u[0];
                a.flag_a = ca.b[0];
            } else {
                let owner = cohort_owner(st, a.ptr_a, a.i32_a)?;
                let os = st_snap(owner)?;
                a.ptr_b = os.p[1];
                a.flag_b = os.b[2];
                a.flag_c = !os.p[5].is_null();
            }
            Ok(())
        }
        15 => {
            let owner = cohort_owner(st, a.ptr_a, a.i32_a)?;
            let _ = ca_call(35, 6, 0, owner, a.ptr_b)?;
            let os = st_snap(owner)?;
            let mut star_ok = true;
            if !os.p[5].is_null() {
                let so = ca_call(35, 7, 0, owner, ptr::null_mut())?;
                let op1 = ca_call(35, 8, 3, owner, os.p[4])?;
                if so.s[1] == SSO_SCAN && op1.b[0] {
                    let _ = ca_call_b(35, 7, 1, owner, a.ptr_b, true, false)?;
                } else {
                    star_abort_owner(owner)?;
                    star_ok = false;
                }
            }
            let same_parts = if star_ok {
                let mut sp = CoreAArgs::default();
                sp.w[0] = 8;
                sp.s[0] = 6;
                sp.b[2] = true;
                sp.p[0] = st;
                sp.p[1] = owner;
                ca_op(35, &mut sp)?;
                sp.b[0]
            } else {
                false
            };
            let routers_ok = if same_parts && !a.ptr_c.is_null() {
                ca_call(35, 8, 6, owner, a.ptr_c)?.b[0]
            } else {
                same_parts
            };
            if routers_ok {
                a.flag_a = true;
                if a.ptr_c.is_null() {
                    a.ptr_c = owner;
                }
            } else if !os.p[5].is_null() && star_ok {
                star_abort_owner(owner)?;
            }
            Ok(())
        }
        16 => {
            let flags = unsafe {
                core::slice::from_raw_parts(a.ptr_b.cast::<bool>(), a.i32_a.max(0) as usize)
            };
            a.flag_a = cohort_keep(st, a.ptr_a, flags, false)?;
            Ok(())
        }
        17 => {
            let owner = cohort_owner(st, a.ptr_a, a.i32_a)?;
            let m = ca_call(35, 9, 3, owner, ptr::null_mut())?;
            let rm = ca_call(35, 9, 14, owner, ptr::null_mut())?;
            let gcx = if rm.p[3].is_null() {
                pg_mcxt_create(0, m.p[3], c"sift agg groups")?
            } else {
                ptr::null_mut()
            };
            let _ = ca_call3(35, 10, 2, 0, owner, ptr::null_mut(), gcx)?;
            let _ = ca_call(35, 7, 2, owner, a.ptr_b)?;
            Ok(())
        }
        18 | 19 => {
            #[repr(C)]
            #[derive(Copy, Clone)]
            struct CSiftAggScanArm {
                spec: *const CSiftAggSpec,
                group: *mut CSiftAggGroup,
                stats: *mut c_void,
                gate: *const c_void,
                star: *mut c_void,
            }
            let cm = ca_call(35, 10, 0, st, a.ptr_a)?;
            let narms = cm.s[1].max(0) as usize;
            let shared_budget = cm.p[2];
            let mut bi = CoreAArgs::default();
            bi.w[0] = 15;
            bi.s[0] = 4;
            bi.p[0] = shared_budget;
            bi.u[0] = a.u64_a;
            ca_op(34, &mut bi)?;
            let mut owners = Vec::with_capacity(narms);
            let mut arms = Vec::with_capacity(narms);
            for i in 0..narms {
                let owner = cohort_owner(st, a.ptr_a, i as i32)?;
                owners.push(owner);
                let _ = ca_call(35, 6, 0, owner, a.ptr_b)?;
                let m = ca_call(35, 9, 3, owner, ptr::null_mut())?;
                let rm = ca_call(35, 9, 14, owner, ptr::null_mut())?;
                let gcx = if rm.p[3].is_null() {
                    pg_mcxt_create(0, m.p[3], c"sift agg groups")?
                } else {
                    rm.p[3]
                };
                let os = st_snap(owner)?;
                if !os.p[5].is_null() {
                    let _ = ca_call(35, 8, 3, owner, shared_budget)?;
                }
                let n0 = ca_call(35, 0, 0, owner, ptr::null_mut())?;
                let (_, desc, _) = exec_slot_meta(owner, a.ptr_b, n0.p[3], n0.p[4])?;
                let grp = unsafe { sift_agg_group_new_within(os.p[1].cast(), gcx, desc, a.u64_b) };
                unsafe {
                    crate::agg1_exec_ffi::group_summary::sift_agg_group_set_budget(
                        grp.cast(),
                        shared_budget.cast(),
                    );
                }
                let mut su = CoreAArgs::default();
                su.w[0] = 10;
                su.s[0] = 2;
                su.p[0] = owner;
                su.p[2] = gcx;
                su.p[3] = shared_budget;
                su.p[4] = grp.cast();
                ca_op(35, &mut su)?;
                let sp = ca_call(35, 9, 19, owner, ptr::null_mut())?;
                arms.push(CSiftAggScanArm {
                    spec: os.p[1].cast(),
                    group: grp,
                    stats: sp.p[1],
                    gate: ptr::null(),
                    star: os.p[5],
                });
            }
            if op == 18 {
                let mut alone = vec![false; narms];
                let mut ua = CoreAArgs::default();
                ua.w[0] = 5;
                ua.s[0] = 0;
                ua.s[1] = 3;
                ua.p[0] = st;
                ua.p[1] = a.ptr_b;
                ua.p[2] = a.ptr_a;
                ua.p[3] = arms.as_mut_ptr().cast();
                ua.p[4] = alone.as_mut_ptr().cast();
                ca_op(35, &mut ua)?;
                for i in 0..narms {
                    if !arms[i].star.is_null() {
                        let _ = ca_call_b(35, 7, 2, owners[i], ptr::null_mut(), true, false)?;
                    }
                    unsafe { sift_agg_group_finish(arms[i].group) };
                }
                if cohort_keep(st, a.ptr_a, &alone, true)? {
                    let _ = ca_call(35, 10, 3, st, a.ptr_a)?;
                }
            } else {
                let snap = st_snap(st)?;
                for k in 0..snap.s[0] {
                    for i in 0..narms {
                        let ss =
                            ca_call3(35, 9, 4, k, owners[i], ptr::null_mut(), ptr::null_mut())?;
                        arms[i].spec = ss.p[1].cast();
                    }
                    let mut sa = CoreAArgs::default();
                    sa.w[0] = 5;
                    sa.s[0] = k;
                    sa.s[1] = 4;
                    sa.p[0] = st;
                    sa.p[1] = a.ptr_b;
                    sa.p[2] = a.ptr_a;
                    sa.p[3] = arms.as_mut_ptr().cast();
                    ca_op(35, &mut sa)?;
                }
                for i in 0..narms {
                    if !arms[i].star.is_null() {
                        let _ = ca_call_b(35, 7, 2, owners[i], ptr::null_mut(), true, false)?;
                    }
                    unsafe { sift_agg_group_finish(arms[i].group) };
                }
                let _ = ca_call(35, 10, 3, st, a.ptr_a)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
