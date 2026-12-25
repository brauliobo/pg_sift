//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/l0/{pg_ext,href_pg_ext}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::r3_f2_gp_ffi::l0_ffi::hot::{
    sift_r3_l0_dir_pages, sift_r3_l0_dir_stamp, sift_r3_l0_lock_range, sift_r3_l0_settle,
    sift_r3_l0_slab_is_dir, sift_r3_l0_slab_units,
};
#[cfg(feature = "testing")]
use crate::r3_f2_gp_ffi::l0_ffi::hot::{
    sift_r3_l0_hot_test_draining, sift_r3_l0_hot_test_hold_fatal, sift_r3_l0_hot_test_promote,
};
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    sift_r3_l0_href_append, sift_r3_l0_href_append_deleting, sift_r3_l0_href_chain_append,
    sift_r3_l0_href_chain_read, sift_r3_l0_href_first, sift_r3_l0_href_submit,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    CHrefHeap, sift_r3_href_resolve, sift_r3_href_rows, sift_r3_href_stage_values,
    sift_r3_l0_href_refs, sift_r3_l0_slab_is_href, sift_r3_l0_slab_request_flush_ex,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    sift_r3_l0_dir_create, sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_publish,
    sift_r3_l0_flush_seal, sift_r3_l0_scan, sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::{
    sift_r3_l0_slab_flush_at, sift_r3_l0_slab_flush_cold,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::{
    sift_r3_stage_del_index_reset, sift_r3_stage_del_stream,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_part::{
    sift_r3_stage_cancel_staged, sift_r3_stage_drain_updates, sift_r3_stage_forget_prefix,
    sift_r3_stage_part_get, sift_r3_stage_pop_update, sift_r3_stage_queue_update,
    sift_r3_stage_renew_part, sift_r3_stage_row_source, sift_r3_stage_take_update,
};
use crate::r3_f2_gp_ffi::l0_ffi::xlog::{
    sift_r3_l0_xlog_append, sift_r3_l0_xlog_desc, sift_r3_l0_xlog_redo,
};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, CL0Flush, CL0PageIO, CL0ScanVisitor, CL0ShardShm, CL0Totals, CStageBy, CStagePart,
};
use crate::r3_f2_gp_ffi::uniq_ffi::{CChainStamp, CL0HeapRef, CL0ShardDirData};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_xlog_append`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_xlog_append(
    rel: *mut c_void,
    buf: c_int,
    part_gen: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
    page_flags: u16,
    is_new: bool,
    seal: bool,
    batch: *const c_char,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_l0_xlog_append(
                rel,
                buf,
                part_gen,
                part_id,
                prev_blk,
                chain_pages,
                chain_rows,
                page_flags,
                is_new,
                seal,
                batch,
                eb,
            )
        });
    }
}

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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_row_source`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_row_source(rel: *mut c_void) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call_out(rel, 0, |r, eb| sift_r3_stage_row_source(rel, r, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_stage_part_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_part_get(
    rel: *mut c_void,
    st: *mut c_void,
    key: *const u8,
) -> *mut CStagePart {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            sift_r3_stage_part_get(rel, st, key, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_renew_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_renew_part(st: *mut c_void, p: *mut CStagePart) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_stage_renew_part(st, p, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_forget_prefix`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_forget_prefix(st: *mut c_void, p: *mut CStagePart, n: c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stage_forget_prefix(st, p, n, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_cancel_staged`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_cancel_staged(st: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_stage_cancel_staged(st, eb)) };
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
/// Caller upholds C-ABI invariants for `sift_stage_take_update`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_take_update(
    st: *mut c_void,
    tid: u64,
    by: *mut CStageBy,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_stage_take_update(st, tid, by, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_pop_update`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_pop_update(
    st: *mut c_void,
    tid: *mut u64,
    by: *mut CStageBy,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_stage_pop_update(st, tid, by, ok, eb)
        })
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_flush_cold`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_flush_cold(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    head: u32,
    started: *const u64,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_slab_flush_cold(rel, part_id, key_lo, spec, head, started, ok, eb)
        })
    }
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_units`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_units(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32),
    ctx: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_l0_slab_units(rel, part_id, anchor, visit, ctx, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_dir_stamp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_stamp(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
) -> CChainStamp {
    // SAFETY: `CChainStamp` is POD; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |s, eb| {
            sift_r3_l0_dir_stamp(rel, part_id, anchor, s, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_settle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_settle(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    e: *const c_void,
    href: bool,
    busy: bool,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0, |r, eb| {
            sift_r3_l0_settle(rel, part_id, key_lo, e, href, busy, r, eb)
        })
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_hot_test_hold_fatal`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_test_hold_fatal(rel: *mut c_void, part_id: u64) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_l0_hot_test_hold_fatal(rel, part_id, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_hot_test_draining`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_test_draining(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, INVALID_BLOCK_NUMBER, |b, eb| {
            sift_r3_l0_hot_test_draining(rel, part_id, anchor, b, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_hot_test_promote`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_test_promote(
    rel: *mut c_void,
    part: *const c_void,
    href: bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_hot_test_promote(rel, part, href, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_href_resolve`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_resolve(
    refs: *const CL0HeapRef,
    n: u32,
    heap: *const CHrefHeap,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u32, |r, eb| {
            sift_r3_href_resolve(refs, n, heap, r, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_href_stage_values`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_stage_values(
    index: *mut c_void,
    rb: *mut c_void,
    staged: *const c_void,
    next: *mut c_int,
    budget: u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_r3_href_stage_values(index, rb, staged, next, budget, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_href_rows`.
#[unsafe(no_mangle)]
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
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_href_refs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_refs(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    n: *mut u32,
) -> *mut CL0HeapRef {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |r, eb| {
            sift_r3_l0_href_refs(rel, part_id, tail, n, r, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_is_href`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_is_href(rel: *mut c_void, part_id: u64, blk: u32) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_r3_l0_slab_is_href(rel, part_id, blk, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_request_flush_ex`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_request_flush_ex(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_l0_slab_request_flush_ex(rel, part_id, key_lo, wake_backoff, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_slab_request_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_request_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) {
    // SAFETY: forwards to `sift_l0_slab_request_flush_ex`.
    unsafe { sift_l0_slab_request_flush_ex(rel, part_id, key_lo, false) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_href_first`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_first(
    io: *const CL0PageIO,
    refs: *const CL0HeapRef,
    n: u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), INVALID_BLOCK_NUMBER, |b, eb| {
            sift_r3_l0_href_first(io, refs, n, b, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_href_chain_append`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_chain_append(
    io: *const CL0PageIO,
    tail: u32,
    refs: *const CL0HeapRef,
    n: u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), INVALID_BLOCK_NUMBER, |b, eb| {
            sift_r3_l0_href_chain_append(io, tail, refs, n, b, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_href_chain_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_chain_read(
    io: *const CL0PageIO,
    tail: u32,
    n: *mut u32,
    pages: *mut *mut u32,
    npages: *mut u32,
    why: *mut *const c_char,
    bad_blk: *mut u32,
) -> *mut CL0HeapRef {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |r, eb| {
            sift_r3_l0_href_chain_read(io, tail, n, pages, npages, why, bad_blk, r, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_href_submit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_submit(
    gc: *mut c_void,
    ctx: *const c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    shard: u32,
    anchor: u32,
    refs: *const CL0HeapRef,
    n: u32,
    applied: *mut u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u32, |r, eb| {
            sift_r3_l0_href_submit(
                gc, ctx, loc, part_id, shard, anchor, refs, n, applied, r, eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_href_append`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_append(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    spec: *const c_void,
    bounds: *const CL0Bounds,
    flush_cold: bool,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0, |r, eb| {
            sift_r3_l0_href_append(
                rel, part_id, key_lo, key_hi, refs, n, spec, bounds, flush_cold, r, eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_l0_href_append_deleting`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_append_deleting(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0, |r, eb| {
            sift_r3_l0_href_append_deleting(
                rel, part_id, key_lo, key_hi, refs, n, bounds, dels, ndel, r, eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_dir_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_create(
    io: *const CL0PageIO,
    nshards: u32,
    draining: u32,
    dir_gen: u64,
    dir_flags: u16,
    floor: u64,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), INVALID_BLOCK_NUMBER, |b, eb| {
            sift_r3_l0_dir_create(io, nshards, draining, dir_gen, dir_flags, floor, b, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_dir_promote`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_promote(
    io: *const CL0PageIO,
    cold_tail: u32,
    nshards: u32,
    floor: u64,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), INVALID_BLOCK_NUMBER, |b, eb| {
            sift_r3_l0_dir_promote(io, cold_tail, nshards, floor, b, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_dir_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_read(io: *const CL0PageIO, blk: u32) -> CL0ShardDirData {
    // SAFETY: `CL0ShardDirData` is POD; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), zeroed(), |d, eb| {
            sift_r3_l0_dir_read(io, blk, d, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_shm_load`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_shm_load(
    io: *const CL0PageIO,
    shm: *mut CL0ShardShm,
    dir_blk: u32,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_shm_load(io, shm, dir_blk, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_shard_apply`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_shard_apply(ctx: *mut c_void, items: *const *mut c_void, n: u32) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_shard_apply(ctx, items, n, eb)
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

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_flush_seal`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_flush_seal(
    f: *mut CL0Flush,
    commit_anchor: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    cctx: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_flush_seal(f, commit_anchor, cctx, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_flush_publish`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_flush_publish(
    f: *mut CL0Flush,
    publish: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    pctx: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_flush_publish(f, publish, pctx, eb)
        });
    }
}
