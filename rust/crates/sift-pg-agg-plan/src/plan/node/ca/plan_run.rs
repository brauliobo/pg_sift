use crate::plan::node::ca::*;
unsafe extern "C" {
    pub(super) fn sift_ca_weighted(
        values: *const u64,
        nulls: *const bool,
        num0: i64,
        arg0: *mut c_void,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_keep(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_each(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_paths(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
        arg7: *mut *mut c_void,
        index0: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_ownership(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut c_void,
        index0: i32,
        input_s0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_path_target(
        flag0: *mut bool,
        flag1: *mut bool,
        cost0: *mut f64,
        cost1: *mut f64,
        num0: *mut i64,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
        input_p3: *mut c_void,
        input_p4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_first_path(
        flag0: bool,
        flag1: bool,
        cost0: f64,
        cost1: f64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut c_void,
        index1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_first_plan(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_sortref(
        flag0: *mut bool,
        index0: *mut i32,
        index1: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
        input_p0: *mut c_void,
        input_p1: *mut c_void,
        input_p2: *mut c_void,
        input_s0: i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_gather(
        flag0: bool,
        cost0: *mut f64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_slot(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
        input_p1: *mut c_void,
        input_p2: *mut c_void,
        input_p3: *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_scan(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_rescan(
        flag0: *mut bool,
        num0: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        index0: i32,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_limit(
        arg0: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_window_clause(
        flag0: bool,
        flag1: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        oid1: u32,
        oid2: *mut u32,
        oid3: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_unique(
        flag0: *mut bool,
        arg1: *mut c_void,
        index0: i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_int_const(
        arg1: *mut *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_subquery(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_distinct(
        arg0: *mut c_void,
        arg1: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_row(
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_subscript(
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        index1: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_entry(
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut c_void,
        arg5: *mut *mut c_void,
        index1: i32,
        index2: i32,
        index3: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_build_group_subquery(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_build_unnest_projection(
        s: *mut c_void,
        flag0: bool,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut *mut c_void,
        index1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_group_target(
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        index1: i32,
        oid1: u32,
        input_b2: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_unwrap(arg1: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ca_fold(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        index0: i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_overflow(
        flag0: bool,
        flag1: *mut bool,
        flag2: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_shape(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_state(
        flag0: *mut bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_init(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        index0: i32,
        value0: u64,
        value1: u64,
        value2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_source(
        flag0: bool,
        arg0: *mut c_void,
        index0: i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_child(
        flag0: bool,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_runtime(
        flag0: bool,
        flag1: bool,
        flag2: *mut bool,
        flag3: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_scan_rows(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_scan_arms(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_fetch(
        flag0: bool,
        arg0: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_close(arg0: *mut c_void, index0: i32, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_ca_unnest(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_exact(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_enter(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_route(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        index1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_star(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_batch(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_allowed(
        flag0: *mut bool,
        arg0: *mut c_void,
        oid1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_describe(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_retain(
        flag0: *mut bool,
        flag1: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_lead(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_bounds(
        num0: *mut i64,
        arg0: *mut c_void,
        oid1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_rows(
        flag0: bool,
        flag1: bool,
        arg0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_row_batch(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_star_open(
        arg0: *mut c_void,
        index1: *mut i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_bind_star(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_finish(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_topk(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_estimate(
        arg0: *mut c_void,
        arg1: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_next(
        flag0: *mut bool,
        flag1: bool,
        flag2: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_order(
        flag0: *mut bool,
        flag1: bool,
        flag2: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_fallback(
        arg0: *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_rescan_node(
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_end(
        flag0: bool,
        flag1: bool,
        arg0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_fuse_params(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_explain_info(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_explain_only(
        flag0: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        index1: i32,
        value0: u64,
        value1: u64,
        oid1: u32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_clear(arg0: *mut c_void) -> SiftStatus;
}
