use crate::pg::NodeOpt;
use sift_abi::handles::{SiftDirSnapshot, SiftIndexState, SiftMatchIter, SiftPar, SiftPlan, SiftRanker};
use sift_pg_base::pg::borrow::PgRefOpt;
pub unsafe extern "C" fn sift_state_close(a0: *mut SiftIndexState) {
    unsafe { sift_pg_bm25::eval::sift_state_close(a0.cast()) }
}
use sift_pg_bm25::eval_abi::{CSiftIndexState, CSiftPlan, CSiftQuery, CSiftTidBridge};
pub use sift_pg_bm25::eval_api::{
    sift_dir_export, sift_index_dir_export, sift_iter_begin, sift_iter_next, sift_plan_bind, sift_plan_dir_version,
    sift_plan_docs, sift_plan_est_postings, sift_state_query,
};
pub unsafe extern "C" fn sift_plan_bind_bridge(
    state: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    count: i32,
    flags: i32,
    bridge: *const CSiftTidBridge,
) -> *mut CSiftPlan {
    use sift_pg_base::pg::entry::{CallScope, FromPgSlice, run};
    unsafe {
        run(core::ptr::null_mut(), || {
            let scope = CallScope::default();
            let queries = <&[_]>::from_pg(queries.cast::<&CSiftQuery>(), count, &scope)?;
            Ok(sift_pg_bm25::eval_api::sift_plan_bind_bridge(&mut *state, queries, flags, bridge.as_ref())?)
        })
    }
}
pub unsafe extern "C" fn sift_state_open(
    a0: *mut sift_abi::HostRel,
    a1: *mut sift_abi::HostMemCtx,
) -> *mut SiftIndexState {
    unsafe { sift_pg_bm25::eval_api::sift_state_open(a0, a1).cast() }
}
pub unsafe extern "C" fn sift_state_open_dir(
    a0: *mut sift_abi::HostRel,
    a1: *mut sift_abi::HostMemCtx,
    a2: *const SiftDirSnapshot,
) -> *mut SiftIndexState {
    unsafe { sift_pg_bm25::eval_api::sift_state_open_dir(a0, a1, a2).cast() }
}
pub unsafe extern "C" fn sift_state_open_shared(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
    a2: *const core::ffi::c_void,
) -> *mut core::ffi::c_void {
    unsafe {
        core::ptr::from_mut(sift_pg_bm25::eval_api::sift_state_open_shared(
            &*a0.cast(),
            a1.as_ref(),
            a2.cast::<sift_pg_bm25::eval_abi::CSharedBind>().as_ref(),
        ))
        .cast()
    }
}
pub unsafe extern "C" fn sift_iter_end(a0: *mut SiftMatchIter) {
    unsafe { sift_pg_bm25::iter::sift_iter_end(a0.cast()) }
}
pub unsafe extern "C" fn sift_iter_ranges(
    a0: *mut core::ffi::c_void,
    a1: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *mut u32, *mut u32) -> bool>,
    a2: *mut core::ffi::c_void,
) {
    unsafe { sift_pg_bm25::iter::sift_iter_ranges(a0.cast(), a1, a2) }
}
pub use sift_pg_bm25::parallel::sift_par_estimate;
pub unsafe extern "C" fn sift_par_get_bind(a0: *const SiftPar, a1: *mut usize) -> *const core::ffi::c_void {
    unsafe { sift_pg_bm25::parallel::sift_par_get_bind(a0.cast(), a1) }
}
pub use sift_pg_bm25::parallel::{sift_par_init, sift_par_reinit, sift_par_set_bind};
pub use sift_pg_bm25::pg_b::exports_plan::{
    is_partition, rel_secured, scan_limit, score_exprs, score_outputs, sift_is_score_expr, sift_query_estimate,
    sorted_by_score,
};
pub unsafe extern "C" fn sift_plan_recheck(a0: *mut SiftPlan, a1: *mut sift_abi::handles::Varlena) -> bool {
    unsafe { sift_pg_bm25::phrase_api::sift_plan_recheck(a0.cast(), a1) }
}
pub unsafe extern "C" fn sift_rank_begin(
    a0: *mut core::ffi::c_void,
    a1: i64,
    a2: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *mut sift_abi::ffi::CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    a3: *mut core::ffi::c_void,
) -> *mut core::ffi::c_void {
    unsafe { sift_pg_bm25::rank_api::sift_rank_begin(a0.cast(), a1, a2, a3).cast() }
}
pub unsafe extern "C" fn sift_rank_end(a0: *mut SiftRanker) {
    unsafe { sift_pg_bm25::rank_api::sift_rank_end(a0.cast()) }
}
pub use sift_pg_bm25::rank_api::sift_rank_feedback;
pub unsafe extern "C" fn sift_rank_next(
    a0: *mut SiftRanker,
    a1: *mut sift_abi::ffi::CItemPointerData,
    a2: *mut f32,
) -> bool {
    unsafe { sift_pg_bm25::rank_api::sift_rank_next(a0.cast(), a1, a2) }
}
pub unsafe extern "C" fn sift_rank_ties(a0: *mut core::ffi::c_void) {
    unsafe { sift_pg_bm25::rank_api::sift_rank_ties(&mut *a0.cast()) }
}
pub use sift_pg_bm25::wbind::scoring::sift_shared_dir;
pub unsafe fn sift_plan_set_tidbridge(a0: NodeOpt<'_>, a1: NodeOpt<'_>) {
    unsafe {
        sift_pg_bm25::eval::sift_plan_set_tidbridge(
            &mut *a0.as_ptr().cast(),
            a1.as_ptr().cast::<sift_pg_bm25::eval_abi::CSiftTidBridge>().as_ref(),
        )
    }
}
pub use sift_pg_bm25::phrase_api::sift_plan_recheck_needed;
