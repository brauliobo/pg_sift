//! `sift-ffi` targets of the aggregate planner's host table: f1.

use sift_pg_agg_plan::hooks::F1Hooks;

pub const PLAN_F1: F1Hooks = F1Hooks {
    sift_col_plan_memo: crate::f1::abi::ws::sift_col_plan_memo,
    pg_alloc_u8: crate::f1::common::pg_alloc_u8,
    sift_conn_keys_free: {
        unsafe extern "C" fn sift_conn_keys_free(a0: *mut core::ffi::c_void) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::f1::conn::sift_conn_keys_free(a0.cast()) }
        }
        sift_conn_keys_free
    },
    sift_conn_why_name: crate::f1::conn::sift_conn_why_name,
    sift_conn_probe_batch: {
        unsafe extern "C" fn sift_conn_probe_batch(
            a0: *mut core::ffi::c_void,
            a1: *const i64,
            a2: *const u64,
            a3: u32,
            a4: *mut bool,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::f1::conn::pg_fill::sift_conn_probe_batch(a0.cast(), a1, a2, a3, a4) }
        }
        sift_conn_probe_batch
    },
    sift_conn_probe_begin: {
        unsafe extern "C" fn sift_conn_probe_begin(
            a0: *mut sift_abi::HostMemCtx,
            a1: *mut core::ffi::c_void,
            a2: i16,
            a3: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::f1::conn::pg_fill::sift_conn_probe_begin(a0, a1, a2, a3).cast() }
        }
        sift_conn_probe_begin
    },
    sift_col_w128_to_decimal: crate::f1::core::wide::sift_col_w128_to_decimal,
    sift_cdict_str: crate::f1::ks::run::sift_cdict_str,
    sift_scope_members: crate::f1::leaf::b3_exports::sift_scope_members,
    check_status: crate::f1::scan::check_status,
};
