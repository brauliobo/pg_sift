//! Format 1 maintenance (`src/col/f1/maint/*.c` cutover).

pub mod b2_fold;
pub mod b2_mnt;
pub mod b2_mnt_ops;
pub mod b2_mnt_ops2;
pub mod b2_mrg;
pub mod b2_mrg_exports;
pub mod b2_mrg_ops;
pub mod dv_net_orch;
pub mod fold;
pub mod inspect_orch;
mod merge;
pub mod merge_driver;
pub mod merge_exec;
pub mod merge_orch;
pub mod merge_out;
pub mod merge_step;
pub mod ops;
pub mod orch;
pub mod pick;
pub mod pick_orch;
pub mod scope_refill;
pub mod sql_worker;

use core::ffi::{CStr, c_char, c_int};
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicI64;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::{SIFT_CPOINT_BUILD_ROWS, SIFT_SEG_IMMUTABLE};

const SIFT_DIR_WIDE_MAX: u64 = 32_768;
const SIFT_SEG_ROOTS: u16 = 0x0004;
const MAINT_MEM_RATIO: f64 = 2.1;
const MAINT_HALF: f64 = 0.5;
const MAINT_BLOCK_READ: f64 = 20000.0;
const ROW_PRICE: f64 = 9000.0;
const UNIT_PRICE: f64 = 26000.0 + MAINT_BLOCK_READ;
const UNIT_ROW_PRICE: f64 = 20.0;
const SEG_PRICE: f64 = 15600.0;

