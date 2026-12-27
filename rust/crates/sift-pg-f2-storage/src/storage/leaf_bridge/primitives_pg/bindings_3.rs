use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2agg_zone_open(
        i_0: *mut i64,
        i_1: *mut i64,
        i_2: *mut i64,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_shift_ts_safe(
        i_0: *mut i64,
        i_1: i64,
        i_2: *mut i64,
        s_0: *mut i32,
        s_1: i32,
        s_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_calendar_unit_name(
        i_0: i64,
        s_0: i32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_datum_get_jsonb_p_33_7(
        p_0: *mut *mut c_void,
        w_0: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_numeric_int8(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: *mut i64,
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_datum_get_bool_33_7(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_datum_get_bool_33_8(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_collation_deterministic(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_collate_is_c(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_ctype_is_c(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_collation_ascii_lower(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_str_tolower(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        w_2: u32,
        w_3: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_text_bytes_equal(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_is_orclause(
        p_0: *mut *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_is_orclause_40_1(
        p_0: *mut *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_leaf_a_strip_relabel(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_expr_type(
        p_0: *mut c_void,
        w_0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_is_orclause_40_4(
        p_0: *mut *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_predicate_implied_by(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_eval_const_expressions(
        p_0: *mut *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_fix_opfuncids(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_f2agg_equal_41_3(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_node_quiet(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_node_may_raise(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_node_has_exec_param(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_node_alone(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_cells_pgexpr_ok(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_contain_subplans(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_contain_volatile_functions(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_coll_det(
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_contain_var_clause(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_agg_date_in_range(
        p_0: *mut c_void,
        i_0: i64,
        i_1: i64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_get_tle_by_resno(
        p_0: *mut *mut c_void,
        s_0: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_make_ands_implicit(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_search_sys_cache3(
        w_1: u32,
        s_0: i32,
        f_0: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2agg_tuple_desc_attr_42_1(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_0: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
