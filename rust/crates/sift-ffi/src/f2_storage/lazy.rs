//! C-ABI FFI exports for `SiftLazyFilter` (`src/col/f2/lazy.h`),
//! replacing `src/col/f2/lazy.c`.

#[cfg(feature = "host-pg")]
use crate::agg_plan_ffi::filter_adapt::{
    sift_afilt_dense, sift_afilt_granule_done, sift_afilt_init, sift_afilt_order,
    sift_afilt_record, sift_afilt_sample_cpu, sift_afilt_skipped,
};
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use core::ptr;
use core::slice;

#[cfg(feature = "host-pg")]
const SIFT_LF_SPARSE_DIV: u32 = 8;

pub const SIFT_LF_SKIP: i32 = 0;
pub const SIFT_LF_SPARSE: i32 = 1;
pub const SIFT_LF_DENSE: i32 = 2;

/// C-ABI mirror of `SiftConjunctInit` in `src/agg/filter_adapt.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConjunctInit {
    pub col: i32,
    pub barrier_group: u8,
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// C-ABI mirror of `SiftConjunctState` in `src/agg/filter_adapt.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConjunctState {
    pub col: i32,
    pub barrier_group: u8,
    pub seen: bool,
    pub seen_cpu: bool,
    pub pass: f64,
    pub cpu: f64,
    pub io: f64,
    pub total_rows_in: u64,
    pub total_rows_out: u64,
    pub total_skipped: u64,
}

/// C-ABI mirror of `SiftAdaptiveFilter` in `src/agg/filter_adapt.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAdaptiveFilter {
    pub n: i32,
    pub io_cold: bool,
    pub order: *mut i32,
    pub cur: *mut i32,
    pub seg_start: *mut i32,
    pub seg_end: *mut i32,
    pub explore_cursor: i32,
    pub explore_slot: i32,
    pub granules_seen: u32,
    pub n_reorders: u32,
    pub window: u32,
    pub st: *mut SiftConjunctState,
}

/// C-ABI mirror of `SiftLfOps` in `src/col/f2/lazy.h`.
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

/// C-ABI mirror of `SiftLfResult` in `src/col/f2/lazy.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLfResult {
    pub mode: i32,
    pub n_active: u32,
    pub filter_bytes: u64,
    pub dense_read: bool,
}

/// C-ABI mirror of `SiftLfStats` in `src/col/f2/lazy.h`.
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

/// C-ABI mirror of `SiftLazyFilter` in `src/col/f2/lazy.h`.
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lf_count(active: *const u64, nrows: u32) -> u32 {
    if active.is_null() || nrows == 0 {
        return 0;
    }
    let words = nrows.div_ceil(64) as usize;
    // SAFETY: `active` holds `words` readable u64s.
    let slice_w = unsafe { slice::from_raw_parts(active, words) };
    slice_w.iter().map(|w| w.count_ones()).sum()
}

/// # Safety
/// `lf`, `ops`, and `init` must be valid pointers (`init` holds `n` entries).
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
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
        ptr::write_bytes(lf, 0, 1);
        (*lf).ops = ops;
        (*lf).ctx = ctx;
        sift_afilt_init((&raw mut (*lf).af).cast(), init.cast(), n, io_cold);
    }
}

/// # Safety
/// `lf` must be initialized by `sift_lf_init`; `active` must hold `(nrows + 63) / 64` u64s.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lf_granule(
    lf: *mut SiftLazyFilter,
    g: u32,
    nrows: u32,
    active: *mut u64,
) -> SiftLfResult {
    let mut r = SiftLfResult::default();
    if lf.is_null() {
        return r;
    }
    // SAFETY: `lf` is valid and initialized.
    let lfr = unsafe { &mut *lf };
    // SAFETY: `lfr.ops` was set by `sift_lf_init`.
    let ops = unsafe { &*lfr.ops };
    // SAFETY: `lfr.af` is valid.
    let order = unsafe { sift_afilt_order((&raw const lfr.af).cast()) };
    // SAFETY: `lfr.af` is valid.
    let timed =
        unsafe { sift_afilt_sample_cpu((&raw const lfr.af).cast()) } && ops.now_ns.is_some();
    // SAFETY: `active` holds `(nrows + 63) / 64` u64s.
    let mut live = unsafe { sift_lf_count(active, nrows) };

    if live > 0
        && let Some(load_whole) = ops.load_whole
    {
        // SAFETY: `lfr.af` is valid; callback contract upheld by caller.
        let dense = unsafe { sift_afilt_dense((&raw const lfr.af).cast()) };
        // SAFETY: invokes caller's `load_whole` callback.
        r.dense_read = unsafe { load_whole(lfr.ctx, g, dense, &mut r.filter_bytes) };
    }
    lfr.stats.whole_reads += u64::from(r.dense_read);

    for i in 0..(lfr.af.n.max(0) as usize) {
        // SAFETY: `order` holds `lfr.af.n` entries.
        let slot = unsafe { *order.add(i) };
        let before = live;
        let mut io = 0u32;
        if let Some(runnable) = ops.runnable {
            // SAFETY: invokes caller's `runnable` callback.
            if !unsafe { runnable(lfr.ctx, g, slot) } {
                continue;
            }
        }
        if live == 0 {
            // SAFETY: `lfr.af` is valid and `slot < lfr.af.n`.
            unsafe { sift_afilt_skipped((&raw mut lfr.af).cast(), slot) };
            lfr.stats.conjunct_skips += 1;
            continue;
        }
        if !r.dense_read
            && let Some(load) = ops.load
        {
            // SAFETY: `lfr.af.st` holds `lfr.af.n` entries.
            let col_ptr = unsafe { ptr::addr_of!((*lfr.af.st.add(slot as usize)).col) };
            // SAFETY: invokes caller's `load` callback.
            io = unsafe { load(lfr.ctx, g, col_ptr, 1) } as u32;
            r.filter_bytes += u64::from(io);
        }
        let t0 = if timed {
            if let Some(now_ns) = ops.now_ns {
                // SAFETY: invokes caller's `now_ns` callback.
                unsafe { now_ns(lfr.ctx) }
            } else {
                0.0
            }
        } else {
            0.0
        };
        let Some(eval) = ops.eval else {
            continue;
        };
        // SAFETY: invokes caller's `eval` callback.
        if !unsafe { eval(lfr.ctx, g, slot, nrows, active, &mut live) } {
            continue;
        }
        let t1 = if timed {
            if let Some(now_ns) = ops.now_ns {
                // SAFETY: invokes caller's `now_ns` callback.
                (unsafe { now_ns(lfr.ctx) }) - t0
            } else {
                0.0
            }
        } else {
            0.0
        };
        // SAFETY: `lfr.af` is valid.
        unsafe { sift_afilt_record((&raw mut lfr.af).cast(), slot, before, live, t1, io, nrows) };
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
    // SAFETY: `lfr.af` is valid.
    unsafe { sift_afilt_granule_done((&raw mut lfr.af).cast(), live > 0) };
    r
}
