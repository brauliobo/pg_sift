use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_maint_push_active_snapshot(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_pop_active_snapshot(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_storage_failed(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_rescan_db(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_relation_close(
        p_0: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_index_close(
        p_0: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_require_writable(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_derived_step(
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_derived_reclaim(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_storage_step(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_try_relation_open(
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_rel_must_exist(
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maintain_f2(
        p_0: *mut c_void,
        i_1: *mut i64,
        i_2: *mut i64,
        u_1: *mut u64,
        u_2: u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_merge_locked(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_meta_peek_format(
        p_0: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_maint_step_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_guc_malloc(
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_strcmp(u_1: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_index_get_relation(
        i_1: i64,
        u_1: u64,
        u_2: *mut u64,
        u_3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_rescan_database(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_pacer_tier(
        p_0: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_prev_utility(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_prev_utility_4_3(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_cast_node(
        p_0: *mut c_void,
        u_1: *mut u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_run(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_step_failed(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_wake_here(
        p_0: *mut c_void,
        i_1: i64,
        u_1: u64,
        u_2: u64,
        u_3: u64,
        u_4: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_rs_maint_vaccleanup_body_cb(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        i_2: i64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_api_check_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        i_2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_tuplestore_putvalues(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_api_check_desc_5_2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_api_am_by_oid(
        i_1: *mut i64,
        u_0: *mut u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_result_row(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_cstring_to_text(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_may_inspect_rel(
        u_0: *mut u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_pstrdup(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_unpack_sql_state(
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
