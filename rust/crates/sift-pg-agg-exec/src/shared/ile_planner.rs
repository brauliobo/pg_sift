use super::*;
unsafe extern "C" {
    pub(super) fn sift_ile_operators(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_populated(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_notnull(
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_indexes(
        arg1: u64,
        arg2: u64,
        arg3: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_regex(
        arg1: *mut c_void,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_subtransaction(
        arg1: u64,
        arg2: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_relation(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_catalog_check(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_children(arg1: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_rls(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_setting(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_body(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_predicate(
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_raises(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: *mut c_void,
        arg6: *mut c_void,
        arg7: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_opcode(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_opfamily_member(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_path_cost(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_set_cost(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_cost_params(out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_index_info(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_rel_info(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_rel_paths(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_planner(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_rte(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_selectivity(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_dict_cost(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_distinct(
        root: *mut c_void,
        expr: *mut c_void,
        require_stats: bool,
        allow_default: bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_match(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_excess(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_page_cost(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_source_cost(
        arg0: u64,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_sources(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_source(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_path(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: *mut c_void,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_worker_count(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_custom_scan(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: u64,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_may_raise(
        arg1: *mut c_void,
        arg2: u64,
        arg3: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_callback(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_private(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_eligible(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_checked(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: u64,
        arg4: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_scan_cost(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_join_path(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        arg7: u64,
        arg8: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_json(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_upper(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        arg7: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_jsonpath(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_json_literal(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_json_value(
        arg0: *mut c_void,
        arg1: u64,
        arg2: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_json_key(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_json_vars(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_array_items(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_array(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_param(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_map(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_compare(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_step(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_timestamp(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_transitions(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_literal(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_bytes(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_packed(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_const_info(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_hash(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_int_key(arg0: u64, arg1: u64, out: *mut u64) -> SiftStatus;
}
