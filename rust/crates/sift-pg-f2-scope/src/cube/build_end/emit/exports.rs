//! Split submodule of `emit`.

use super::*;

/// FFI entrypoint for `sift_sbld_emit`.
///
/// # Safety
/// `b` must be valid; `out` and `output` may be null.
pub unsafe fn sift_rs_f2a_sbld_emit(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    output: *mut SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let v = unsafe { bld_view(b) };
    let em_pool =
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { crate::f2::cube::palloc_in(v.run_cx, size_of::<SiftScopePoolC>(), true) }
            .cast::<SiftScopePoolC>();
    let mut st = ptr::null_mut();
    let mut em_pool_inited = false;
    // SAFETY: runs full streaming emit; aborts cleanly on any error.
    let status =
        unsafe { build_end_emit(b, out, output, &mut st, em_pool, &mut em_pool_inited, err) };
    if status.is_ok() {
        if em_pool_inited {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_scpool_close(em_pool) };
        }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_emit_stream_abort(st);
            if em_pool_inited {
                sift_scpool_close_unwind(em_pool);
            }
            sift_scope_build_abort(b);
        }
    }
    status
}

/// FFI entrypoint for `sift_scope_build_end`.
///
/// # Safety
/// `b` must be valid; `out` and `stats` may be null.
pub unsafe fn sift_rs_f2a_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(if unsafe { *v.nruns == 0 } {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_emit(b, out, sp.output, err) }
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_runs_end(b, out, err) }
    });
    // SAFETY: detaches pool budget, ends memory tracker, copies stats, and deletes `b->mcxt`.
    unsafe {
        let pb = *v.pool_budget_ptr;
        if !pb.is_null() && (*pb).live_cx == v.mcxt {
            (*pb).live_cx = ptr::null_mut();
        }
        sift_f2a_bld_mem_end(b);
        sift_f2a_bld_stats_copy(b, stats);
        *v.closed = true;
        sift_f2a_mcxt_delete(v.mcxt);
    }
    SiftStatus::Ok
}
