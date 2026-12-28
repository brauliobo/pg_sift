use crate::abi::pg_req::{ParallelJson, RootMemory};
use crate::abi::ws::SiftF1RangeC;
use crate::engine::pg::unnest::{UnRun, new_unrun_zeroed};
use crate::engine::unnest_exec::{
    SiftRsF1UnnestRunArgs, UnnestOpenImplArgs, sift_rs_f1_unnest_arms, sift_rs_f1_unnest_run,
    unnest_open_impl, unnest_read_impl,
};
use crate::execution_kernels::agg_abi::CSiftAggPipe;
use crate::root::pg_callbacks::{cur_mcxt, mcxt_delete, mcxt_reset, mcxt_switch};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
struct F1UnPar {
    u: UnRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    view: *const c_void,
    cx: *mut HostMemCtx,
    morsel_cx: *mut HostMemCtx,
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_unnest_run(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    snap: *mut HostSnap,
    _router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f1_unnest_run(SiftRsF1UnnestRunArgs {
                spec: spec.cast(),
                g: g.cast(),
                heap,
                index,
                keys: keys.cast(),
                nkeys,
                snap,
                stats: stats.cast(),
                star: star.cast(),
            })
        });
    }
}
pub unsafe extern "C" fn sift_f1_unnest_run_arms(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    alone: *mut bool,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f1_unnest_arms(cohort.cast(), arms.cast(), heap, index, snap, alone)
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unpar_begin(
    spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    _keys: *mut sift_abi::handles::ScanKeyData,
    _nkeys: c_int,
    _quals: *const sift_abi::handles::SiftStoreQuals,
    snap: *mut HostSnap,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    _rows: *mut sift_abi::handles::SiftAggRows,
    _em: Option<sift_pg_agg_exec::abi::win_topn::ScanEmit>,
    _ea: *mut c_void,
) -> *mut sift_abi::handles::SiftAggScan {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            if index.is_null() {
                return Err(SiftError::invariant(
                    "a parallel unnest reads a sift_col index",
                ));
            }
            let rcx = pg_leaf!(RootMemory; i32s_0: 0, p0: cur_mcxt(), p1: c"sift f1 unnest parallel scan".as_ptr().cast_mut(), b1: true).try_run()?;
            let cx: *mut HostMemCtx = rcx.p2.cast();
            let old = mcxt_switch(cx);
            let res = (|| -> Result<*mut F1UnPar, SiftError> {
                let rmc = pg_leaf!(RootMemory; i32s_0: 0, p0: cx, p1: c"sift f1 unnest parallel morsel".as_ptr().cast_mut(), b1: true).try_run()?;
                let mut p = Box::new(F1UnPar {
                    u: new_unrun_zeroed(),
                    heap,
                    index,
                    snap,
                    view: ptr::null(),
                    cx,
                    morsel_cx: rmc.p2.cast(),
                });
                unnest_open_impl(UnnestOpenImplArgs {
                    u: &mut p.u,
                    spec: spec.cast(),
                    g: ptr::null_mut(),
                    heap,
                    index,
                    stats: stats.cast(),
                    star: star.cast(),
                    with_count: false,
                })?;
                p.u.star = ptr::null_mut();
                Ok(Box::into_raw(p))
            })();
            mcxt_switch(old);
            out = res?.cast();
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_unpar_plan(
    scan: *mut sift_abi::handles::SiftAggScan,
    _router: *const sift_abi::handles::SiftScopeRouter,
    out: *mut sift_pg_agg_exec::abi::par::CSiftParPlan,
) {
    unsafe { pg_global::result(|| (&*scan.cast::<F1UnPar>()).plan(out.cast())) };
}
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel_begin(
    scan: *mut sift_abi::handles::SiftAggScan,
    view: *const u64,
    nview: u32,
) {
    unsafe {
        (*scan.cast::<F1UnPar>()).view = if nview > 0 { view.cast() } else { ptr::null() };
    }
}
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel(
    scan: *mut sift_abi::handles::SiftAggScan,
    into: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    _ref_p: *const sift_pg_agg_exec::abi::par::CSiftParPartHdr,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_global::result(|| {
            let p = &mut *scan.cast::<F1UnPar>();
            let range = SiftF1RangeC {
                view: p.view,
                sb_lo: first,
                sb_hi: first + n,
            };
            let old = mcxt_switch(p.morsel_cx);
            (*p.u.pipe.cast::<CSiftAggPipe>()).group = into.cast();
            let result = unnest_read_impl(
                &mut p.u,
                p.heap,
                p.index,
                ptr::null_mut(),
                0,
                p.snap,
                ptr::from_ref(&range).cast(),
            );
            mcxt_switch(old);
            mcxt_reset(p.morsel_cx);
            result
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unpar_end(scan: *mut sift_abi::handles::SiftAggScan) {
    unsafe {
        pg_global::result(|| {
            let mut p = Box::from_raw(scan.cast::<F1UnPar>());
            let result = crate::engine::pg::unnest_open::close_run(&mut p.u);
            mcxt_delete(p.cx);
            result
        });
    }
}
impl F1UnPar {
    unsafe fn plan(&self, out: *mut c_void) -> Result<(), SiftError> {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: self.heap, p1: self.index, p2: self.snap, p3: self.cx, p4: out);
        unsafe { r.try_call() }
    }
}
