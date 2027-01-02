use super::safety::PgFuseHost;
use crate::plan::node::rs_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgExecutorState, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_ht::fuse_safety::{
    fuse_cursor_exec_check, fuse_run_arm_ok, fuse_run_const_params, fuse_run_plan_paths, fuse_run_probe_spec_may_raise,
    fuse_run_spec_may_raise,
};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::sift_gpu_pg_cursor;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
#[repr(C)]
#[derive(Debug)]
pub(super) struct CFuseCtx {
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    fact: *const c_void,
    arm: *mut sift_pg_sys::pg::PlanState,
    estate: *mut PgExecutorState,
    arm_plan: *const sift_pg_sys::pg::Plan,
    eflags: c_int,
}
const EMPTY_CTX: CFuseCtx = CFuseCtx {
    spec: ptr::null(),
    sources: ptr::null(),
    fact: ptr::null(),
    arm: ptr::null_mut(),
    estate: ptr::null_mut(),
    arm_plan: ptr::null(),
    eflags: 0,
};
unsafe extern "C" {
    pub(super) fn sift_fuse_root(cx: *const CFuseCtx, p: *mut *const c_void) -> SiftStatus;
    pub(super) fn sift_fuse_children(p: *mut *const c_void, i: *mut i64) -> SiftStatus;
    pub(super) fn sift_fuse_params(p: *mut *const PgList, i: *mut i64, b: *mut bool) -> SiftStatus;
    pub(super) fn sift_fuse_subplan(
        cx: *const CFuseCtx,
        p: *mut *const PgList,
        i: *mut i64,
        b: *mut bool,
    ) -> SiftStatus;
    pub(super) fn sift_fuse_source(p: *mut *const c_void) -> SiftStatus;
    pub(super) fn sift_fuse_flags(cx: *const CFuseCtx, b: *mut bool) -> SiftStatus;
    pub(super) fn sift_fuse_item(p: *mut *const PgList, i: *mut i64) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_fuse_raises(p: *mut *const PgNode, i: *mut i64, b: *mut bool);
    pub(super) fn sift_fuse_ordering(p: *mut *const PgList, i: *mut i64, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_arm(cx: *const CFuseCtx, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_derived(cx: *const CFuseCtx, p: *mut *const PgNode, i: *mut i64);
    pub(super) fn sift_fuse_paths(cx: *const CFuseCtx, p: *mut *const PgNode, i: *mut i64, b: *mut bool);
    pub(super) fn sift_fuse_unconditional(cx: *const CFuseCtx, b: *mut bool, u: *mut u32);
    pub(super) fn sift_fuse_compatible(cx: *const CFuseCtx, b: *mut bool);
    pub(super) fn sift_fuse_exact(cx: *const CFuseCtx, p: *mut *const PgNode, i: *mut i64, b: *mut bool);
}
pub(crate) fn fuse_plan_ok_impl(
    root: Option<PgRef<'_, sift_pg_sys::pg::PlannerInfo>>,
    spec: &CSiftAggSpec,
) -> Result<(bool, bool), sift_host::SiftError> {
    let ctx = CFuseCtx { spec, ..EMPTY_CTX };
    PgFuseHost { ctx: &ctx, spec: Some(spec), fact_spec: None }.plan_ok(root)
}
pub(crate) fn group_order_may_raise(spec: &CSiftAggSpec) -> Result<bool, sift_host::SiftError> {
    let ctx = CFuseCtx { spec, ..EMPTY_CTX };
    PgFuseHost { ctx: &ctx, spec: Some(spec), fact_spec: None }.group_order_raises()
}
pub extern "C" fn sift_agg_fuse_spec_may_raise(
    spec: Option<&CSiftAggSpec>,
    target_raise_mask: u8,
    skip_kids: Option<&mut bool>,
) -> bool {
    let (raises, skip) = rs_out(|| {
        let ctx = CFuseCtx { spec: spec.map_or(ptr::null(), ptr::from_ref), ..EMPTY_CTX };
        fuse_run_spec_may_raise(&mut PgFuseHost { ctx: &ctx, spec, fact_spec: None }, target_raise_mask, false)
    });
    if let Some(out) = skip_kids {
        *out = skip;
    }
    raises
}
pub extern "C" fn sift_agg_fuse_probe_spec_may_raise(
    spec: Option<&CSiftAggSpec>,
    fact: Option<&sift_abi::handles::SiftAggScanSrc>,
) -> bool {
    let mut raises = true;
    let fact_ptr = fact.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx { spec: spec.map_or(ptr::null(), ptr::from_ref), fact: fact_ptr.cast(), ..EMPTY_CTX };
            let mut fspec: *const CSiftAggSpec = ptr::null();
            if !fact_ptr.is_null() {
                let mut source = fact_ptr.cast();
                let st = sift_fuse_source(&raw mut source);
                if st != SiftStatus::Ok {
                    return st;
                }
                fspec = source.cast::<CSiftAggSpec>();
            }
            sift_pg_base::guard::run_ffi(eb, || {
                let mut host = PgFuseHost { ctx: &cx, spec, fact_spec: fspec.as_ref() };
                raises = fuse_run_probe_spec_may_raise(&mut host, fact.is_some())?;
                Ok(())
            })
        });
    }
    raises
}
/// Notes in `spec` which fused paths can run its plan.
pub fn fuse_plan_paths(spec: &mut CSiftAggSpec) -> Result<(), sift_host::SiftError> {
    let ctx = CFuseCtx { spec, ..EMPTY_CTX };
    spec.fuse_paths_flags = fuse_run_plan_paths(&mut PgFuseHost { ctx: &ctx, spec: Some(spec), fact_spec: None })?;
    Ok(())
}
pub extern "C" fn sift_agg_fuse_arm_ok(
    spec: Option<&CSiftAggSpec>,
    sources: Option<&sift_abi::handles::SiftAggScanSrc>,
    nsources: c_int,
    arm: Option<PgRef<'_, sift_pg_sys::pg::PlanState>>,
    eflags: c_int,
    raise_mask_out: Option<&mut u8>,
) -> bool {
    let (ok, mask) = rs_out(|| {
        let ctx = CFuseCtx {
            spec: spec.map_or(ptr::null(), ptr::from_ref),
            sources: sources.map_or(ptr::null(), ptr::from_ref).cast(),
            arm: arm.as_ptr(),
            eflags,
            ..EMPTY_CTX
        };
        fuse_run_arm_ok(&mut PgFuseHost { ctx: &ctx, spec, fact_spec: None }, nsources)
    });
    if let Some(out) = raise_mask_out {
        *out = mask;
    }
    ok
}
pub extern "C" fn sift_agg_fuse_const_params(
    estate: Option<PgRef<'_, PgExecutorState>>,
    arm_plan: Option<PgRef<'_, sift_pg_sys::pg::Plan>>,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx { estate: estate.as_ptr(), arm_plan: arm_plan.as_ptr().cast_const(), ..EMPTY_CTX };
            let mut flags = [false; 2];
            let st = sift_fuse_flags(&cx, flags.as_mut_ptr());
            if st != SiftStatus::Ok {
                return st;
            }
            sift_pg_base::guard::run_ffi(eb, || {
                ok = fuse_run_const_params(
                    &mut PgFuseHost { ctx: &cx, spec: None, fact_spec: None },
                    flags[0],
                    flags[1],
                )?;
                Ok(())
            })
        });
    }
    ok
}
pub extern "C" fn sift_agg_fuse_cursor_exec(estate: Option<&PgExecutorState>, eflags: c_int) -> bool {
    let estate_ptr = estate.map_or(ptr::null(), |e| e.as_ptr().cast_const());
    unsafe {
        rs_out(|| {
            let f = sift_gpu_pg_cursor(estate_ptr.cast(), eflags);
            Ok(fuse_cursor_exec_check(
                f & 1 != 0,
                f & 2 != 0,
                f & 4 != 0,
                f & 8 != 0,
                f & 16 != 0,
                f & 32 != 0,
                f & 64 != 0,
            ))
        })
    }
}
