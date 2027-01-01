use super::*;
pub unsafe fn sift_rs_f2a_sbld_emit(b: &mut crate::cube::abi::RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        let em_pool =
            &mut *crate::f2::cube::palloc_in(sift_pg_base::pg::context(b.run_cx), size_of::<SiftScopePoolC>(), true)
                .cast::<SiftScopePoolC>();
        let (mut st, mut em_pool_inited) = (ptr::null_mut(), false);
        let res = build_end_emit(b, &mut st, em_pool, &mut em_pool_inited);
        if res.is_err() {
            sift_emit_stream_abort(st.as_mut());
        }
        if em_pool_inited {
            sift_scpool_close(em_pool);
        }
        if res.is_err() {
            sift_scope_build_abort(b);
        }
        res
    }
}
pub unsafe fn sift_rs_f2a_scope_build_end(
    b: &mut crate::cube::abi::RustScopeBuild,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*b).nruns == 0 {
            sift_rs_f2a_sbld_emit(&mut *b)?;
        } else {
            sift_rs_f2a_sbld_runs_end(&mut *b)?;
        }
        let pb = (*b).pool_budget;
        if !pb.is_null() && (&*pb).live_cx == (*b).mcxt {
            (&mut *pb).live_cx = ptr::null_mut();
        }
        sift_f2a_bld_mem_end(&mut *b);
        sift_f2a_bld_stats_copy(b, stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut());
        (*b).closed = true;
        sift_f2a_mcxt_delete((*b).mcxt);
        Ok(())
    }
}
