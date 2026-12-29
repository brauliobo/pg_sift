pub(super) use crate::preagg::pdl::pg_access::LockRelationOid;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_construct_float8_array(elems: *mut usize, nelems: c_int) -> *mut u8;
    pub(super) fn construct_array_builtin(
        elems: *mut usize,
        nelems: c_int,
        elmtype: u32,
    ) -> *mut u8;
    pub(super) fn f2t_record_result(
        fcinfo: *mut HostCallInfo,
        values: *mut usize,
        nulls: *mut bool,
    ) -> usize;
    pub(super) fn f2t_srf_begin(fcinfo: *mut HostCallInfo) -> *mut u8;
    pub(super) fn f2t_srf_put(rsi: *mut u8, values: *mut usize, nulls: *mut bool);
    pub(super) fn pg_md5_hash(
        buff: *const c_char,
        len: usize,
        hexsum: *mut c_char,
        errstr: *mut *const c_char,
    ) -> bool;
    pub(super) fn sift_inspect_expect(oid: u32, am: *const c_char, opt: *const c_char);
}
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_scope_test_pg_argisnull(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_pg_getarg_bool(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_pg_getarg_int32(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, i_1: *mut i64);
    pub(super) fn sift_pg_scope_test_pg_getarg_int64(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, i_1: *mut i64);
    pub(super) fn sift_pg_scope_test_pg_getarg_oid(p_0: *mut sift_abi::handles::FunctionCallInfoData, i_0: i64, u_1: *mut u64);
    pub(super) fn sift_pg_scope_test_text_to_cstring(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut *mut c_void, i_0: i64);
    pub(super) fn sift_pg_scope_test_direct_function_call1(p_1: *mut core::ffi::c_char, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_get_call_result_type(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut c_void, p_2: *mut bool, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_rel_must_exist(u_1: u64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_partition_compact_opts(p_0: *mut sift_abi::handles::FunctionCallInfoData, p_1: *mut sift_abi::HostRel, u_1: u64, u_2: *mut u64);
    pub(super) fn sift_pg_scope_test_ereport(p_0: *mut core::ffi::c_char, i_0: i64);
}
