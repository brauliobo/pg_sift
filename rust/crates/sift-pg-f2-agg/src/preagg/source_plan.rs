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
    // SAFETY: `LATE_STATS_SHARED` and `sift_dsm_try` return null or a DSM-backed `LateStatsBank` valid for backend lifetime.
    unsafe {
        let cur = LATE_STATS_SHARED.load(Ordering::Acquire);
        if !cur.is_null() || LATE_STATS_UNAVAILABLE.load(Ordering::Acquire) {
            return cur.as_ref().unwrap_or(&LOCAL_LATE_STATS);
        }
        let p = (crate::host().sift_dsm_try)(
            c"sift_exec_late_stats_1".as_ptr(),
            size_of::<LateStatsBank>(),
            exec_late_dsm_init,
        )
        .cast::<LateStatsBank>();
        if p.is_null() {
            LATE_STATS_UNAVAILABLE.store(true, Ordering::Release);
            &LOCAL_LATE_STATS
        } else {
            LATE_STATS_SHARED.store(p, Ordering::Release);
            &*p
        }
    }
}

#[cfg(feature = "testing")]
pub extern "C" fn sift_exec_late_stat_add(id: c_int, n: u64) {
    exec_late_shared().add(id, n);
}

#[cfg(feature = "testing")]
pub extern "C" fn sift_exec_late_stats_read_all(reset: bool, out: Option<&mut [u64; SIFT_EL_COUNT]>) {
    if let Some(out) = out {
        *out = exec_late_shared().snapshot(reset);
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
