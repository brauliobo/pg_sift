//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/l0/{pg_ext,href_pg_ext}.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2::storage::l0::ops::hot::{
    sift_r3_l0_dir_pages, sift_r3_l0_lock_range, sift_r3_l0_slab_is_dir,
};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_href_rows;
use crate::f2::storage::l0::ops::shard_dir::sift_r3_l0_scan;
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;

use crate::f2::storage::l0::ops::xlog::{sift_r3_l0_xlog_desc, sift_r3_l0_xlog_redo};
use crate::f2::storage::l0::ops::{CL0PageIO, CL0ScanVisitor};
use crate::f2::storage::l0::uniq::CL0HeapRef;

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_xlog_redo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_xlog_redo(r: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_result(ptr::null_mut(), || sift_r3_l0_xlog_redo(r)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_xlog_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_xlog_desc(buf: *mut c_void, r: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_result(ptr::null_mut(), || sift_r3_l0_xlog_desc(buf, r)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_flush_at`.
pub unsafe fn sift_l0_slab_flush_at(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    expect_head: u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |ok| {
            sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, expect_head, ok)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_flush(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
) -> bool {
    // SAFETY: forwards to `sift_l0_slab_flush_at`.
    unsafe { sift_l0_slab_flush_at(rel, part_id, key_lo, spec, INVALID_BLOCK_NUMBER) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_is_dir`.
pub unsafe extern "C" fn sift_l0_slab_is_dir(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    blk: u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |ok| {
            sift_r3_l0_slab_is_dir(rel, part_id, blk, ok)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_dir_pages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_pages(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(rel, || {
            sift_r3_l0_dir_pages(rel, part_id, anchor, visit, ctx)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_lock_range`.
pub unsafe extern "C" fn sift_l0_lock_range(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    e: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |ok| {
            sift_r3_l0_lock_range(rel, part_id, key_lo, key_hi, e, ok)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_href_rows`.
pub unsafe fn sift_href_rows(
    index: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n: u32,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    want_cols: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(index, || {
            sift_r3_href_rows(index, snap, px, refs, n, rb, want_cols)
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
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_r3_l0_scan(io, anchor, v, follow_draining)
        });
    }
}
