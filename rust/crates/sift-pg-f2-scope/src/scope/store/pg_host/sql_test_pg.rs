use super::TestArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_pg_scope_test_pg_nargs(
        p_0: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_argisnull(
        p_0: *mut c_void,
        i_0: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_getarg_bool(
        p_0: *mut c_void,
        i_0: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_getarg_int32(
        p_0: *mut c_void,
        i_0: i64,
        i_1: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_getarg_int64(
        p_0: *mut c_void,
        i_0: i64,
        i_1: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_getarg_oid(
        p_0: *mut c_void,
        i_0: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_text_to_cstring(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        i_0: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_value(u_1: u64, u_2: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_scope_test_cstring_get_text_datum(
        p_1: *mut c_void,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_direct_function_call1(
        p_1: *mut c_void,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_cstring_to_text_with_len(
        p_1: *mut c_void,
        i_0: i64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_construct_float8_array(
        p_1: *mut c_void,
        i_0: i64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_construct_array_builtin(
        p_1: *mut c_void,
        i_0: i64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_result_row(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2t_record_result(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_get_call_result_type(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_float8get_datum(
        u_1: *mut u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2t_srf_begin(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2t_srf_put(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_pg_md5_hash(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_rel_must_exist(
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_index_get_relation(
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2s_test_open_share(
        p_0: *mut *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2s_test_lock_sue(u_1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_scope_test_relation_open(
        p_0: *mut *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2t_open_col_index(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_f2t_open_index(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_inspect_expect(
        p_0: *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_get_active_snapshot(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_get_rel_name(
        p_0: *mut *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_partition_compact_opts(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_scope_test_ereport(p_0: *mut c_void, i_0: i64, err: *mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_leaf_calls! {
    fn invoke(op, a: TestArgs, err) match (op, a.u[0]);
        (0, 0) => sift_pg_scope_test_pg_nargs(p[0], u[1] out),
        (0, 1) => sift_pg_scope_test_pg_argisnull(p[0], i[0], u[1] out),
        (0, 2) => sift_pg_scope_test_pg_getarg_bool(p[0], i[0], u[1] out),
        (0, 3) => sift_pg_scope_test_pg_getarg_int32(p[0], i[0], i[1] out),
        (0, 4) => sift_pg_scope_test_pg_getarg_int64(p[0], i[0], i[1] out),
        (0, 5) => sift_pg_scope_test_pg_getarg_oid(p[0], i[0], u[1] out),
        (0, 6) => sift_pg_scope_test_text_to_cstring(p[0], p[1] out, i[0]),
        (1, 0) => sift_pg_scope_test_value(u[1], u[2] out),
        (1, 1) => sift_pg_scope_test_cstring_get_text_datum(p[1], u[2] out),
        (1, 2) => sift_pg_scope_test_direct_function_call1(p[1], u[2] out),
        (1, 3) => sift_pg_scope_test_cstring_to_text_with_len(p[1], i[0], u[2] out),
        (1, 4) => sift_pg_scope_test_construct_float8_array(p[1], i[0], u[2] out),
        (1, 5) => sift_pg_scope_test_construct_array_builtin(p[1], i[0], u[1], u[2] out),
        (1, 6) => sift_pg_scope_test_result_row(p[0], p[1], p[2], u[2] out),
        (1, 7) => sift_pg_scope_test_f2t_record_result(p[0], p[1], p[2], u[2] out),
        (1, 8) => sift_pg_scope_test_get_call_result_type(p[0], p[1], p[2], u[2] out),
        (1, 9) => sift_pg_scope_test_float8get_datum(u[1] out, u[2] out),
        (2, 0) => sift_pg_scope_test_f2t_srf_begin(p[0], p[1] out),
        (2, 1) => sift_pg_scope_test_f2t_srf_put(p[0], p[1], p[2]),
        (2, 2) => sift_pg_scope_test_pg_md5_hash(p[0], p[1], u[1]),
        (2, 3) => sift_pg_scope_test_rel_must_exist(u[1], u[2] out),
        (2, 4) => sift_pg_scope_test_index_get_relation(u[1], u[2] out),
        (2, 5) => sift_pg_scope_test_f2s_test_open_share(p[0] out, u[1]),
        (2, 6) => sift_pg_scope_test_f2s_test_lock_sue(u[1]),
        (2, 7) => sift_pg_scope_test_relation_open(p[0] out, u[1]),
        (2, 8) => sift_pg_scope_test_f2t_open_col_index(p[0], p[1] out, u[1]),
        (2, 9) => sift_pg_scope_test_f2t_open_index(p[0], p[1] out),
        (2, 10) => sift_pg_scope_test_inspect_expect(p[0], u[1]),
        (2, 11) => sift_pg_scope_test_get_active_snapshot(p[0] out),
        (2, 12) => sift_pg_scope_test_get_rel_name(p[0] out, u[1]),
        (2, 13) => sift_pg_scope_test_partition_compact_opts(p[0], p[1], u[1], u[2] out),
        (2, 14) => sift_pg_scope_test_ereport(p[0], i[0]),
}
