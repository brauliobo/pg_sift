//! Thin C-ABI FFI bridge for `src/agg/expr/pg.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_planner::join_exec`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_planner::join::exec::jpar_buf_append;
use sift_planner::join::exec::jpar_buf_cap;
use sift_planner::join::exec::jpar_next_rec;
use sift_planner::join::exec::jpar_worker_budget;

use crate::plan::common::{c_slice, c_slice_mut};

/// Computes per-worker hash budget given total `sift_hash_budget()` and participant count.
pub fn sift_rs_jpar_worker_budget(total_budget: u64, nparticipants: u32) -> u64 {
    jpar_worker_budget(total_budget, nparticipants)
}

/// Computes DSM shared build-buffer capacity.
pub fn sift_rs_jpar_buf_cap(est_build_bytes: u64, total_budget: u64, nparticipants: u32) -> u64 {
    jpar_buf_cap(est_build_bytes, total_budget, nparticipants)
}

/// Appends one `(key, payload)` record into DSM payload buffer `data_base`.
///
/// # Safety
/// `data_base`, `buf_used`, `rec_count`, `key`, and `payload` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_jpar_buf_append(
    data_base: *mut u8,
    buf_cap: u64,
    buf_used: *mut u64,
    rec_count: *mut u64,
    key: *const u8,
    klen: u32,
    key_null: bool,
    payload: *const u8,
    plen: u32,
) -> bool {
    // SAFETY: caller guarantees valid buffers and writable counters.
    let (buf, used, count, ks, ps) = unsafe {
        (
            c_slice_mut(data_base, buf_cap as usize),
            &mut *buf_used,
            &mut *rec_count,
            c_slice(key, klen as usize),
            c_slice(payload, plen as usize),
        )
    };
    jpar_buf_append(buf, used, count, ks, key_null, ps)
}

/// Decodes one DSM record at `*off_io` and advances `*off_io`.
///
/// # Safety
/// All pointers must be valid and `*off_io <= buf_used`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_jpar_next_rec(
    data_base: *const u8,
    buf_used: u64,
    off_io: &mut u64,
    key_out: *mut *const u8,
    klen_out: &mut u32,
    key_null_out: &mut bool,
    pay_out: *mut *const u8,
    plen_out: &mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (buf, off, ko, klo, kno, po, plo) = (
            c_slice(data_base, buf_used as usize),
            &mut *off_io,
            &mut *key_out,
            &mut *klen_out,
            &mut *key_null_out,
            &mut *pay_out,
            &mut *plen_out,
        );
        let Some(rec) = jpar_next_rec(buf, off) else {
            return false;
        };
        {
            *ko = data_base.add(rec.key_off);
            *po = data_base.add(rec.pay_off);
        }
        *klo = rec.klen;
        *kno = rec.key_null;
        *plo = rec.plen;
        true
    }
}

/// Atomically updates `*dst = max(*dst, val)` on a shared DSM `u64` counter.
///
/// # Safety
/// `dst` must be a properly aligned valid atomic `u64` pointer.
pub unsafe fn sift_rs_jpar_atomic_max_u64(dst: *mut u64, val: u64) {
    // SAFETY: `dst` points to a `pg_atomic_uint64` (8-byte aligned u64).
    let atom = unsafe { &*dst.cast::<AtomicU64>() };
    let _ = atom.fetch_max(val, Ordering::AcqRel);
}

/// Atomically updates `*dst = max(*dst, val)` on a shared DSM `u32` counter.
///
/// # Safety
/// `dst` must be a properly aligned valid atomic `u32` pointer.
pub unsafe fn sift_rs_jpar_atomic_max_u32(dst: *mut u32, val: u32) {
    // SAFETY: `dst` points to a `pg_atomic_uint32` (4-byte aligned u32).
    let atom = unsafe { &*dst.cast::<AtomicU32>() };
    let _ = atom.fetch_max(val, Ordering::AcqRel);
}
