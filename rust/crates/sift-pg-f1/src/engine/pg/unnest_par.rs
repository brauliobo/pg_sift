use crate::abi::pg_req::{ParallelJson, RootMemory};
use crate::abi::ws::SiftF1RangeC;
use crate::engine::pg::unnest::{UnRun, new_unrun_zeroed};
use crate::engine::unnest_exec::{
    SiftRsF1UnnestRunArgs, sift_rs_f1_unnest_arms, sift_rs_f1_unnest_run, unnest_open_impl,
    unnest_read_impl,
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
pub unsafe extern "C" fn sift_f1_unnest_run(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    _router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f1_unnest_run(SiftRsF1UnnestRunArgs {
                spec,
                g,
                heap,
                index,
                keys,
                nkeys,
                snap,
                stats,
                star,
            })
        });
    }
}
pub unsafe extern "C" fn sift_f1_unnest_run_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    alone: *mut bool,
) {
    unsafe {
        pg_global::result(|| sift_rs_f1_unnest_arms(cohort, arms, heap, index, snap, alone));
    }
}
pub unsafe extern "C" fn sift_rs_f1_unpar_begin(
    spec: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    _keys: *mut c_void,
    _nkeys: c_int,
    _quals: *const c_void,
    snap: *mut HostSnap,
    stats: *mut c_void,
    star: *mut c_void,
    _rows: *mut c_void,
    _em: *const c_void,
    _ea: *mut c_void,
) -> *mut c_void {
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
                unnest_open_impl(crate::engine::unnest_exec::UnnestOpenImplArgs {
                    u: &mut p.u,
                    spec,
                    g: ptr::null_mut(),
                    heap,
                    index,
                    stats,
                    star,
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
    scan: *mut c_void,
    _router: *const c_void,
    out: *mut c_void,
) {
    unsafe { pg_global::result(|| (&*scan.cast::<F1UnPar>()).plan(out)) };
}
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel_begin(
    scan: *mut c_void,
    view: *const u64,
    nview: u32,
) {
    unsafe {
        (*scan.cast::<F1UnPar>()).view = if nview > 0 { view.cast() } else { ptr::null() };
    }
}
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel(
    scan: *mut c_void,
    into: *mut c_void,
    _ref_p: *const c_void,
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
            (*p.u.pipe.cast::<CSiftAggPipe>()).group = into;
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
pub unsafe extern "C" fn sift_rs_f1_unpar_end(scan: *mut c_void) {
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
