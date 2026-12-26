//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/l0/{pg_ext,href_pg_ext}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::l0::ops::hot::{
    sift_r3_l0_dir_pages, sift_r3_l0_lock_range, sift_r3_l0_slab_is_dir,
};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_href_rows;
use crate::f2::storage::l0::ops::shard_dir::sift_r3_l0_scan;
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::l0::ops::stage_del::{
    sift_r3_stage_del_index_reset, sift_r3_stage_del_stream,
};
use crate::f2::storage::l0::ops::stage_part::{
    sift_r3_stage_drain_updates, sift_r3_stage_queue_update,
};
use crate::f2::storage::l0::ops::xlog::{sift_r3_l0_xlog_desc, sift_r3_l0_xlog_redo};
use crate::f2::storage::l0::ops::{CL0PageIO, CL0ScanVisitor, CStageBy};
use crate::f2::storage::l0::uniq::CL0HeapRef;

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_xlog_redo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_xlog_redo(r: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_l0_xlog_redo(r, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_xlog_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_xlog_desc(buf: *mut c_void, r: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_l0_xlog_desc(buf, r, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_del_index_reset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_del_index_reset(st: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_stage_del_index_reset(st, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_del_stream`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_del_stream(
    st: *mut c_void,
    snap: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut u64, c_int),
    arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_del_stream(st, snap, emit, arg, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_queue_update`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_queue_update(
    st: *mut c_void,
    pool: *mut c_void,
    tid: u64,
    by: CStageBy,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_queue_update(st, pool, tid, by, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_drain_updates`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_drain_updates(rel: *mut c_void, st: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_stage_drain_updates(rel, st, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_flush_at`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_flush_at(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    expect_head: u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, expect_head, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
) -> bool {
    // SAFETY: forwards to `sift_l0_slab_flush_at`.
    unsafe { sift_l0_slab_flush_at(rel, part_id, key_lo, spec, INVALID_BLOCK_NUMBER) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_is_dir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_is_dir(rel: *mut c_void, part_id: u64, blk: u32) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_slab_is_dir(rel, part_id, blk, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_dir_pages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_pages(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_l0_dir_pages(rel, part_id, anchor, visit, ctx, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_lock_range`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_lock_range(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    e: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_lock_range(rel, part_id, key_lo, key_hi, e, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_href_rows`.
pub unsafe extern "C" fn sift_href_rows(
    index: *mut c_void,
    snap: *mut c_void,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n: u32,
    rb: *mut c_void,
    want_cols: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_r3_href_rows(index, snap, px, refs, n, rb, want_cols, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_scan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_scan(
    io: *const CL0PageIO,
    anchor: u32,
    v: *const CL0ScanVisitor,
    follow_draining: bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_scan(io, anchor, v, follow_draining, eb)
        });
    }
}
