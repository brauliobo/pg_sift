use crate::plan::fuse::safety::fuse_run_op;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::sift_gpu_pg_cursor;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
#[repr(C)]
#[derive(Debug)]
pub(super) struct CFuseCtx {
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    fact: *const c_void,
    arm: *mut sift_abi::handles::PlanState,
    estate: *mut PgExecutorState,
    arm_plan: *const sift_abi::handles::Plan,
    eflags: c_int,
}
impl Default for CFuseCtx {
    fn default() -> Self {
        Self {
            spec: ptr::null(),
            sources: ptr::null(),
            fact: ptr::null(),
            arm: ptr::null_mut(),
            estate: ptr::null_mut(),
            arm_plan: ptr::null(),
            eflags: 0,
        }
    }
}
unsafe extern "C" {
    pub(super) fn sift_fuse_root(cx: *const CFuseCtx, p: *mut *const c_void) -> SiftStatus;
    pub(super) fn sift_fuse_children(p: *mut *const c_void, i: *mut i64) -> SiftStatus;
    pub(super) fn sift_fuse_params(
        p: *mut *const sift_abi::PgList,
        i: *mut i64,
        b: *mut bool,
    ) -> SiftStatus;
    pub(super) fn sift_fuse_subplan(
        cx: *const CFuseCtx,
        p: *mut *const sift_abi::PgList,
        i: *mut i64,
        b: *mut bool,
    ) -> SiftStatus;
    pub(super) fn sift_fuse_source(p: *mut *const c_void) -> SiftStatus;
    pub(super) fn sift_fuse_flags(cx: *const CFuseCtx, b: *mut bool) -> SiftStatus;
    pub(super) fn sift_fuse_item(p: *mut *const sift_abi::PgList, i: *mut i64) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_fuse_raises(p: *mut *const sift_abi::PgNode, i: *mut i64, b: *mut bool);
    pub(super) fn sift_fuse_ordering(p: *mut *const sift_abi::PgList, i: *mut i64, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_arm(cx: *const CFuseCtx, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_derived(cx: *const CFuseCtx, p: *mut *const sift_abi::PgNode, i: *mut i64);
    pub(super) fn sift_fuse_paths(cx: *const CFuseCtx, p: *mut *const sift_abi::PgNode, i: *mut i64, b: *mut bool);
    pub(super) fn sift_fuse_unconditional(cx: *const CFuseCtx, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_compatible(cx: *const CFuseCtx, b: *mut bool);
    pub(super) fn sift_fuse_exact(cx: *const CFuseCtx, p: *mut *const sift_abi::PgNode, i: *mut i64, b: *mut bool);
}
pub(crate) fn fuse_plan_ok_impl(
    root: *mut HostPlannerInfo,
    spec: *const CSiftAggSpec,
) -> Result<(bool, bool), sift_host::SiftError> {
    let mut ok = false;
    let mut dr = false;
    let cx = CFuseCtx {
        spec,
        ..CFuseCtx::default()
    };
    unsafe {
        fuse_run_op(
            6,
            0,
            0,
            false,
            false,
            spec,
            root.cast_const().cast(),
            ptr::null(),
            &cx,
            &mut ok,
            &mut dr,
            ptr::null_mut(),
        )?;
    }
    Ok((ok, dr))
}
pub unsafe extern "C" fn sift_agg_fuse_plan_ok(
    root: *mut HostPlannerInfo,
    spec: *const CSiftAggSpec,
    date_range_raises: *mut bool,
) -> bool {
    let mut ok = false;
    let mut dr = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                let (o, d) = fuse_plan_ok_impl(root, spec)?;
                ok = o;
                dr = d;
                Ok(())
            })
        });
        if let Some(o) = date_range_raises.as_mut() {
            *o = dr;
        }
    }
    ok
}
pub unsafe extern "C" fn sift_agg_group_order_may_raise(spec: *const CSiftAggSpec) -> bool {
    let mut raises = true;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    7,
                    0,
                    0,
                    false,
                    false,
                    spec,
                    ptr::null(),
                    ptr::null(),
                    &cx,
                    &mut raises,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })
        });
    }
    raises
}
pub unsafe extern "C" fn sift_agg_fuse_spec_may_raise(
    spec: *const CSiftAggSpec,
    target_raise_mask: u8,
    skip_kids: *mut bool,
) -> bool {
    let mut raises = true;
    let mut sk = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    0,
                    u32::from(target_raise_mask),
                    0,
                    false,
                    false,
                    spec,
                    ptr::null(),
                    ptr::null(),
                    &cx,
                    &mut raises,
                    &mut sk,
                    ptr::null_mut(),
                )
            })
        });
        if let Some(o) = skip_kids.as_mut() {
            *o = sk;
        }
    }
    raises
}
pub unsafe extern "C" fn sift_agg_fuse_probe_spec_may_raise(
    spec: *const CSiftAggSpec,
    fact: *const sift_abi::handles::SiftAggScanSrc,
) -> bool {
    let mut raises = true;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                fact: fact.cast(),
                ..CFuseCtx::default()
            };
            let mut fspec: *const CSiftAggSpec = ptr::null();
            if !fact.is_null() {
                let mut source = fact.cast();
                let st = sift_fuse_source(&raw mut source);
                if st != SiftStatus::Ok {
                    return st;
                }
                fspec = source.cast::<CSiftAggSpec>();
            }
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    1,
                    0,
                    0,
                    !fact.is_null(),
                    false,
                    spec,
                    ptr::null(),
                    fspec,
                    &cx,
                    &mut raises,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })
        });
    }
    raises
}
pub unsafe extern "C" fn sift_agg_fuse_plan_paths(spec: *mut CSiftAggSpec) {
    let mut flags = 0u8;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec: spec.cast_const(),
                ..CFuseCtx::default()
            };
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    2,
                    0,
                    0,
                    false,
                    false,
                    spec.cast_const(),
                    ptr::null(),
                    ptr::null(),
                    &cx,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut flags,
                )
            })
        });
        (&mut *spec).fuse_paths_flags = flags;
    }
}
pub unsafe extern "C" fn sift_agg_fuse_arm_ok(
    spec: *const CSiftAggSpec,
    sources: *const sift_abi::handles::SiftAggScanSrc,
    nsources: c_int,
    arm: *mut sift_abi::handles::PlanState,
    eflags: c_int,
    raise_mask_out: *mut u8,
) -> bool {
    let mut ok = false;
    let mut mask = 0u8;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                sources: sources.cast(),
                arm: arm.cast(),
                eflags,
                ..CFuseCtx::default()
            };
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    3,
                    0,
                    nsources,
                    false,
                    false,
                    spec,
                    ptr::null(),
                    ptr::null(),
                    &cx,
                    &mut ok,
                    ptr::null_mut(),
                    &mut mask,
                )
            })
        });
        if let Some(o) = raise_mask_out.as_mut() {
            *o = mask;
        }
    }
    ok
}
pub unsafe extern "C" fn sift_agg_fuse_const_params(
    estate: *mut PgExecutorState,
    arm_plan: *const sift_abi::handles::Plan,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                estate,
                arm_plan: arm_plan.cast(),
                ..CFuseCtx::default()
            };
            let mut flags = [false; 2];
            let st = sift_fuse_flags(&cx, flags.as_mut_ptr());
            let [has_ext, has_planned] = flags;
            if st != SiftStatus::Ok {
                return st;
            }
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    4,
                    0,
                    0,
                    has_ext,
                    has_planned,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    &cx,
                    &mut ok,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })
        });
    }
    ok
}
pub unsafe extern "C" fn sift_agg_fuse_cursor_exec(
    estate: *const PgExecutorState,
    eflags: c_int,
) -> bool {
    let mut ans = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                fuse_run_op(
                    5,
                    sift_gpu_pg_cursor(estate.cast(), eflags),
                    0,
                    false,
                    false,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    &mut ans,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })
        });
    }
    ans
}
