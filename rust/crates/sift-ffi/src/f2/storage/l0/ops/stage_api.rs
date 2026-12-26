//! Direct C-ABI entrypoints replacing `src/col/f2/l0/stage_pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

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
pub unsafe extern "C" fn sift_stage_get(rel: *mut c_void, spec: *const c_void) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |st, eb| {
            sift_r3_stage_get(rel, spec, st, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_host_staged`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_host_staged(st: *mut c_void, bytes: u64) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_host_staged(st, bytes, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_delete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_delete(
    st: *mut c_void,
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
pub unsafe extern "C" fn sift_stage_rows_among(
    rel: *mut c_void,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| sift_r3_stage_rows_among(rel, tids, n, held, eb));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_dead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_dead(
    rel: *mut c_void,
    snap: *mut c_void,
    n: *mut c_int,
) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |d, eb| {
            sift_r3_stage_dead(rel, snap, n, d, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_flush(rel, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_all`.
pub unsafe extern "C" fn sift_stage_flush_all() {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_stage_flush_all(eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_conflict_in`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_conflict_in(rel: *mut c_void, pages: *mut u32, n: c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_conflict_in(rel, pages, n, eb)) };
}
