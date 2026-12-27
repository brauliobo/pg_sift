/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_set_tidbridge(
    a0: *mut core::ffi::c_void,
    a1: *const core::ffi::c_void,
) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval::sift_plan_set_tidbridge(a0.cast(), a1.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_state_close(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval::sift_state_close(a0.cast()) }
}
pub use sift_pg_bm25::eval_api::sift_dir_export;
pub use sift_pg_bm25::eval_api::sift_index_dir_export;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_iter_begin(a0: *mut core::ffi::c_void) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_iter_begin(a0.cast()).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_iter_next(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_pg_bm25::eval_abi::CSiftPageMatch,
) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_iter_next(a0.cast(), a1) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_bind(
    a0: *mut core::ffi::c_void,
    a1: *mut *mut core::ffi::c_void,
    a2: core::ffi::c_int,
    a3: core::ffi::c_int,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_plan_bind(a0.cast(), a1.cast(), a2, a3).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_bind_bridge(
    a0: *mut core::ffi::c_void,
    a1: *mut *mut core::ffi::c_void,
    a2: core::ffi::c_int,
    a3: core::ffi::c_int,
    a4: *const core::ffi::c_void,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_bm25::eval_api::sift_plan_bind_bridge(a0.cast(), a1.cast(), a2, a3, a4.cast())
            .cast()
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_dir_version(a0: *const core::ffi::c_void) -> u32 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_plan_dir_version(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_docs(a0: *const core::ffi::c_void) -> f64 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_plan_docs(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_est_postings(a0: *const core::ffi::c_void) -> f64 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_plan_est_postings(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_state_open(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_state_open(a0.cast(), a1).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_state_open_dir(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
    a2: *const core::ffi::c_void,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_state_open_dir(a0.cast(), a1, a2).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_state_open_shared(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
    a2: *const core::ffi::c_void,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_state_open_shared(a0.cast(), a1, a2).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_state_query(
    a0: *mut core::ffi::c_void,
    a1: *const core::ffi::c_char,
    a2: core::ffi::c_int,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::eval_api::sift_state_query(a0.cast(), a1, a2).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_iter_end(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::iter::sift_iter_end(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_iter_ranges(
    a0: *mut core::ffi::c_void,
    a1: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *mut u32, *mut u32) -> bool>,
    a2: *mut core::ffi::c_void,
) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::iter::sift_iter_ranges(a0.cast(), a1, a2) }
}
pub use sift_pg_bm25::par_api::sift_par_estimate;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_par_get_bind(
    a0: *const core::ffi::c_void,
    a1: *mut usize,
) -> *const core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::par_api::sift_par_get_bind(a0.cast(), a1) }
}
pub use sift_pg_bm25::par_api::sift_par_init;
pub use sift_pg_bm25::par_api::sift_par_reinit;
pub use sift_pg_bm25::par_api::sift_par_set_bind;
pub use sift_pg_bm25::pg_b::exports_plan::is_partition;
pub use sift_pg_bm25::pg_b::exports_plan::rel_secured;
pub use sift_pg_bm25::pg_b::exports_plan::scan_limit;
pub use sift_pg_bm25::pg_b::exports_plan::score_exprs;
pub use sift_pg_bm25::pg_b::exports_plan::score_outputs;
pub use sift_pg_bm25::pg_b::exports_plan::sift_is_score_expr;
pub use sift_pg_bm25::pg_b::exports_plan::sift_match_clause;
pub use sift_pg_bm25::pg_b::exports_plan::sift_query_estimate;
pub use sift_pg_bm25::pg_b::exports_plan::sorted_by_score;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_recheck(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::phrase_api::sift_plan_recheck(a0.cast(), a1) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_plan_recheck_needed(a0: *const core::ffi::c_void) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::phrase_api::sift_plan_recheck_needed(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rank_begin(
    a0: *mut core::ffi::c_void,
    a1: i64,
    a2: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *mut sift_abi::ffi::CItemPointerData,
            bool,
            *mut *mut core::ffi::c_void,
        ) -> bool,
    >,
    a3: *mut core::ffi::c_void,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::rank_api::sift_rank_begin(a0.cast(), a1, a2, a3).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rank_end(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::rank_api::sift_rank_end(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rank_feedback(a0: *mut core::ffi::c_void, a1: i64, a2: i64, a3: i64) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::rank_api::sift_rank_feedback(a0.cast(), a1, a2, a3) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rank_next(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::ffi::CItemPointerData,
    a2: *mut f32,
) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::rank_api::sift_rank_next(a0.cast(), a1, a2) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rank_ties(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_bm25::rank_api::sift_rank_ties(a0.cast()) }
}
pub use sift_pg_bm25::wbind::scoring::sift_shared_dir;
