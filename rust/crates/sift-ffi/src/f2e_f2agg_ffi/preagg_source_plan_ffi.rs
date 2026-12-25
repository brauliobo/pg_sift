//! Direct C-ABI FFI cutover for `late_stats.c` plus `sift_preagg_fallback_slug`
//! and `sift_preagg_cube_has_cal_leaf` (`preagg_source.c`).

#[cfg(feature = "testing")]
use core::ffi::c_void;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicPtr};
use core::sync::atomic::{AtomicU64, Ordering};

use sift_f2_agg::preagg::source_rank::{LateStatsBank, SIFT_EL_COUNT, cube_has_cal_leaf};

use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::guard::opt_slice_mut;

static LOCAL_LATE_STATS: LateStatsBank = LateStatsBank::new();

/// # Safety
/// `shared` must point to at least `SIFT_EL_COUNT` writable `u64`s when non-null.
pub unsafe fn sift_f2rs_late_stats_init(shared: *mut u64) {
    if shared.is_null() {
        return;
    }
    // SAFETY: `shared` covers `SIFT_EL_COUNT` aligned `u64` entries in DSM.
    let sl = unsafe { opt_slice_mut(shared, SIFT_EL_COUNT) };
    sl.fill(0);
}

/// # Safety
/// `shared` must be null or point to `SIFT_EL_COUNT` aligned `u64` entries in DSM.
pub unsafe fn sift_f2rs_late_stats_add(shared: *mut u64, id: i32, n: u64) {
    if n == 0 || id < 0 || (id as usize) >= SIFT_EL_COUNT {
        return;
    }
    if !shared.is_null() {
        // SAFETY: `shared + id` points to an initialized DSM `pg_atomic_uint64`.
        let atom = unsafe { AtomicU64::from_ptr(shared.add(id as usize)) };
        atom.fetch_add(n, Ordering::Relaxed);
    } else {
        LOCAL_LATE_STATS.add(id, n);
    }
}

/// # Safety
/// `shared` may be null or cover `SIFT_EL_COUNT` DSM `u64`s; `out` must cover `SIFT_EL_COUNT` `u64`s.
pub unsafe fn sift_f2rs_late_stats_read(shared: *mut u64, reset: bool, out: *mut u64) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out` covers `SIFT_EL_COUNT` writable entries.
    let dst = unsafe { opt_slice_mut(out, SIFT_EL_COUNT) };
    if !shared.is_null() {
        for (i, slot) in dst.iter_mut().enumerate() {
            // SAFETY: `shared + i` points to a DSM `pg_atomic_uint64`.
            let atom = unsafe { AtomicU64::from_ptr(shared.add(i)) };
            *slot = if reset {
                atom.swap(0, Ordering::Relaxed)
            } else {
                atom.load(Ordering::Relaxed)
            };
        }
    } else {
        dst.copy_from_slice(&LOCAL_LATE_STATS.snapshot(reset));
    }
}

#[cfg(feature = "testing")]
static LATE_STATS_SHARED: AtomicPtr<u64> = AtomicPtr::new(ptr::null_mut());
#[cfg(feature = "testing")]
static LATE_STATS_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "testing")]
use crate::r3_csys_ffi::dsmreg_entry::sift_dsm_try;

#[cfg(feature = "testing")]
unsafe extern "C" fn exec_late_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `ptr` points to DSM allocation of `SIFT_EL_COUNT * 8` bytes.
    unsafe { sift_f2rs_late_stats_init(ptr.cast::<u64>()) };
}

#[cfg(feature = "testing")]
fn exec_late_shared() -> *mut u64 {
    let cur = LATE_STATS_SHARED.load(Ordering::Acquire);
    if !cur.is_null() || LATE_STATS_UNAVAILABLE.load(Ordering::Acquire) {
        return cur;
    }
    // SAFETY: requests process-shared DSM segment for `SIFT_EL_COUNT` u64 counters.
    let p = unsafe {
        sift_dsm_try(
            c"sift_exec_late_stats_1".as_ptr(),
            SIFT_EL_COUNT * core::mem::size_of::<u64>(),
            exec_late_dsm_init,
        )
        .cast::<u64>()
    };
    if p.is_null() {
        LATE_STATS_UNAVAILABLE.store(true, Ordering::Release);
    } else {
        LATE_STATS_SHARED.store(p, Ordering::Release);
    }
    p
}

/// Increments a test-only late execution counter (`sift_exec_late_stat_add`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_exec_late_stat_add(id: c_int, n: u64) {
    let shared = exec_late_shared();
    // SAFETY: `shared` is null or points to `SIFT_EL_COUNT` DSM u64s.
    unsafe { sift_f2rs_late_stats_add(shared, id, n) };
}

/// Reads and optionally resets all `SIFT_EL_COUNT` late execution counters (`sift_exec_late_stats_read_all`).
///
/// # Safety
/// `out` must point to at least `SIFT_EL_COUNT` writable `i64` entries.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exec_late_stats_read_all(reset: bool, out: *mut i64) {
    let shared = exec_late_shared();
    // SAFETY: `shared` is null or DSM segment; `out` has `SIFT_EL_COUNT` writable `i64`s.
    unsafe { sift_f2rs_late_stats_read(shared, reset, out.cast::<u64>()) };
}

/// Direct C-ABI export replacing `sift_preagg_fallback_slug` in `preagg_source.c`.
pub(crate) fn sift_preagg_fallback_slug(reason: u32) -> *const c_char {
    const SLUGS: [&CStr; 20] = [
        c"",
        c"pending_delete",
        c"col_delta_pending_delete",
        c"col_delta_unapplied",
        c"part_not_stored",
        c"record_uncovered",
        c"granule_not_stored",
        c"col_delta_mismatch",
        c"dv_mismatch",
        c"dv_unsettled",
        c"part_bind_failed",
        c"preds_unanswerable",
        c"empty_cells",
        c"live_prepare_failed",
        c"fold_failed",
        c"per_row_visibility",
        c"granule_not_visible",
        c"part_multi_granule",
        c"stored_open_failed",
        c"stored_quals_unusable",
    ];
    if reason == 0 {
        return ptr::null();
    }
    SLUGS
        .get(reason as usize)
        .copied()
        .unwrap_or(c"unknown")
        .as_ptr()
}

/// Direct C-ABI export replacing `sift_preagg_cube_has_cal_leaf` in `preagg_source.c`.
///
/// # Safety
/// `cd` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cube_has_cal_leaf(
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
    target_stride: i64,
    date_source: bool,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
    cube_has_cal_leaf(
        &cdr.dim_leaf[..nd],
        &cdr.dim_kind[..nd],
        leaf,
        target_stride,
        date_source,
    )
}
