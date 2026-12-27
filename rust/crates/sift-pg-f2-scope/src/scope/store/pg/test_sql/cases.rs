use crate::scope::store::pg::TestArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_leaf_calls! {
    slots p: *mut c_void = [p_0, p_1, p_2, _p_3, _p_4, _p_5, _p_6, _p_7, _p_8, _p_9];
    slots u: u64 = [_u_0, u_1, u_2, _u_3, _u_4, _u_5, _u_6, _u_7];
    slots i: i64 = [i_0, i_1, _i_2, _i_3];
    fn invoke(op, a: TestArgs, err) match (op, a.u[0]);
        (0, 0) => sift_pg_scope_test_pg_nargs(p_0, u_1 out),
        (0, 1) => sift_pg_scope_test_pg_argisnull(p_0, i_0, u_1 out),
        (0, 2) => sift_pg_scope_test_pg_getarg_bool(p_0, i_0, u_1 out),
        (0, 3) => sift_pg_scope_test_pg_getarg_int32(p_0, i_0, i_1 out),
        (0, 4) => sift_pg_scope_test_pg_getarg_int64(p_0, i_0, i_1 out),
        (0, 5) => sift_pg_scope_test_pg_getarg_oid(p_0, i_0, u_1 out),
        (0, 6) => sift_pg_scope_test_text_to_cstring(p_0, p_1 out, i_0),
        (1, 0) => sift_pg_scope_test_value(u_1, u_2 out),
        (1, 1) => sift_pg_scope_test_cstring_get_text_datum(p_1, u_2 out),
        (1, 2) => sift_pg_scope_test_direct_function_call1(p_1, u_2 out),
        (1, 3) => sift_pg_scope_test_cstring_to_text_with_len(p_1, i_0, u_2 out),
        (1, 4) => sift_pg_scope_test_construct_float8_array(p_1, i_0, u_2 out),
        (1, 5) => sift_pg_scope_test_construct_array_builtin(p_1, i_0, u_1, u_2 out),
        (1, 6) => sift_pg_scope_test_result_row(p_0, p_1, p_2, u_2 out),
        (1, 7) => sift_pg_scope_test_f2t_record_result(p_0, p_1, p_2, u_2 out),
        (1, 8) => sift_pg_scope_test_get_call_result_type(p_0, p_1, p_2, u_2 out),
        (1, 9) => sift_pg_scope_test_float8get_datum(u_1 out, u_2 out),
        (2, 0) => sift_pg_scope_test_f2t_srf_begin(p_0, p_1 out),
        (2, 1) => sift_pg_scope_test_f2t_srf_put(p_0, p_1, p_2),
        (2, 2) => sift_pg_scope_test_pg_md5_hash(p_0, p_1, u_1),
        (2, 3) => sift_pg_scope_test_rel_must_exist(u_1, u_2 out),
        (2, 4) => sift_pg_scope_test_index_get_relation(u_1, u_2 out),
        (2, 5) => sift_pg_scope_test_f2s_test_open_share(p_0 out, u_1),
        (2, 6) => sift_pg_scope_test_f2s_test_lock_sue(u_1),
        (2, 7) => sift_pg_scope_test_relation_open(p_0 out, u_1),
        (2, 8) => sift_pg_scope_test_f2t_open_col_index(p_0, p_1 out, u_1),
        (2, 9) => sift_pg_scope_test_f2t_open_index(p_0, p_1 out),
        (2, 10) => sift_pg_scope_test_inspect_expect(p_0, u_1),
        (2, 11) => sift_pg_scope_test_get_active_snapshot(p_0 out),
        (2, 12) => sift_pg_scope_test_get_rel_name(p_0 out, u_1),
        (2, 13) => sift_pg_scope_test_partition_compact_opts(p_0, p_1, u_1, u_2 out),
        (2, 14) => sift_pg_scope_test_ereport(p_0, i_0),
}
