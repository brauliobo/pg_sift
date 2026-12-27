use super::{PipeBridge, SAGG_ARG_MAX, SAGG_ARG_MIN, agg_is_gen, agg_kind_reads_col, stop_dim_of};
use crate::guard::opt_slice;
use crate::plan::abi::star::SIFT_STAR_MAX_KEYS;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::pipe::{PIPE_MAX_DIMS, run_finish, run_pipe};
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_vec::VEC_WORDS;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_dim_slot(
    p: *const CSiftAggPipe,
    dim: c_int,
    pay: c_int,
) -> c_int {
    unsafe { (*p).pay_slot[dim as usize] + pay }
}
pub unsafe extern "C" fn sift_agg_pipe_take_emit(
    p: *mut CSiftAggPipe,
    emit: *mut *const c_void,
    emit_arg: *mut *mut c_void,
) {
    unsafe {
        (*p).sink = *emit;
        (*p).sink_arg = *emit_arg;
        *emit = ptr::null();
    }
}
pub unsafe extern "C" fn sift_agg_pipe_semi_reset(p: *mut CSiftAggPipe) {
    unsafe {
        if !(*p).semi_seen.is_null() {
            ptr::write_bytes((*p).semi_seen, 0, VEC_WORDS);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_col(
    spec: *const CSiftAggSpec,
    v: c_int,
) -> *const CSiftAggCol {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return ptr::null();
        };
        if v < 0 {
            return ptr::null();
        }
        let naggs = sp.naggs.max(0) as usize;
        let aggs = opt_slice(sp.agg, naggs);
        let vi = v as usize;
        if vi < naggs {
            let a = &aggs[vi];
            return if agg_kind_reads_col(a.kind) && (!agg_is_gen(a.kind) || a.arg.typid != 0) {
                &raw const a.arg
            } else {
                ptr::null()
            };
        }
        if vi < 2 * naggs {
            let a = &aggs[vi - naggs];
            return if a.kind == SAGG_ARG_MAX
                || a.kind == SAGG_ARG_MIN
                || (agg_is_gen(a.kind) && a.arg2.typid != 0)
            {
                &raw const a.arg2
            } else {
                ptr::null()
            };
        }
        let mut cur = 2 * sp.naggs;
        for a in aggs {
            if v >= cur && v < cur + a.nxcols {
                let c = (v - cur) as usize;
                return if c < a.xcol.len() {
                    &raw const a.xcol[c]
                } else {
                    ptr::null()
                };
            }
            cur += a.nxcols;
        }
        let fi = (v - cur) as usize;
        if fi < sp.fcol.len() {
            &raw const sp.fcol[fi]
        } else {
            ptr::null()
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_fclause(spec: *const CSiftAggSpec, v: c_int) -> c_int {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return 0;
        };
        if v < 0 {
            return 0;
        }
        let naggs = sp.naggs.max(0) as usize;
        let aggs = opt_slice(sp.agg, naggs);
        let vi = v as usize;
        if vi < naggs {
            return aggs[vi].fclause;
        }
        if vi < 2 * naggs {
            return aggs[vi - naggs].fclause;
        }
        let mut cur = 2 * sp.naggs;
        for a in aggs {
            if v >= cur && v < cur + a.nxcols {
                return a.fclause;
            }
            cur += a.nxcols;
        }
        0
    }
}
pub unsafe extern "C" fn sift_rs_pipe_run_pure(
    pipe: *mut CSiftAggPipe,
    fact: *const c_void,
    bs: *mut c_void,
) {
    let mut host = PipeBridge::new(pipe, false);
    let _ = run_pipe(&mut host, fact as usize, bs as usize);
}
pub unsafe fn sift_rs_pipe_run_pg(
    pipe: *mut CSiftAggPipe,
    fact: *const c_void,
    bs: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut host = PipeBridge::new(pipe, true);
    run_pipe(&mut host, fact as usize, bs as usize)
}
pub unsafe fn sift_rs_pipe_finish(pipe: *mut CSiftAggPipe, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut host = PipeBridge::new(pipe, true);
            run_finish(&mut host)
        })
    }
}
#[inline]
pub fn pipe_is_pure(p: &CSiftAggPipe, no_gate_ptr: *const c_void) -> bool {
    if p.sink.is_null()
        || !p.group.is_null()
        || !p.rows.is_null()
        || !p.resid.is_null()
        || p.njoined > 0
        || !p.series_lo.is_null()
        || !ptr::eq(p.gate.cast::<c_void>(), no_gate_ptr)
    {
        return false;
    }
    let sd = stop_dim_of(p);
    for d in 0..sd.min(PIPE_MAX_DIMS) {
        for k in 0..SIFT_STAR_MAX_KEYS {
            if !p.kexpr[d][k].is_null() {
                return false;
            }
        }
    }
    true
}
pub unsafe fn sift_rs_pipe_is_pure(p: *const CSiftAggPipe, no_gate: *const c_void) -> bool {
    unsafe { p.as_ref() }.is_some_and(|pr| pipe_is_pure(pr, no_gate))
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_node_pipe_exports: sift_pg_base::FnTable<3> =
    sift_pg_base::FnTable([
        sift_agg_pipe_semi_reset as *const ::core::ffi::c_void,
        sift_agg_pipe_take_emit as *const ::core::ffi::c_void,
        sift_agg_vec_fclause as *const ::core::ffi::c_void,
    ]);
