use core::ffi::c_char;
use sift_abi::HostCallInfo;
pub(super) use sift_pg_base::pg::externs::{construct_array, construct_array_builtin};
#[path = "cases_test.rs"]
mod impls;
pub(super) use impls::{sift_pg_scope_test_direct_function_call1, sift_pg_scope_test_partition_compact_opts};
unsafe extern "C" {
    pub(super) fn f2t_record_result(fcinfo: *mut HostCallInfo, values: *mut usize, nulls: *mut bool) -> usize;
    pub(super) fn f2t_srf_begin(fcinfo: *mut HostCallInfo) -> *mut u8;
    pub(super) fn f2t_srf_put(rsi: *mut u8, values: *mut usize, nulls: *mut bool);
    pub(super) fn pg_md5_hash(buff: *const c_char, len: usize, hexsum: *mut c_char, errstr: *mut *const c_char)
    -> bool;
}