#[unsafe(no_mangle)]
pub static sift_col_auto_merge_fragmentation: AtomicU64 = AtomicU64::new(2.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_auto_merge_buffer_pct: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_auto_merge_wal_pct: AtomicU64 = AtomicU64::new(5.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_unit_floor: AtomicI32 = AtomicI32::new(2048);

#[unsafe(no_mangle)]
pub static maint_part_kb: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static maint_merge_workers: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static maint_after_build: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static maint_redecided: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static maint_overlay_asked: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static maint_force_bounded: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static maint_pass_bytes: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
pub static maint_pass_gen: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_partition_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pass_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_floor_sbs: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_fold_counts: AtomicI64 = AtomicI64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_rollup_panic_armed: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_panic: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_record_partitions: AtomicBool = AtomicBool::new(true);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_error: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_refresh_sleep_armed: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_scope_merges: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_scope_merge_limit: AtomicI32 = AtomicI32::new(0);

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_part_kb_for(
    bytes: u64,
    vac_cap: u64,
    vac_limit_mb: c_int,
    maint_mem_bytes: usize,
) -> c_int {
    #[cfg(feature = "testing")]
    {
        let tkb = sift_test_col_partition_kb.load(Ordering::Relaxed);
        if tkb > 0 {
            return tkb;
        }
    }
    let mut kb: c_int = if bytes > vac_cap {
        vac_limit_mb.min(c_int::MAX / 1024) * 1024
    } else {
        0
    };
    let mem_kb = (((maint_mem_bytes * 2 / 5 / 1024) as f64) / MAINT_MEM_RATIO) as u64;
    if bytes / 1024 > mem_kb && (kb == 0 || mem_kb < kb as u64) {
        kb = mem_kb.min(c_int::MAX as u64) as c_int;
    }
    kb
}

/// # Safety
/// `e` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_is_partition(e: *const SiftSegEntry) -> bool {
    let kb = maint_part_kb.load(Ordering::Relaxed);
    // SAFETY: `e` is valid and non-null per caller contract.
    kb > 0 && unsafe { (*e).bytes } >= (kb as u64) * 512
}

/// # Safety
/// `seg`, `skip` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_overlay_rows(
    seg: *const SiftSegEntry,
    n: c_int,
    skip: *const SiftSegEntry,
    nskip: c_int,
) -> u64 {
    let segs = if n > 0 && !seg.is_null() {
        // SAFETY: `seg` has `n` valid elements.
        unsafe { core::slice::from_raw_parts(seg, n as usize) }
    } else {
        &[]
    };
    let skips = if nskip > 0 && !skip.is_null() {
        // SAFETY: `skip` has `nskip` valid elements.
        unsafe { core::slice::from_raw_parts(skip, nskip as usize) }
    } else {
        &[]
    };
    let mut largest = 0u64;
    for s in segs {
        if s.kind == SIFT_SEG_IMMUTABLE {
            largest = largest.max(s.ndocs);
        }
    }
    let mut rows = 0u64;
    for s in segs {
        if s.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        if skips.iter().any(|k| k.seg_gen == s.seg_gen) {
            continue;
        }
        if s.ndocs.saturating_mul(2) < largest {
            rows += s.ndocs;
        }
    }
    rows
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_part_count(
    live_bytes: u64,
    part_bytes: u64,
    key_cut: bool,
) -> u64 {
    if part_bytes == 0 {
        return 1;
    }
    if key_cut {
        let share = (part_bytes / 4 * 3).max(1);
        live_bytes.saturating_add(share - 1) / share
    } else {
        live_bytes.saturating_add(part_bytes / 2) / part_bytes
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_merge_parts(
    live_bytes: u64,
    live_rows: u64,
    part_bytes: u64,
    key_cut: bool,
) -> c_int {
    let base = if part_bytes > 0 {
        // SAFETY: pure arithmetic function.
        unsafe { sift_rs_maint_part_count(live_bytes, part_bytes, key_cut) }.max(1) as c_int
    } else {
        1
    };
    let by_rows = live_rows
        .saturating_add(SIFT_CPOINT_BUILD_ROWS - 1)
        .wrapping_div(SIFT_CPOINT_BUILD_ROWS)
        .min(SIFT_DIR_WIDE_MAX) as c_int;
    base.max(by_rows)
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_rows_sparse(rows: u64, sbs: u64, unit: u32) -> bool {
    unit > 0 && rows < sbs.saturating_mul(u64::from(unit)) / 2
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_unit_floor_applies(unit: u32, rows: u64, sbs: u64) -> bool {
    #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
    let mut least: u64 = 16;
    #[cfg(feature = "testing")]
    {
        let f = sift_test_col_floor_sbs.load(Ordering::Relaxed);
        if f > 0 {
            least = f as u64;
        }
    }
    // SAFETY: pure arithmetic helper.
    sbs >= least && unsafe { sift_rs_maint_rows_sparse(rows, sbs, unit) }
}

/// # Safety
/// `in_segs` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_segs_roots(in_segs: *const SiftSegEntry, n: c_int) -> bool {
    if n <= 0 || in_segs.is_null() {
        return true;
    }
    // SAFETY: `in_segs` has `n` valid entries.
    let s = unsafe { core::slice::from_raw_parts(in_segs, n as usize) };
    s.iter().all(|e| (e.flags & SIFT_SEG_ROOTS) != 0)
}

/// # Safety
/// `why` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_rewrite_all(why: *const c_char) -> bool {
    if why.is_null() {
        return false;
    }
    // SAFETY: `why` is a NUL-terminated C string.
    unsafe { CStr::from_ptr(why) }.to_bytes() != b"write buffer rows"
}

/// # Safety
/// `why` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_reindex_wanted(why: *const c_char) -> bool {
    if why.is_null() {
        return false;
    }
    // SAFETY: `why` is a NUL-terminated C string.
    let b = unsafe { CStr::from_ptr(why) }.to_bytes();
    b != b"write buffer rows" && b != b"overlay units" && b != b"scope segments"
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_overlay_worth(
    scans: f64,
    forced: bool,
    n: c_int,
    rows: u64,
    units: u64,
    sum: f64,
    cover: f64,
) -> bool {
    if forced {
        return scans > 0.0;
    }
    let spared = (sum - cover) / cover.max(1.0);
    let unit = UNIT_PRICE + UNIT_ROW_PRICE * (rows as f64) / (units.max(1) as f64);
    spared > 0.0
        && scans * (spared * unit + f64::from(n - 1) * SEG_PRICE)
            >= MAINT_HALF * ROW_PRICE * (rows as f64)
}
