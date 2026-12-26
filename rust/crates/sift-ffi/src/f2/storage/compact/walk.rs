//! Direct C-ABI entrypoints replacing `sift_compact_filter_row`, `sift_compact_rows_stat`,
//! and `row_bytes_of` from `src/col/f2/compact/walk.c`.

use crate::f2d_storage_ffi::compact_exec_ffi::sift_rs_compact_filter_row_cls;
use crate::r3_core_ffi::xid_cache::sift_xid_horizon_status;
use core::ffi::{c_int, c_void};

use crate::f2d_storage_ffi::abi_structs::CSiftRowBuf;

#[allow(unused_imports)]
use crate::abi::consts::FIRST_NORMAL_TRANSACTION_ID;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_ROW_DEL;
use crate::f2::storage::abi::consts::FROZEN_TRANSACTION_ID;

/// C-ABI mirror of `SiftXidHorizonCache` prefix (`src/core/xid_cache.h`).
#[repr(C)]
struct XidHorizonCachePrefix {
    next: u64,
    horizon: u64,
}

/// C-ABI mirror of `SiftCompactResult` prefix (`src/col/f2/compact/compact.h`).
#[repr(C)]
struct CompactResultPrefix {
    new_gen: u64,
    rows_in: u64,
    rows_out: u64,
    dead_dropped: u64,
    aborted_dropped: u64,
    frozen: u64,
    stripped: u64,
}

/// C-ABI mirror of `SiftCompactRowFilter` (`src/col/f2/compact/compact.h`).
#[repr(C)]
struct SiftCompactRowFilterC {
    dead: *const *const u64,
    settled: *mut u64,
    part_gen: u64,
    granule: u32,
    row0: u32,
    hc: *mut XidHorizonCachePrefix,
    res: *mut CompactResultPrefix,
    rel: *mut c_void,
    wide: *mut c_void,
    fold_buf: *mut c_void,
    keep_dead: bool,
}

#[inline]
unsafe fn sift_compact_drop_row_wide(
    rel: *mut c_void,
    one: *mut CSiftRowBuf,
    r: c_int,
    wide: *mut c_void,
) {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::sift_compact_drop_row_wide(
            rel,
            one.cast(),
            r,
            wide,
        );
    }
}

#[inline]
fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    let mut epoch = next >> 32;
    let next_xid = next as u32;
    if xid > next_xid && epoch > 0 {
        epoch -= 1;
    }
    (epoch << 32) | u64::from(xid)
}

/// Filters one row during compaction (`sift_compact_filter_row`).
///
/// # Safety
/// `one` and `arg` (`SiftCompactRowFilter *`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_filter_row(
    one: *mut CSiftRowBuf,
    r: c_int,
    arg: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals; reads row/filter state per C contract.
    unsafe {
        let f = &mut *arg.cast::<SiftCompactRowFilterC>();
        let ru = r as usize;
        let row = f.row0.wrapping_add(r as u32);
        let xmin = *(*one).xmin.add(ru);
        let is_dead = if !f.dead.is_null() {
            let word_ptr = *f.dead.add(f.granule as usize);
            !word_ptr.is_null() && ((*word_ptr.add((row >> 6) as usize) >> (row & 63)) & 1) != 0
        } else {
            false
        };
        let xst = if !(!f.keep_dead && is_dead) && xmin >= FIRST_NORMAL_TRANSACTION_ID {
            sift_xid_horizon_status(f.hc.cast(), xmin)
        } else {
            0
        };
        let cls = sift_rs_compact_filter_row_cls(f.keep_dead, is_dead, xmin, xst);
        let res = &mut *f.res;
        res.rows_in += 1;
        if (cls & 3) == 0 {
            *(*one).subxid.add(ru) = 0;
            return false;
        }
        if (cls & 3) == 1 {
            if (cls & 4) != 0 && !f.settled.is_null() {
                *f.settled.add((row >> 6) as usize) |= 1u64 << (row & 63);
            }
            if (cls & 8) != 0 {
                let fx = xid_fxid_at((*f.hc).next, xmin);
                if fx > res.stripped {
                    res.stripped = fx;
                }
            }
            res.frozen += 1;
            *(*one).xmin.add(ru) = FROZEN_TRANSACTION_ID;
            *(*one).cmin.add(ru) = 0;
            *(*one).subxid.add(ru) = 0;
            return false;
        }
        if (cls & 3) == 2 {
            res.dead_dropped += 1;
        } else {
            res.aborted_dropped += 1;
        }
        if !f.fold_buf.is_null() {
            crate::f2b_scope_ffi::scope_lineage_api::sift_f2s_lineage_fold_add(
                f.fold_buf.cast(),
                f.part_gen,
                *(*one).tid.add(ru),
                f.granule,
                row as u16,
                SIFT_LINEAGE_ROW_DEL,
            );
        }
        sift_compact_drop_row_wide(f.rel, one, r, f.wide);
        true
    }
}

/// Reports row count and memory bytes of a `SiftRowBuf` (`sift_compact_rows_stat`).
///
/// # Safety
/// `rb`, `n`, and `mem_bytes` must be valid.
pub(crate) unsafe fn sift_compact_rows_stat(
    rb: *const CSiftRowBuf,
    n: *mut c_int,
    mem_bytes: *mut usize,
) {
    // SAFETY: `rb`, `n`, and `mem_bytes` are valid.
    unsafe {
        *n = (*rb).n;
        *mem_bytes = (*rb).mem_bytes as usize;
    }
}

/// Estimates average bytes per row in a `SiftRowBuf` (`sift_compact_row_bytes_of`).
///
/// # Safety
/// `rb` must be valid.
pub(crate) unsafe fn sift_compact_row_bytes_of(rb: *const CSiftRowBuf) -> usize {
    // SAFETY: `rb` is valid.
    unsafe {
        let r = &*rb;
        let slot = r.row_slot_bytes as usize;
        let base = (r.max.max(0) as usize).saturating_mul(slot);
        let extra = (r.mem_bytes as usize).saturating_sub(base);
        slot + extra / (r.n.max(1) as usize)
    }
}
