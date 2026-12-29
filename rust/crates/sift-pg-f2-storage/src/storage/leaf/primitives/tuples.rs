use core::ffi::c_void;
use sift_abi::handles::Jsonb;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2agg_zone_open(i_0: *mut i64, i_1: *mut i64, i_2: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_agg_shift_ts_safe(i_0: *mut i64, i_1: i64, i_2: *mut i64, s_0: *mut i32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_calendar_unit_name(i_0: i64, s_0: i32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_jsonb_p_33_7(p_0: *mut *mut Jsonb, w_0: *mut u32, b_0: bool);
    pub(super) fn sift_pg_f2agg_numeric_int8(p_0: *mut Jsonb, p_1: *mut core::ffi::c_char, i_0: *mut i64, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_bool_33_7(p_0: *mut Jsonb, p_1: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_text_bytes_equal(w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_leaf_a_strip_relabel(p_0: *mut *mut sift_abi::PgNode);
    pub(super) fn sift_pg_f2agg_is_orclause_40_4(p_0: *mut *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_predicate_implied_by(p_0: *mut sift_abi::PgList, p_1: *mut sift_abi::PgList, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_eval_const_expressions(p_0: *mut *mut sift_abi::PgList, b_0: bool);
    pub(super) fn sift_pg_f2agg_fix_opfuncids(p_0: *mut sift_abi::PgNode);
    #[link_name = "sift_pg_f2agg_equal"]
    pub(super) fn sift_pg_f2agg_equal_41_3(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_node_quiet(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_node_may_raise(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_node_has_exec_param(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_node_alone(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_cells_pgexpr_ok(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_coll_det(w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_contain_var_clause(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_agg_date_in_range(p_0: *mut sift_abi::PgNode, i_0: i64, i_1: i64, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_get_tle_by_resno(p_0: *mut *mut sift_abi::PgList, s_0: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_make_ands_implicit(p_0: *mut *mut sift_abi::handles::Expr);
    pub(super) fn sift_pg_f2agg_search_sys_cache3(w_1: u32, s_0: i32, f_0: *mut f64);
    pub fn sift_pg_f2agg_tuple_desc_attr_42_1(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, s_0: i32, b_0: *mut bool);
}
#[inline]
unsafe fn pg_try_status(err: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
pub(super) unsafe fn sift_pg_f2agg_expr_type(
    p_0: *mut sift_abi::PgNode,
    w_0: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *w_0 = sift_pg_base::pg::server::exprType(p_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_contain_subplans(
    p_0: *mut sift_abi::PgNode,
    b_0: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *b_0 = sift_pg_base::pg::server::contain_subplans(p_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_contain_volatile_functions(
    p_0: *mut sift_abi::PgNode,
    b_0: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *b_0 = sift_pg_base::pg::server::contain_volatile_functions(p_0);
        })
    }
}
