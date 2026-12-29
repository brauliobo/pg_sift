use super::*;
pub unsafe fn sift_rs_f2a_sbld_emit(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    output: *mut SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let v = bld_view(&mut *b);
        let em_pool = crate::f2::cube::palloc_in(v.run_cx, size_of::<SiftScopePoolC>(), true)
            .cast::<SiftScopePoolC>();
        let (mut st, mut em_pool_inited) = (ptr::null_mut(), false);
        let status = build_end_emit(b, out, output, &mut st, em_pool, &mut em_pool_inited, err);
        if status.is_ok() {
            if em_pool_inited {
                sift_scpool_close(em_pool);
            }
        } else {
            sift_emit_stream_abort(st);
            if em_pool_inited {
                sift_scpool_close_unwind(&mut *em_pool);
            }
            sift_scope_build_abort(b);
        }
        status
    })
}
pub unsafe fn sift_rs_f2a_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        crate::call_host_ptr(|err| {
            if *v.nruns == 0 {
                crate::status_of(err, sift_rs_f2a_sbld_emit(b, out, sp.output))
            } else {
                crate::status_of(err, sift_rs_f2a_sbld_runs_end(b, out))
            }
        })?;
        let pb = *v.pool_budget_ptr;
        if !pb.is_null() && (*pb).live_cx == v.mcxt {
            (*pb).live_cx = ptr::null_mut();
        }
        sift_f2a_bld_mem_end(b);
        sift_f2a_bld_stats_copy(b, stats);
        *v.closed = true;
        sift_f2a_mcxt_delete(v.mcxt);
        Ok(())
    }
}
