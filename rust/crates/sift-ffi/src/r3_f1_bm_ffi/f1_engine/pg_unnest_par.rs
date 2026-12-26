//! Public Format 1 unnest entrypoints (`sift_f1_unnest_run`, `sift_f1_unnest_run_arms`)
//! and `sift_f1_unnest_par_ops` vtable callbacks.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest::{UnRun, new_unrun_zeroed};
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest_open::SiftAggPipeHeadC;
use crate::r3_f1_bm_ffi::f1_engine::unnest_exec::{
    sift_rs_f1_unnest_arms, sift_rs_f1_unnest_close, sift_rs_f1_unnest_open,
    sift_rs_f1_unnest_read, sift_rs_f1_unnest_run,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{call3, cur_mcxt, mcxt_delete, mcxt_reset, mcxt_switch};
use crate::r3_f1_ws_ffi::abi::SiftF1RangeC;

struct F1UnPar {
    u: UnRun,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    view: *const c_void,
    cx: *mut HostMemCtx,
    morsel_cx: *mut HostMemCtx,
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_unnest_run(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    _router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unnest_run(spec, g, heap, index, keys, nkeys, snap, stats, star, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unnest_run_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    alone: *mut bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unnest_arms(cohort, arms, heap, index, snap, alone, eb)
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unpar_begin(
    spec: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    _keys: *mut c_void,
    _nkeys: c_int,
    _quals: *const c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    _rows: *mut c_void,
    _em: *const c_void,
    _ea: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                if index.is_null() {
                    return Err(SiftError::Invariant {
                        msg: "a parallel unnest reads a sift_col index".into(),
                    });
                }
                let mut rcx = SiftF1APgReq::sub(0)
                    .p(0, cur_mcxt().cast())
                    .p(
                        1,
                        c"sift f1 unnest parallel scan".as_ptr().cast_mut().cast(),
                    )
                    .b(1, true);
                call3(10, &mut rcx)?;
                let cx: *mut HostMemCtx = rcx.p[2].cast();
                let old = mcxt_switch(cx);
                let res = (|| -> Result<*mut F1UnPar, SiftError> {
                    let mut rmc = SiftF1APgReq::sub(0)
                        .p(0, cx.cast())
                        .p(
                            1,
                            c"sift f1 unnest parallel morsel".as_ptr().cast_mut().cast(),
                        )
                        .b(1, true);
                    call3(10, &mut rmc)?;
                    let mut p = Box::new(F1UnPar {
                        u: new_unrun_zeroed(),
                        heap,
                        index,
                        snap,
                        view: ptr::null(),
                        cx,
                        morsel_cx: rmc.p[2].cast(),
                    });
                    let mut eb2 = sift_abi::SiftErrBuf::zeroed();
                    let st = sift_rs_f1_unnest_open(
                        ptr::addr_of_mut!(p.u).cast(),
                        spec,
                        ptr::null_mut(),
                        heap,
                        index,
                        stats,
                        star,
                        &mut eb2,
                    );
                    check_host_st(st, &eb2)?;
                    p.u.star = ptr::null_mut();
                    Ok(Box::into_raw(p))
                })();
                mcxt_switch(old);
                out = res?.cast();
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unpar_plan(
    scan: *mut c_void,
    _router: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let p = &*scan.cast::<F1UnPar>();
                let mut r = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .i(2, 9)
                    .p(0, p.heap)
                    .p(1, p.index)
                    .p(2, p.snap)
                    .p(3, p.cx.cast())
                    .p(4, out);
                f1a2_try(3, &mut r)
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel_begin(
    scan: *mut c_void,
    view: *const u64,
    nview: u32,
) {
    unsafe {
        (*scan.cast::<F1UnPar>()).view = if nview > 0 { view.cast() } else { ptr::null() };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unpar_morsel(
    scan: *mut c_void,
    into: *mut c_void,
    _ref_p: *const c_void,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let p = &mut *scan.cast::<F1UnPar>();
                let range = SiftF1RangeC {
                    view: p.view,
                    sb_lo: first,
                    sb_hi: first + n,
                };
                let old = mcxt_switch(p.morsel_cx);
                (*p.u.pipe.cast::<SiftAggPipeHeadC>()).group = into;
                let mut eb2 = sift_abi::SiftErrBuf::zeroed();
                let st = sift_rs_f1_unnest_read(
                    ptr::addr_of_mut!(p.u).cast(),
                    p.heap,
                    p.index,
                    ptr::null_mut(),
                    0,
                    p.snap,
                    ptr::from_ref(&range).cast(),
                    &mut eb2,
                );
                mcxt_switch(old);
                mcxt_reset(p.morsel_cx);
                check_host_st(st, &eb2)
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unpar_end(scan: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut p = Box::from_raw(scan.cast::<F1UnPar>());
                let mut eb2 = sift_abi::SiftErrBuf::zeroed();
                let st = sift_rs_f1_unnest_close(ptr::addr_of_mut!(p.u).cast(), &mut eb2);
                mcxt_delete(p.cx);
                check_host_st(st, &eb2)
            })
        });
    }
}
