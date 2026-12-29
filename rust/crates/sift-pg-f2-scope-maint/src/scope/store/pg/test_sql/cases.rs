use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_scope_test_pg_argisnull(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_pg_getarg_bool(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_pg_getarg_int32(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, i_1: *mut i64);
    pub(super) fn sift_pg_scope_test_pg_getarg_int64(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, i_1: *mut i64);
    pub(super) fn sift_pg_scope_test_pg_getarg_oid(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_text_to_cstring(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut *mut c_void, i_0: i64);
    pub(super) fn sift_pg_scope_test_direct_function_call1(p_1: *mut core::ffi::c_char, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_construct_float8_array(p_1: *mut c_void, i_0: i64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_construct_array_builtin(p_1: *mut c_void, i_0: i64, u_1: u64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_f2t_record_result(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut c_void, p_2: *mut bool, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_get_call_result_type(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut c_void, p_2: *mut bool, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_f2t_srf_begin(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut *mut c_void);
    pub(super) fn sift_pg_scope_test_f2t_srf_put(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut bool);
    pub(super) fn sift_pg_scope_test_pg_md5_hash(p_0: *mut core::ffi::c_char, p_1: *mut core::ffi::c_char, u_1: u64);
    pub(super) fn sift_pg_scope_test_rel_must_exist(u_1: u64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_f2s_test_lock_sue(u_1: u64);
    pub(super) fn sift_pg_scope_test_inspect_expect(p_0: *mut core::ffi::c_char, u_1: u64);
    pub(super) fn sift_pg_scope_test_partition_compact_opts(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut sift_abi::HostRel, u_1: u64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_ereport(p_0: *mut core::ffi::c_char, i_0: i64);
}
