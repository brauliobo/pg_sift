//! C-ABI FFI exports for `SiftLazyFilter` (`src/col/f2/portable.h`),
//! replacing `src/col/f2/lazy.c`.

#[cfg(feature = "host-pg")]
use crate::host::{
    sift_afilt_dense, sift_afilt_granule_done, sift_afilt_init, sift_afilt_order,
    sift_afilt_record, sift_afilt_sample_cpu, sift_afilt_skipped,
};
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use core::ptr;

#[cfg(feature = "host-pg")]
const SIFT_LF_SPARSE_DIV: u32 = 8;

pub const SIFT_LF_SKIP: i32 = 0;
pub const SIFT_LF_SPARSE: i32 = 1;
pub const SIFT_LF_DENSE: i32 = 2;

pub use crate::host::SiftConjunctInit;

pub use crate::host::SiftConjunctState;

pub use crate::host::SiftAdaptiveFilter;

/// C-ABI mirror of `SiftLfOps` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLfOps {
    pub load: Option<unsafe extern "C" fn(*mut c_void, u32, *const i32, i32) -> u64>,
    pub load_whole: Option<unsafe extern "C" fn(*mut c_void, u32, bool, *mut u64) -> bool>,
    pub eval: Option<unsafe extern "C" fn(*mut c_void, u32, i32, u32, *mut u64, *mut u32) -> bool>,
    pub now_ns: Option<unsafe extern "C" fn(*mut c_void) -> f64>,
    pub chunk_len: Option<unsafe extern "C" fn(*mut c_void, u32, i32) -> u32>,
    pub runnable: Option<unsafe extern "C" fn(*mut c_void, u32, i32) -> bool>,
}

/// C-ABI mirror of `SiftLfResult` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLfResult {
    pub mode: i32,
    pub n_active: u32,
    pub filter_bytes: u64,
    pub dense_read: bool,
}

/// C-ABI mirror of `SiftLfStats` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLfStats {
    pub granules: u64,
    pub skipped: u64,
    pub sparse: u64,
    pub dense: u64,
    pub filter_bytes: u64,
    pub payload_bytes_read: u64,
    pub payload_bytes_saved: u64,
    pub whole_reads: u64,
    pub conjunct_runs: u64,
    pub conjunct_skips: u64,
}

/// C-ABI mirror of `SiftLazyFilter` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLazyFilter {
    pub af: SiftAdaptiveFilter,
    pub ops: *const SiftLfOps,
    pub ctx: *mut c_void,
    pub stats: SiftLfStats,
}

/// # Safety
/// `active` must hold `(nrows + 63) / 64` readable u64 words.
pub unsafe fn sift_lf_count(active: *const u64, nrows: u32) -> u32 {
    if active.is_null() || nrows == 0 {
        return 0;
    }
    let words = nrows.div_ceil(64) as usize;
    // SAFETY: `active` holds `words` readable u64s.
    let slice_w = unsafe { sift_pg_base::guard::opt_slice(active, words) };
    slice_w.iter().map(|w| w.count_ones()).sum()
}

/// # Safety
/// `lf`, `ops`, and `init` must be valid pointers (`init` holds `n` entries).
#[cfg(feature = "host-pg")]
pub unsafe extern "C" fn sift_lf_init(
    lf: *mut SiftLazyFilter,
    ops: *const SiftLfOps,
    ctx: *mut c_void,
    init: *const SiftConjunctInit,
    n: i32,
    io_cold: bool,
) {
    if lf.is_null() {
        return;
    }
    // SAFETY: zeroes `lf` and initializes `ops`, `ctx`, and adaptive filter.
    unsafe {
        *lf = sift_pg_base::zero::FromZeros::new_zeroed();
        (*lf).ops = ops;
        (*lf).ctx = ctx;
        sift_afilt_init((&raw mut (*lf).af), init, n, io_cold);
    }
}

/// # Safety
/// `lf` must be initialized by `sift_lf_init`; `active` must hold `(nrows + 63) / 64` u64s.
#[cfg(feature = "host-pg")]
pub unsafe extern "C" fn sift_lf_granule(
    lf: *mut SiftLazyFilter,
    g: u32,
    nrows: u32,
    active: *mut u64,
) -> SiftLfResult {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut r = SiftLfResult::default();
        if lf.is_null() {
            return r;
        }
        let lfr = &mut *lf;
        let ops = &*lfr.ops;
        let order = sift_afilt_order((&raw const lfr.af));
        let timed = sift_afilt_sample_cpu((&raw const lfr.af)) && ops.now_ns.is_some();
        let mut live = sift_lf_count(active, nrows);

        if live > 0
            && let Some(load_whole) = ops.load_whole
        {
            let dense = sift_afilt_dense((&raw const lfr.af));
            r.dense_read = load_whole(lfr.ctx, g, dense, &mut r.filter_bytes);
        }
        lfr.stats.whole_reads += u64::from(r.dense_read);

        for &slot in sift_pg_base::guard::opt_slice(order, lfr.af.n.max(0) as usize) {
            let before = live;
            let mut io = 0u32;
            if let Some(runnable) = ops.runnable {
                if !runnable(lfr.ctx, g, slot) {
                    continue;
                }
            }
            if live == 0 {
                sift_afilt_skipped((&raw mut lfr.af), slot);
                lfr.stats.conjunct_skips += 1;
                continue;
            }
            if !r.dense_read
                && let Some(load) = ops.load
            {
                let col_ptr = ptr::addr_of!((*lfr.af.st.add(slot as usize)).col);
                io = load(lfr.ctx, g, col_ptr, 1) as u32;
                r.filter_bytes += u64::from(io);
            }
            let t0 = if timed {
                if let Some(now_ns) = ops.now_ns {
                    now_ns(lfr.ctx)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            let Some(eval) = ops.eval else {
                continue;
            };
            if !eval(lfr.ctx, g, slot, nrows, active, &mut live) {
                continue;
            }
            let t1 = if timed {
                if let Some(now_ns) = ops.now_ns {
                    (now_ns(lfr.ctx)) - t0
                } else {
                    0.0
                }
            } else {
                0.0
            };
            sift_afilt_record((&raw mut lfr.af), slot, before, live, t1, io, nrows);
            lfr.stats.conjunct_runs += 1;
        }

        r.n_active = live;
        r.mode = if live == 0 {
            SIFT_LF_SKIP
        } else if live.saturating_mul(SIFT_LF_SPARSE_DIV) < nrows {
            SIFT_LF_SPARSE
        } else {
            SIFT_LF_DENSE
        };
        lfr.stats.granules += 1;
        lfr.stats.filter_bytes += r.filter_bytes;
        lfr.stats.skipped += u64::from(r.mode == SIFT_LF_SKIP);
        lfr.stats.sparse += u64::from(r.mode == SIFT_LF_SPARSE);
        lfr.stats.dense += u64::from(r.mode == SIFT_LF_DENSE);
        sift_afilt_granule_done((&raw mut lfr.af), live > 0);
        r
    }
}
sift_pg_base::from_zeros!(SiftLazyFilter);
