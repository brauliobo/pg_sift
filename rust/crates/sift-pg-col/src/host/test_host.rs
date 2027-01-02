//! Host callbacks for `sift-pg-col` testing leaves (implemented in `sift-ffi::col::test_host`).

pub use crate::leaves::testing::CmTestTombInfo;

type Handle = *mut core::ffi::c_void;
type ErrorBuf = *mut sift_abi::SiftErrBuf;
type Status = sift_abi::SiftStatus;

#[derive(Debug)]
pub struct ColTestHost {
    pub sift_cm_test_wait: unsafe fn(i64, ErrorBuf) -> Status,
    pub sift_cm_test_clear_floor: unsafe fn(Handle, ErrorBuf) -> Status,
    pub sift_cm_test_damage_switch: unsafe fn(u64, Handle, Handle, Handle, ErrorBuf) -> Status,
    pub sift_cm_test_dir_parts:
        unsafe fn(Handle, Handle, *mut i64, *mut Handle, *mut Handle, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_eq_selectivity: unsafe fn(Handle, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_flip_refused: unsafe fn(Handle, Handle, u64, u64, bool, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_group_begin: unsafe fn(
        u64,
        bool,
        i64,
        i64,
        i64,
        i64,
        *mut Handle,
        *mut Handle,
        *mut u64,
        *mut i64,
        *mut i64,
        ErrorBuf,
    ) -> Status,
    pub sift_cm_test_group_next:
        unsafe fn(Handle, u64, *mut bool, *mut u64, *mut u64, *mut u64, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_has_dict: unsafe fn(u64, bool, i64, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_json_arg: unsafe fn(Handle, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_json_array: unsafe fn(
        Handle,
        *mut Handle,
        *mut Handle,
        *mut Handle,
        *mut Handle,
        *mut Handle,
        *mut i64,
        ErrorBuf,
    ) -> Status,
    pub sift_cm_test_key_range: unsafe fn(Handle, Handle, i64, Handle, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_keyed_load: unsafe fn(Handle, ErrorBuf) -> Status,
    pub sift_cm_test_memory_used: unsafe fn(Handle, *mut i64, ErrorBuf) -> Status,
    pub sift_cm_test_numeric_input: unsafe fn(Handle, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_index_open: unsafe fn(u32, i32, bool, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_parallel_run: unsafe fn(u64, i64, i64, i64, i64, i64, Handle, *mut i64, ErrorBuf) -> Status,
    pub sift_cm_test_probe_journals: unsafe fn(Handle, i64, i64, *mut i64, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_read_parts: unsafe fn(Handle, bool, *mut i64, *mut Handle, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_record_keys: unsafe fn(Handle, Handle, u64, *mut u64, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_scan_info:
        unsafe fn(Handle, *mut Handle, *mut Handle, *mut Handle, *mut i64, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_wait_scan: unsafe fn(ErrorBuf) -> Status,
    pub sift_cm_test_scope_check: unsafe fn(Handle, Handle, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_scope_floor: unsafe fn(Handle, i64, Handle, ErrorBuf) -> Status,
    pub sift_cm_test_scope_members:
        unsafe fn(Handle, Handle, Handle, Handle, i64, *mut Handle, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_scope_rows: unsafe fn(Handle, bool, Handle, ErrorBuf) -> Status,
    pub sift_cm_test_scope_spec: unsafe fn(Handle, i64, *mut i64, *mut Handle, *mut i64, ErrorBuf) -> Status,
    pub sift_cm_test_segment_bound: unsafe fn(Handle, Handle, *mut bool, ErrorBuf) -> Status,
    pub sift_cm_test_set_hash: unsafe fn(u64, Handle, ErrorBuf) -> Status,
    pub sift_cm_test_settle_begin: unsafe fn(Handle, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_settle_end: unsafe fn(Handle, ErrorBuf) -> Status,
    pub sift_cm_test_shift_partition: unsafe fn(u64, u64, Handle, Handle, ErrorBuf) -> Status,
    pub sift_cm_test_snapshot_key: unsafe fn(Handle, *mut u64, *mut u64, *mut u64, *mut i64, ErrorBuf) -> Status,
    pub sift_cm_test_source_stats:
        unsafe fn(Handle, bool, *mut bool, *mut f64, *mut i64, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_stats_column: unsafe fn(Handle, i32, *mut f64),
    pub sift_cm_test_tomb_channel:
        unsafe fn(Handle, bool, u64, bool, u64, bool, bool, Handle, *mut u64, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_tomb_info: unsafe fn(Handle) -> CmTestTombInfo,
    pub sift_cm_test_tomb_page: unsafe fn(Handle, u64, bool, bool, *mut bool, *mut i64, ErrorBuf) -> Status,
    pub sift_cm_test_unit_page: unsafe fn(Handle, u64, i64, Handle, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_update_dir: unsafe fn(Handle, ErrorBuf) -> Status,
    pub sift_cm_test_value_output: unsafe fn(Handle, i64, i64, i64, Handle, u64, *mut Handle, ErrorBuf) -> Status,
    pub sift_cm_test_visibility_count: unsafe fn(Handle, u64, *mut u64, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_test_walk_end: unsafe fn(Handle, ErrorBuf) -> Status,
    pub sift_cm_test_walk_next: unsafe fn(Handle, *mut Handle, Handle, *mut u64, ErrorBuf) -> Status,
    pub sift_cm_wbuf_callbacks: fn() -> Handle,
}
