use crate::pg::NodeOpt;
use crate::plan::fields::pg_safe_fns;
use sift_pg_base::pg::borrow::PgRefOpt;
pub use sift_pg_bm25::eval::sift_state_close;
pub use sift_pg_bm25::eval_api::{
    sift_dir_export, sift_index_dir_export, sift_iter_begin, sift_iter_next, sift_plan_bind, sift_plan_bind_bridge,
    sift_plan_dir_version, sift_plan_docs, sift_plan_est_postings, sift_state_open, sift_state_open_dir,
    sift_state_query,
};
pub use sift_pg_bm25::iter::{sift_iter_end, sift_iter_ranges};
pub use sift_pg_bm25::parallel::{
    sift_par_estimate, sift_par_get_bind, sift_par_init, sift_par_reinit, sift_par_set_bind,
};
pub use sift_pg_bm25::pg_b::exports_plan::{
    is_partition, rel_secured, scan_limit, score_exprs, score_outputs, sift_is_score_expr, sift_query_estimate,
    sorted_by_score,
};
pub use sift_pg_bm25::phrase_api::{sift_plan_recheck, sift_plan_recheck_needed};
pub use sift_pg_bm25::rank_api::{sift_rank_begin, sift_rank_end, sift_rank_feedback, sift_rank_next};
pub use sift_pg_bm25::wbind::scoring::sift_shared_dir;

#[inline]
pub(crate) unsafe fn opt_ref<'a, T, U>(p: *const T) -> Option<&'a U> {
    unsafe { p.cast::<U>().as_ref() }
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
pub unsafe extern "C" fn sift_rank_ties(a0: *mut sift_pg_bm25::rank_abi::RankHandle<'_>) {
    unsafe { sift_pg_bm25::rank_api::sift_rank_ties(&mut *a0) }
}

pg_safe_fns! {
    pub fn sift_plan_set_tidbridge(a0: NodeOpt<'_>, a1: NodeOpt<'_>) =>
        sift_pg_bm25::eval::sift_plan_set_tidbridge(
            &mut *a0.as_ptr().cast(),
            a1.as_ptr().cast::<sift_pg_bm25::eval_abi::CSiftTidBridge>().as_ref(),
        );
}
