#[cfg(feature = "testing")]
use core::ffi::c_void;
use core::ffi::{CStr, c_int};
#[cfg(feature = "testing")]
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicPtr};

use sift_f2_agg::preagg::source_rank::cube_has_cal_leaf;
#[cfg(feature = "testing")]
use sift_f2_agg::preagg::source_rank::{LateStatsBank, SIFT_EL_COUNT};

use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};

#[cfg(feature = "testing")]
static LOCAL_LATE_STATS: LateStatsBank = LateStatsBank::new();

#[cfg(feature = "testing")]
static LATE_STATS_SHARED: AtomicPtr<LateStatsBank> = AtomicPtr::new(ptr::null_mut());
#[cfg(feature = "testing")]
static LATE_STATS_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "testing")]
unsafe extern "C" fn exec_late_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `ptr` points to DSM allocation of `SIFT_EL_COUNT * 8` bytes.
    unsafe { ptr.cast::<LateStatsBank>().write(LateStatsBank::new()) };
}

#[cfg(feature = "testing")]
fn exec_late_shared() -> &'static LateStatsBank {
    let cur = LATE_STATS_SHARED.load(Ordering::Acquire);
    if !cur.is_null() || LATE_STATS_UNAVAILABLE.load(Ordering::Acquire) {
        return unsafe { cur.as_ref() }.unwrap_or(&LOCAL_LATE_STATS);
    }
    // SAFETY: requests process-shared DSM segment for `SIFT_EL_COUNT` u64 counters.
    let p = unsafe {
        (crate::host().sift_dsm_try)(c"sift_exec_late_stats_1".as_ptr(), size_of::<LateStatsBank>(), exec_late_dsm_init)
            .cast::<LateStatsBank>()
    };
    if p.is_null() {
        LATE_STATS_UNAVAILABLE.store(true, Ordering::Release);
    } else {
        LATE_STATS_SHARED.store(p, Ordering::Release);
    }
    unsafe { p.as_ref() }.unwrap_or(&LOCAL_LATE_STATS)
}

#[cfg(feature = "testing")]
pub extern "C" fn sift_exec_late_stat_add(id: c_int, n: u64) {
    exec_late_shared().add(id, n);
}

#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_exec_late_stats_read_all(reset: bool, out: *mut i64) {
    if !out.is_null() {
        unsafe { out.cast::<[u64; SIFT_EL_COUNT]>().write(exec_late_shared().snapshot(reset)) };
    }
}

pub(crate) fn sift_preagg_fallback_slug(reason: u32) -> Option<&'static CStr> {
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
        return None;
    }
    Some(SLUGS.get(reason as usize).copied().unwrap_or(c"unknown"))
}

pub fn sift_preagg_cube_has_cal_leaf(
    cd: &CSiftPreaggCubeDesc,
    leaf: c_int,
    target_stride: i64,
    date_source: bool,
) -> bool {
    let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    cube_has_cal_leaf(&cd.dim_leaf[..nd], &cd.dim_kind[..nd], leaf, target_stride, date_source)
}
