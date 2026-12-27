//! Direct C-ABI exports for `src/agg/pipe.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::star::SIFT_STAR_MAX_KEYS;
use crate::plan::common::write_opt;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::pipe::PIPE_MAX_DIMS;
use sift_agg_vexpr::pipe::PIPE_SERIES_DIM;
use sift_agg_vexpr::pipe::compute_resid_below;
use sift_agg_vexpr::pipe::compute_slot_layout;
use sift_agg_vexpr::pipe::count_active;
use sift_agg_vexpr::pipe::mask_any_active;
use sift_agg_vexpr::pipe::pay_vec_type;
use sift_agg_vexpr::pipe::run_finish;
use sift_agg_vexpr::pipe::run_pipe;
use sift_agg_vexpr::pipe::run_unmatched;
use sift_agg_vexpr::pipe::semi_pass_dim;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_vec::VEC_WORDS;

use super::{PipeBridge, SAGG_ARG_MAX, SAGG_ARG_MIN, agg_is_gen, agg_kind_reads_col, stop_dim_of};

// ============================================================================
// Direct C-ABI exports replacing C functions in `src/agg/pipe.c`
// ============================================================================

/// Direct Rust implementation of `sift_agg_pipe_dim_slot`.
///
/// # Safety
/// `p` must be a valid `CSiftAggPipe` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_dim_slot(
    p: *const CSiftAggPipe,
    dim: c_int,
    pay: c_int,
) -> c_int {
    // SAFETY: caller guarantees `p` is valid and `dim` is in bounds.
    unsafe { (*p).pay_slot[dim as usize] + pay }
}

/// Direct Rust implementation of `sift_agg_pipe_take_emit`.
///
/// # Safety
/// `p`, `emit`, and `emit_arg` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_take_emit(
    p: *mut CSiftAggPipe,
    emit: *mut *const c_void,
    emit_arg: *mut *mut c_void,
) {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        (*p).sink = *emit;
        (*p).sink_arg = *emit_arg;
        *emit = ptr::null();
    }
}

/// Direct Rust implementation of `sift_agg_pipe_semi_reset`.
///
/// # Safety
/// `p` must be a valid `CSiftAggPipe` pointer with `semi_seen` allocated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_semi_reset(p: *mut CSiftAggPipe) {
    // SAFETY: `semi_seen` covers `VEC_WORDS` entries.
    unsafe {
        if !(*p).semi_seen.is_null() {
            ptr::write_bytes((*p).semi_seen, 0, VEC_WORDS);
        }
    }
}

/// Direct Rust implementation of `sift_agg_vec_col`.
///
/// # Safety
/// `spec` must be a valid `CSiftAggSpec` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_col(
    spec: *const CSiftAggSpec,
    v: c_int,
) -> *const CSiftAggCol {
    // SAFETY: `spec` is validated before dereferencing.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return ptr::null();
    };
    if v < 0 {
        return ptr::null();
    }
    let naggs = sp.naggs.max(0) as usize;
    // SAFETY: `sp.agg` covers `naggs` entries.
    let aggs = unsafe { opt_slice(sp.agg, naggs) };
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

/// Direct Rust implementation of `sift_agg_vec_fclause`.
///
/// # Safety
/// `spec` must be a valid `CSiftAggSpec` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_fclause(spec: *const CSiftAggSpec, v: c_int) -> c_int {
    // SAFETY: `spec` is validated before dereferencing.
    let Some(sp) = (unsafe { spec.as_ref() }) else {
        return 0;
    };
    if v < 0 {
        return 0;
    }
    let naggs = sp.naggs.max(0) as usize;
    // SAFETY: `sp.agg` covers `naggs` entries.
    let aggs = unsafe { opt_slice(sp.agg, naggs) };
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

/// Computes `pay_slot`, `nslots`, and `stop_dim` (`sift_agg_pipe_new`).
///
/// # Safety
/// `dim_npay` covers `ndims` entries; `pay_slot_out` covers `PIPE_SERIES_DIM + 1` entries.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_pipe_slot_layout(
    nfact: c_int,
    has_series: bool,
    dim_npay: *const c_int,
    ndims: c_int,
    njoined: c_int,
    has_ext: bool,
    elem_semi: bool,
    nmain: c_int,
    pay_slot_out: *mut c_int,
    nslots_out: *mut c_int,
    stop_dim_out: *mut c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nd = ndims.max(0) as usize;
        let (npay, out) = (
            opt_slice(dim_npay, nd),
            opt_slice_mut(pay_slot_out, PIPE_SERIES_DIM + 1),
        );
        let layout =
            compute_slot_layout(nfact, has_series, npay, njoined, has_ext, elem_semi, nmain);
        out.copy_from_slice(&layout.pay_slot);

        write_opt(nslots_out, layout.nslots);
        write_opt(stop_dim_out, layout.stop_dim);
    }
}

