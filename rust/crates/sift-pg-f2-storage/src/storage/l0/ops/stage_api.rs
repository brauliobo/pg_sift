//! Direct C-ABI entrypoints replacing `src/col/f2/l0/stage_pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::l0::ops::CStageBy;
use crate::f2::storage::l0::ops::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_delete, sift_r3_stage_flush, sift_r3_stage_flush_all,
    sift_r3_stage_get, sift_r3_stage_host_staged, sift_r3_stage_rows_among,
};
use crate::f2::storage::l0::ops::stage_flush::sift_r3_stage_conflict_in;

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_get(
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
) -> *mut sift_abi::HostTransactionStage {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |st, eb| {
            sift_r3_stage_get(rel, spec, st, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_host_staged`.
pub unsafe extern "C" fn sift_stage_host_staged(
    st: *mut sift_abi::HostTransactionStage,
    bytes: u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(ptr::null_mut(), || sift_r3_stage_host_staged(st, bytes));
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_delete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_delete(
    st: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_delete(st, key, tid, by, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_rows_among`.
pub unsafe fn sift_stage_rows_among(
    rel: *mut sift_abi::HostRel,
    tids: &u64,
    n: c_int,
    held: &mut bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_r3_stage_rows_among(rel, tids, n, held));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_dead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    n: *mut c_int,
) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |d| {
            sift_r3_stage_dead(rel, snap, n, d)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush(rel: *mut sift_abi::HostRel) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { sift_pg_base::pg::frame::pg_result(rel, || sift_r3_stage_flush(rel)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_all`.
pub unsafe fn sift_stage_flush_all() {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_result(ptr::null_mut(), || sift_r3_stage_flush_all()) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_conflict_in`.
pub unsafe extern "C" fn sift_stage_conflict_in(
    rel: *mut sift_abi::HostRel,
    pages: *mut u32,
    n: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_result(rel, || sift_r3_stage_conflict_in(rel, pages, n)) };
}
