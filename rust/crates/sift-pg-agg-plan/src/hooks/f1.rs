//! Hooks into `sift-ffi`: f1.

crate::agg_plan_hooks! {
    f1: F1Hooks;
    [unsafe ] unsafe fn pg_alloc_u8(cx: *mut sift_abi::HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn sift_conn_keys_free(k: *mut core::ffi::c_void);
    [extern "C" ] safe fn sift_conn_why_name(why: core::ffi::c_int) -> *const core::ffi::c_char;
    [unsafe extern "C" ] unsafe fn sift_conn_probe_batch(p: *mut core::ffi::c_void, keys: *const i64, nulls: *const u64, nrows: u32, one: *mut bool);
    [unsafe extern "C" ] unsafe fn sift_conn_probe_begin(cx: *mut sift_abi::HostMemCtx, parent: *mut core::ffi::c_void, key: i16, snap: *mut sift_abi::HostSnap) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_col_w128_to_decimal(v: sift_pg_agg_abi::f1_core_wide::SiftW128C, scale: core::ffi::c_int, buf: *mut core::ffi::c_char) -> core::ffi::c_int;
    [unsafe extern "C" ] unsafe fn sift_scope_members(h: *mut core::ffi::c_void, i: *mut core::ffi::c_void, kn: *const core::ffi::c_char, km: *mut sift_pg_base::abi::engine::CSiftKeyMap, sn: *mut sift_abi::HostSnap, k: *const i64, nk: core::ffi::c_int, n: *mut u32) -> *mut i64;
    [] safe fn check_status(st: sift_abi::SiftStatus) -> Result<(), sift_abi::SiftStatus>;
}
