//! Direct C-ABI entrypoints replacing `src/col/f2/l0/stage_pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_BOUND_BYTES;

use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_add, sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_dead,
    sift_r3_stage_delete, sift_r3_stage_delete_spec_abort, sift_r3_stage_delete_update,
    sift_r3_stage_discard, sift_r3_stage_find_insert, sift_r3_stage_flush, sift_r3_stage_flush_all,
    sift_r3_stage_flush_host_pending, sift_r3_stage_flush_with_deletes, sift_r3_stage_get,
    sift_r3_stage_holds_in, sift_r3_stage_host_staged, sift_r3_stage_row_added,
    sift_r3_stage_rows_among, sift_r3_stage_stream_dead,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_flush::{
    sift_r3_stage_conflict_in, sift_r3_stage_flush_rows, sift_r3_stage_note_uncommitted_layout,
};
use crate::r3_f2_gp_ffi::l0_ffi::{CStageBy, CStagePart};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_discard`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_discard(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_discard(rel, eb)) };
}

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
/// Caller upholds C-ABI invariants for `sift_stage_row_added`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_row_added(st: *mut c_void, p: *mut CStagePart, tid: u64) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_row_added(st, p, tid, eb)
        });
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_add(
    rel: *mut c_void,
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_stage_add(rel, st, key, tid, by, cells, elem, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_add_batch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_add_batch(
    rel: *mut c_void,
    st: *mut c_void,
    n: c_int,
    keys: *const [u8; SIFT_BOUND_BYTES],
    tids: *const u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_stage_add_batch(rel, st, n, keys, tids, by, cells, elem, eb)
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
/// Caller upholds C-ABI invariants for `sift_stage_delete_update`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_delete_update(
    st: *mut c_void,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_delete_update(st, key, old_tid, new_tid, by, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_delete_spec_abort`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_delete_spec_abort(st: *mut c_void, key: *const u8, tid: u64) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_delete_spec_abort(st, key, tid, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_cancel_tid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_cancel_tid(st: *mut c_void, tid: u64) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_stage_cancel_tid(st, tid, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_cancel_insert`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_cancel_insert(st: *mut c_void, tid: u64) -> bool {
    // SAFETY: forwards to `sift_stage_cancel_tid`.
    unsafe { sift_stage_cancel_tid(st, tid) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_find_insert`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_find_insert(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_stage_find_insert(rel, tid, xmin, cmin, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_holds_in`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_holds_in(rel: *mut c_void, lo: u64, hi: u64) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_stage_holds_in(rel, lo, hi, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_rows_among`.
#[unsafe(no_mangle)]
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_stream_dead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_stream_dead(
    rel: *mut c_void,
    snap: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut u64, c_int),
    arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_stage_stream_dead(rel, snap, emit, arg, eb)
        });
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_host_pending`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush_host_pending(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_flush_host_pending(rel, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_with_deletes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush_with_deletes(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_flush_with_deletes(rel, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush_all() {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_stage_flush_all(eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_note_uncommitted_layout`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_note_uncommitted_layout(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| sift_r3_stage_note_uncommitted_layout(rel, eb));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_conflict_in`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_conflict_in(rel: *mut c_void, pages: *mut u32, n: c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_conflict_in(rel, pages, n, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_flush_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_flush_rows(rel: *mut c_void, st: *mut c_void, at_end: bool) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| sift_r3_stage_flush_rows(rel, st, at_end, eb));
    }
}
