use crate::plan::fuse::safety::{CFuseIo, sift_rs_fuse_run};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::sift_gpu_pg_cursor;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
#[repr(C)]
#[derive(Debug)]
struct CFuseCtx {
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    fact: *const c_void,
    arm: *mut c_void,
    estate: *mut PgExecutorState,
    arm_plan: *const c_void,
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
    fn sift_fuse_raises(
        p: *mut *const c_void,
        i: *mut i64,
        b: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_ordering(
        p: *mut *const c_void,
        i: *mut i64,
        b: *mut bool,
        u: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_arm(
        cx: *const CFuseCtx,
        b: *mut bool,
        u: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_derived(
        cx: *const CFuseCtx,
        p: *mut *const c_void,
        i: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_paths(
        cx: *const CFuseCtx,
        p: *mut *const c_void,
        i: *mut i64,
        b: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_unconditional(
        cx: *const CFuseCtx,
        b: *mut bool,
        u: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_compatible(cx: *const CFuseCtx, b: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_fuse_exact(
        cx: *const CFuseCtx,
        p: *mut *const c_void,
        i: *mut i64,
        b: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_fuse_root(cx: *const CFuseCtx, p: *mut *const c_void) -> SiftStatus;
    fn sift_fuse_children(p: *mut *const c_void, i: *mut i64) -> SiftStatus;
    fn sift_fuse_params(p: *mut *const c_void, i: *mut i64, b: *mut bool) -> SiftStatus;
    fn sift_fuse_subplan(
        cx: *const CFuseCtx,
        p: *mut *const c_void,
        i: *mut i64,
        b: *mut bool,
    ) -> SiftStatus;
    fn sift_fuse_source(p: *mut *const c_void) -> SiftStatus;
    fn sift_fuse_flags(cx: *const CFuseCtx, b: *mut bool) -> SiftStatus;
    fn sift_fuse_item(p: *mut *const c_void, i: *mut i64) -> SiftStatus;
}
unsafe extern "C" fn fuse_cb_shim(
    op: c_int,
    vctx: *const c_void,
    io: *mut CFuseIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (p, i, b) = (
            (*io).p.as_mut_ptr(),
            (*io).i.as_mut_ptr(),
            (*io).b.as_mut_ptr(),
        );
        let u = (*io).u.as_mut_ptr();
        match op {
            0 => sift_fuse_raises(p, i, b, err),
            1 => sift_fuse_ordering(p, i, b, u, err),
            2 => sift_fuse_arm(vctx.cast(), b, u, err),
            3 => sift_fuse_derived(vctx.cast(), p, i, err),
            4 => sift_fuse_paths(vctx.cast(), p, i, b, err),
            5 => sift_fuse_unconditional(vctx.cast(), b, u, err),
            6 => sift_fuse_compatible(vctx.cast(), b, err),
            7 => sift_fuse_exact(vctx.cast(), p, i, b, err),
            8 => sift_fuse_root(vctx.cast(), p),
            9 => sift_fuse_children(p, i),
            10 => sift_fuse_params(p, i, b),
            11 if (*io).b[0] => sift_fuse_subplan(vctx.cast(), p, i, b),
            11 => sift_fuse_item(p, i),
            12 => sift_fuse_source(p),
            13 => sift_fuse_flags(vctx.cast(), b),
            _ => unreachable!(),
        }
    }
}
unsafe fn run_fuse_entry(
    mode: u8,
    arg0: u32,
    arg1: c_int,
    b0: bool,
    b1: bool,
    spec: *const CSiftAggSpec,
    root: *const HostPlannerInfo,
    fact_spec: *const CSiftAggSpec,
    cx: &CFuseCtx,
    bool_out: *mut bool,
    bool2_out: *mut bool,
    u8_out: *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            sift_rs_fuse_run(
                mode,
                arg0,
                arg1,
                b0,
                b1,
                spec,
                root,
                fact_spec,
                Some(fuse_cb_shim),
                core::ptr::from_ref(cx).cast(),
                bool_out,
                bool2_out,
                u8_out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_agg_fuse_plan_ok(
    root: *mut HostPlannerInfo,
    spec: *const CSiftAggSpec,
    date_range_raises: *mut bool,
) -> bool {
    let (mut ok, mut dr) = (false, false);
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                6,
                0,
                0,
                false,
                false,
                spec,
                root.cast_const(),
                ptr::null(),
                &cx,
                &mut ok,
                &mut dr,
                ptr::null_mut(),
                eb,
            )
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
            run_fuse_entry(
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
                eb,
            )
        });
    }
    raises
}
pub unsafe extern "C" fn sift_agg_fuse_spec_may_raise(
    spec: *const CSiftAggSpec,
    target_raise_mask: u8,
    skip_kids: *mut bool,
) -> bool {
    let (mut raises, mut sk) = (true, false);
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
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
                eb,
            )
        });
        if let Some(o) = skip_kids.as_mut() {
            *o = sk;
        }
    }
    raises
}
pub unsafe extern "C" fn sift_agg_fuse_probe_spec_may_raise(
    spec: *const CSiftAggSpec,
    fact: *const c_void,
) -> bool {
    let mut raises = true;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                fact,
                ..CFuseCtx::default()
            };
            let mut fspec: *const CSiftAggSpec = ptr::null();
            if !fact.is_null() {
                let mut fio = CFuseIo::default();
                fio.p[0] = fact;
                sift_pg_base::try_status!(fuse_cb_shim(
                    12,
                    (&raw const cx).cast(),
                    (&raw mut fio),
                    eb
                ));
                fspec = fio.p[0].cast::<CSiftAggSpec>();
            }
            run_fuse_entry(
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
                eb,
            )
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
            run_fuse_entry(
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
                eb,
            )
        });
        (*spec).fuse_paths_flags = flags;
    }
}
pub unsafe extern "C" fn sift_agg_fuse_arm_ok(
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    nsources: c_int,
    arm: *mut c_void,
    eflags: c_int,
    raise_mask_out: *mut u8,
) -> bool {
    let (mut ok, mut mask) = (false, 0u8);
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                sources,
                arm,
                eflags,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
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
                eb,
            )
        });
        if let Some(o) = raise_mask_out.as_mut() {
            *o = mask;
        }
    }
    ok
}
pub unsafe extern "C" fn sift_agg_fuse_const_params(
    estate: *mut PgExecutorState,
    arm_plan: *const c_void,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                estate,
                arm_plan,
                ..CFuseCtx::default()
            };
            let mut fio = CFuseIo::default();
            sift_pg_base::try_status!(fuse_cb_shim(13, (&raw const cx).cast(), (&raw mut fio), eb));
            run_fuse_entry(
                4,
                0,
                0,
                fio.b[0],
                fio.b[1],
                ptr::null(),
                ptr::null(),
                ptr::null(),
                &cx,
                &mut ok,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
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
            crate::guard::run_ffi(eb, || {
                sift_rs_fuse_run(
                    5,
                    sift_gpu_pg_cursor(estate.cast(), eflags),
                    0,
                    false,
                    false,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    None,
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
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_fuse_api: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_agg_fuse_arm_ok as *const ::core::ffi::c_void,
    sift_agg_fuse_const_params as *const ::core::ffi::c_void,
    sift_agg_fuse_cursor_exec as *const ::core::ffi::c_void,
    sift_agg_fuse_probe_spec_may_raise as *const ::core::ffi::c_void,
    sift_agg_fuse_spec_may_raise as *const ::core::ffi::c_void,
]);
