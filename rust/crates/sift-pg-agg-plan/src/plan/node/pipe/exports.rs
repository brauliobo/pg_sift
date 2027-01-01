use super::CSiftStarDim;
use super::{PipeBridge, SAGG_ARG_MAX, SAGG_ARG_MIN, agg_is_gen, agg_kind_reads_col, stop_dim_of};
use crate::plan::abi::star::SIFT_STAR_MAX_KEYS;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_vexpr::pipe::{PIPE_MAX_DIMS, run_finish, run_pipe, run_unmatched};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_exec::pipe::exec::PipeInput;
use sift_pg_base::pg::borrow::PgRef;
use sift_vec::VEC_WORDS;
pub unsafe extern "C" fn sift_agg_pipe_dim_slot(p: *const CSiftAggPipe, dim: c_int, pay: c_int) -> c_int {
    unsafe { (&*p).pay_slot[dim as usize] + pay }
}
pub unsafe extern "C" fn sift_agg_pipe_take_emit(
    p: *mut CSiftAggPipe,
    emit: *mut *const c_void,
    emit_arg: *mut *mut c_void,
) {
    unsafe {
        let p = &mut *p;
        p.sink = *emit;
        p.sink_arg = *emit_arg;
        *emit = ptr::null();
    }
}
pub unsafe extern "C" fn sift_agg_pipe_semi_reset(p: *mut CSiftAggPipe) {
    unsafe {
        let seen = (&*p).semi_seen;
        if !seen.is_null() {
            sift_pg_base::guard::opt_slice_mut(seen, VEC_WORDS).fill(0);
        }
    }
}
pub unsafe extern "C" fn sift_agg_vec_col(spec: *const CSiftAggSpec, v: c_int) -> *const CSiftAggCol {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return ptr::null();
        };
        if v < 0 {
            return ptr::null();
        }
        let naggs = sp.calls.len();
        let aggs = &sp.calls[..naggs];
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
            return if a.kind == SAGG_ARG_MAX || a.kind == SAGG_ARG_MIN || (agg_is_gen(a.kind) && a.arg2.typid != 0) {
                &raw const a.arg2
            } else {
                ptr::null()
            };
        }
        let mut cur = 2 * sp.calls.count();
        for a in aggs {
            if v >= cur && v < cur + a.nxcols {
                let c = (v - cur) as usize;
                return if c < a.xcol.len() { &raw const a.xcol[c] } else { ptr::null() };
            }
            cur += a.nxcols;
        }
        let fi = (v - cur) as usize;
        if fi < sp.fcol.len() { &raw const sp.fcol[fi] } else { ptr::null() }
    }
}
pub unsafe extern "C" fn sift_agg_vec_fclause(spec: *const CSiftAggSpec, v: c_int) -> c_int {
    unsafe {
        let Some(sp) = spec.as_ref() else {
            return 0;
        };
        if v < 0 {
            return 0;
        }
        let naggs = sp.calls.len();
        let aggs = &sp.calls[..naggs];
        let vi = v as usize;
        if vi < naggs {
            return aggs[vi].fclause;
        }
        if vi < 2 * naggs {
            return aggs[vi - naggs].fclause;
        }
        let mut cur = 2 * sp.calls.count();
        for a in aggs {
            if v >= cur && v < cur + a.nxcols {
                return a.fclause;
            }
            cur += a.nxcols;
        }
        0
    }
}
pub fn pipe_run_host(input: PipeInput<'_>, pure: bool) -> Result<(), SiftError> {
    let host = &mut PipeBridge::new(input.pipe, !pure);
    if input.fact.len() != host.p().nfact.max(0) as usize {
        return Err(SiftError::invariant("pipe fact width mismatch"));
    }
    run_pipe(host, (input.fact, input.selection))
}
pub fn pipe_run_host_finish(pipe: PgRef<'_, CSiftAggPipe>) -> Result<(), SiftError> {
    run_finish(&mut PipeBridge::new(pipe, true))
}
pub fn pipe_run_host_unmatched(
    pipe: PgRef<'_, CSiftAggPipe>,
    d: usize,
    dim: PgRef<'_, CSiftStarDim>,
) -> Result<(), SiftError> {
    run_unmatched(&mut PipeBridge::new(pipe, true), d, dim)
}
#[inline]
pub fn pipe_is_pure(pipe: PgRef<'_, CSiftAggPipe>, no_gate: bool) -> bool {
    let p = unsafe { &*pipe.as_ptr() };
    if p.sink.is_null()
        || !p.group.is_null()
        || !p.rows.is_null()
        || !p.resid.is_null()
        || p.njoined > 0
        || !p.series_lo.is_null()
        || !no_gate
    {
        return false;
    }
    let sd = stop_dim_of(pipe);
    for d in 0..sd.min(PIPE_MAX_DIMS) {
        for k in 0..SIFT_STAR_MAX_KEYS {
            if !p.kexpr[d][k].is_null() {
                return false;
            }
        }
    }
    true
}
