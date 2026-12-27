use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2agg_mem_allocset_create(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_allocset_exact_create(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_alloc_set_context_create_internal(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_cache_create_context(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_cache_create_context_in(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_init(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_0: i32,
        s_1: i32,
        s_2: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_end(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_would_exceed(
        p_0: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_alloc(
        p_0: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_pressure(
        p_0: *mut c_void,
        w_0: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_used(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_budget_bytes(
        u_0: *mut u64,
        s_0: i32,
        s_1: i32,
        s_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_init_sub(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_init_3_8(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_end_3_9(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_mem_init_sub_3_10(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_length(
        p_0: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_nth(
        p_0: *mut *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_nth_int(
        p_0: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_nth_oid(
        p_0: *mut c_void,
        w_0: *mut u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_free(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_lappend(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_lappend_oid(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_lappend_int(
        p_0: *mut *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_append_unique_ptr(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_append_unique_oid(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_concat_copy(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_member(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_oid_is_valid(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_list_make1(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_lappend_int_10_14(
        p_0: *mut *mut c_void,
        i_0: i64,
        i_1: i64,
        s_0: i32,
        s_1: i32,
        s_2: i32,
        s_3: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_is_member(
        p_0: *mut c_void,
        s_0: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_free(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_copy(p_0: *mut *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_del_member(
        p_0: *mut *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_equal(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_next_member(
        p_0: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_is_empty(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_bms_singleton_member(
        p_0: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_pull_varattnos(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_pull_var_clause(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_str_val(p_0: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_int_val(
        p_0: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_pstrdup(p_0: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_string(
        p_0: *mut *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_copy_object(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_equal(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_pg_strcasecmp(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_bool_const(
        p_0: *mut *mut c_void,
        b_0: bool,
        b_1: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_null_const(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_const(
        p_0: *mut *mut c_void,
        u_0: u64,
        w_1: u32,
        w_2: u32,
        s_0: i32,
        s_1: i32,
        b_0: bool,
        b_1: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_func_expr(
        p_0: *mut *mut c_void,
        w_1: u32,
        w_2: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_relabel_type(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_table_open(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_index_open(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relation_open(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_try_relation_open(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_try_index_open(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_try_index_open_nowait(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_table_close(
        p_0: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_index_close(
        p_0: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relation_close(
        p_0: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_try_index_open_nowait_20_9(
        p_0: *mut *mut c_void,
        w_1: u32,
        s_0: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relation_get_descr(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        u_0: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        w_3: *mut u32,
        w_4: *mut u32,
        w_5: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        b_3: *mut bool,
        b_4: *mut bool,
        f_0: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_catalog(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relation_get_descr_21_2(
        p_0: *mut c_void,
        s_0: i32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_rd_index(
        p_0: *mut c_void,
        s_0: i32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_get_rel_name(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relid_relam(
        w_0: *mut u32,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_oid_is_valid_21_6(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_get_atttype(
        w_0: *mut u32,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_pgstat_count_index_scan(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_tuple_desc_attr(
        p_0: *mut *mut c_void,
        w_0: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_relation_get_index_list(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_f2_store_open(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        w_0: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
