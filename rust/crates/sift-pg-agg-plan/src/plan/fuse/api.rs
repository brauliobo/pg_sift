use crate::plan::common::write_opt;
use crate::plan::fuse::safety::{CFuseIo, PgFuseHost};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::fuse_safety::{
    fuse_cursor_exec_check, fuse_run_arm_ok, fuse_run_const_params, fuse_run_plan_paths,
    fuse_run_probe_spec_may_raise, fuse_run_spec_may_raise,
};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::sift_gpu_pg_cursor;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
#[repr(C)]
#[derive(Debug)]
pub(super) struct CFuseCtx {
    pub(super) spec: *const CSiftAggSpec,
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
macro_rules! fuse_steps {
    ($($name:ident($($arg:ident),*) = $host:ident;)*) => {$(
        pub(super) unsafe fn $name(cx: *const CFuseCtx, io: &mut CFuseIo, err: *mut SiftErrBuf) -> SiftStatus {
            let _ = (cx, err);
            unsafe { $host($(fuse_steps!(@$arg cx, io, err)),*) }
        }
    )*};
    (@cx $cx:ident, $io:ident, $err:ident) => { $cx };
    (@err $cx:ident, $io:ident, $err:ident) => { $err };
    (@p $cx:ident, $io:ident, $err:ident) => { $io.p.as_mut_ptr() };
    (@i $cx:ident, $io:ident, $err:ident) => { $io.i.as_mut_ptr() };
    (@b $cx:ident, $io:ident, $err:ident) => { $io.b.as_mut_ptr() };
    (@u $cx:ident, $io:ident, $err:ident) => { $io.u.as_mut_ptr() };
}
fuse_steps! {
    fuse_raises(p, i, b, err) = sift_fuse_raises;
    fuse_ordering(p, i, b, u, err) = sift_fuse_ordering;
    fuse_arm(cx, b, u, err) = sift_fuse_arm;
    fuse_derived(cx, p, i, err) = sift_fuse_derived;
    fuse_paths(cx, p, i, b, err) = sift_fuse_paths;
    fuse_unconditional(cx, b, u, err) = sift_fuse_unconditional;
    fuse_compatible(cx, b, err) = sift_fuse_compatible;
    fuse_exact(cx, p, i, b, err) = sift_fuse_exact;
    fuse_root(cx, p) = sift_fuse_root;
    fuse_children(p, i) = sift_fuse_children;
    fuse_params(p, i, b) = sift_fuse_params;
    fuse_subplan(cx, p, i, b) = sift_fuse_subplan;
    fuse_item(p, i) = sift_fuse_item;
    fuse_source(p) = sift_fuse_source;
    fuse_flags(cx, b) = sift_fuse_flags;
}
unsafe fn fuse_check<T>(
    cx: &CFuseCtx,
    mut result: T,
    check: impl FnOnce(&mut PgFuseHost<'_>) -> Result<T, SiftError>,
) -> T {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || {
                result = check(&mut PgFuseHost::new(cx))?;
                Ok(())
            })
        });
    }
    result
}
pub unsafe extern "C" fn sift_agg_fuse_plan_ok(
    root: *mut HostPlannerInfo,
    spec: *const CSiftAggSpec,
    date_range_raises: *mut bool,
) -> bool {
    let cx = CFuseCtx {
        spec,
        ..CFuseCtx::default()
    };
    unsafe {
        let (ok, raises) = fuse_check(&cx, (false, false), |host| host.plan_ok(root));
        write_opt(date_range_raises, raises);
        ok
    }
}
pub unsafe extern "C" fn sift_agg_group_order_may_raise(spec: *const CSiftAggSpec) -> bool {
    let cx = CFuseCtx {
        spec,
        ..CFuseCtx::default()
    };
    unsafe { fuse_check(&cx, true, |host| host.group_order_raises()) }
}
pub unsafe extern "C" fn sift_agg_fuse_spec_may_raise(
    spec: *const CSiftAggSpec,
    target_raise_mask: u8,
    skip_kids: *mut bool,
) -> bool {
    let cx = CFuseCtx {
        spec,
        ..CFuseCtx::default()
    };
    unsafe {
        let (raises, skip) = fuse_check(&cx, (true, false), |host| {
            fuse_run_spec_may_raise(host, target_raise_mask, false)
        });
        write_opt(skip_kids, skip);
        raises
    }
}
pub unsafe extern "C" fn sift_agg_fuse_probe_spec_may_raise(
    spec: *const CSiftAggSpec,
    fact: *const c_void,
) -> bool {
    let cx = CFuseCtx {
        spec,
        fact,
        ..CFuseCtx::default()
    };
    unsafe {
        fuse_check(&cx, true, |host| {
            if !fact.is_null() {
                let mut io = CFuseIo::default();
                io.p[0] = fact;
                host.call(fuse_source, &mut io)?;
                host.fact_spec = io.p[0].cast();
            }
            fuse_run_probe_spec_may_raise(host, !fact.is_null())
        })
    }
}
pub unsafe extern "C" fn sift_agg_fuse_plan_paths(spec: *mut CSiftAggSpec) {
    let cx = CFuseCtx {
        spec,
        ..CFuseCtx::default()
    };
    unsafe { (*spec).fuse_paths_flags = fuse_check(&cx, 0, |host| fuse_run_plan_paths(host)) }
}
pub unsafe extern "C" fn sift_agg_fuse_arm_ok(
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    nsources: c_int,
    arm: *mut c_void,
    eflags: c_int,
    raise_mask_out: *mut u8,
) -> bool {
    let cx = CFuseCtx {
        spec,
        sources,
        arm,
        eflags,
        ..CFuseCtx::default()
    };
    unsafe {
        let (ok, mask) = fuse_check(&cx, (false, 0), |host| fuse_run_arm_ok(host, nsources));
        write_opt(raise_mask_out, mask);
        ok
    }
}
pub unsafe extern "C" fn sift_agg_fuse_const_params(
    estate: *mut PgExecutorState,
    arm_plan: *const c_void,
) -> bool {
    let cx = CFuseCtx {
        estate,
        arm_plan,
        ..CFuseCtx::default()
    };
    unsafe {
        fuse_check(&cx, false, |host| {
            let mut io = CFuseIo::default();
            host.call(fuse_flags, &mut io)?;
            fuse_run_const_params(host, io.b[0], io.b[1])
        })
    }
}
pub unsafe extern "C" fn sift_agg_fuse_cursor_exec(
    estate: *const PgExecutorState,
    eflags: c_int,
) -> bool {
    let mut flags = 0;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || {
                flags = sift_gpu_pg_cursor(estate.cast(), eflags);
                Ok(())
            })
        });
    }
    let on = |bit: u32| flags & (1 << bit) != 0;
    fuse_cursor_exec_check(on(0), on(1), on(2), on(3), on(4), on(5), on(6))
}