/// Computes `resid_below[0..stop_dim]` (`resid_levels`).
///
/// # Safety
/// `dim_modes`, `cond_dims`, and `out_below` cover their declared lengths.
pub unsafe fn sift_rs_pipe_resid_below(
    stop_dim: c_int,
    dim_modes: *const c_int,
    cond_dims: *const c_int,
    nconds: c_int,
    out_below: *mut c_int,
) {
    let nd = (stop_dim.max(0) as usize).min(PIPE_MAX_DIMS);
    let nc = nconds.max(0) as usize;
    // SAFETY: caller guarantees valid slice bounds.
    let (modes, cdims, dst) = unsafe {
        (
            opt_slice(dim_modes, nd),
            opt_slice(cond_dims, nc),
            opt_slice_mut(out_below, nd),
        )
    };
    let below = compute_resid_below(nd, modes, cdims);
    dst.copy_from_slice(&below[..nd]);
}

/// Returns payload `SiftVecType` (`sift_agg_pipe_new`).
pub fn sift_rs_pipe_pay_vec_type(is_native: bool, agg_class: c_int) -> u32 {
    pay_vec_type(is_native, agg_class)
}

/// Returns `pass_dim` update for `sift_agg_pipe_semi`.
pub fn sift_rs_pipe_semi_pass_dim(
    nmain: c_int,
    has_last: bool,
    last_mode: c_int,
    cur_pass_dim: c_int,
) -> c_int {
    semi_pass_dim(nmain, has_last.then_some(last_mode), cur_pass_dim)
}

/// Counts active rows in `mask` for `n_raw` rows and writes `all_active_out`.
///
/// # Safety
/// `mask` covers `VEC_WORDS`.
pub unsafe fn sift_rs_pipe_count_active(
    mask: *const u64,
    n_raw: u16,
    all_active_out: *mut bool,
) -> u16 {
    // SAFETY: `mask` covers `VEC_WORDS`.
    let m = unsafe { opt_slice(mask, VEC_WORDS) };
    let (active, all) = count_active(m, n_raw);
    // SAFETY: `all_active_out` is valid when non-null.
    unsafe { write_opt(all_active_out, all) };
    active
}

/// Returns whether `bits & mask` has any set bit in `n_raw` rows.
///
/// # Safety
/// `bits` and `mask` cover `VEC_WORDS`.
pub unsafe fn sift_rs_pipe_mask_any_active(bits: *const u64, mask: *const u64, n_raw: u16) -> bool {
    // SAFETY: both pointers cover `VEC_WORDS`.
    let (b, m) = unsafe { (opt_slice(bits, VEC_WORDS), opt_slice(mask, VEC_WORDS)) };
    mask_any_active(b, m, n_raw)
}

/// Thread-safe pure pipeline run for cloned compute-thread pipes (ZERO `PG_TRY`).
///
/// # Safety
/// `pipe`, `fact`, and `bs` are valid for the duration of the call.
pub unsafe extern "C" fn sift_rs_pipe_run_pure(
    pipe: *mut CSiftAggPipe,
    fact: *const c_void,
    bs: *mut c_void,
) {
    let mut host = PipeBridge::new(pipe, false);
    let _ = run_pipe(&mut host, fact as usize, bs as usize);
}

/// PG main-thread pipeline run (`sift_agg_pipe_run`).
///
/// # Safety
/// `pipe`, `fact`, `bs` satisfy C-ABI contracts.
pub unsafe fn sift_rs_pipe_run_pg(
    pipe: *mut CSiftAggPipe,
    fact: *const c_void,
    bs: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut host = PipeBridge::new(pipe, true);
    run_pipe(&mut host, fact as usize, bs as usize)
}

/// PG main-thread unmatched dimension run (`sift_agg_pipe_unmatched`).
///
/// # Safety
/// `pipe`, `dim`, and `err` satisfy C-ABI contracts.
pub unsafe fn sift_rs_pipe_unmatched(
    pipe: *mut CSiftAggPipe,
    d: c_int,
    dim: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut host = PipeBridge::new(pipe, true);
            run_unmatched(&mut host, d.max(0) as usize, dim as usize)
        })
    }
}

/// PG main-thread pipeline finish (`sift_agg_pipe_finish`).
///
/// # Safety
/// `pipe` and `err` satisfy C-ABI contracts.
pub unsafe extern "C" fn sift_rs_pipe_finish(
    pipe: *mut CSiftAggPipe,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut host = PipeBridge::new(pipe, true);
            run_finish(&mut host)
        })
    }
}

/// Checks if a `CSiftAggPipe` is eligible for pure compute-thread execution (no PG ops).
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

/// Returns whether `p` should take the lock-free pure compute path (`sift_agg_pipe_run`).
///
/// # Safety
/// `p` must be a valid `CSiftAggPipe` pointer.
pub unsafe extern "C" fn sift_rs_pipe_is_pure(
    p: *const CSiftAggPipe,
    no_gate: *const c_void,
) -> bool {
    // SAFETY: `p` is null-checked.
    unsafe { p.as_ref() }.is_some_and(|pr| pipe_is_pure(pr, no_gate))
}
