//! Backend-local memo registry for `sift_agg_lateral_memo_*` backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::lateral_memo_ops`.

use core::cell::RefCell;
use core::ffi::c_void;

use sift_agg_vexpr::lateral_memo_ops::LateralMemoRegistry;

thread_local! {
    static LAT_MEMO: RefCell<LateralMemoRegistry> = RefCell::new(LateralMemoRegistry::new());
}

/// C-ABI transfer struct matching `SiftAggLatDimPlan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLatDimPlan {
    pub sub: *mut c_void,
    pub subpath: *mut c_void,
}

/// C-ABI transfer struct matching `SiftAggLatKeyedPlan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLatKeyedPlan {
    pub planned: *mut c_void,
    pub final_path: *mut c_void,
    pub outerjoinpath: *mut c_void,
    pub run_cost: f64,
}

pub(crate) fn lat_memo_with_reg<R>(f: impl FnOnce(&mut LateralMemoRegistry) -> R) -> R {
    LAT_MEMO.with(|m| f(&mut m.borrow_mut()))
}

/// Removes `glob` from the thread-local lateral memo registry on PG context reset.
pub(crate) extern "C" fn sift_rs_lat_memo_gone(glob: *mut c_void) {
    LAT_MEMO.with(|m| m.borrow_mut().remove_glob(glob as u64));
}

/// Direct export of `sift_agg_lateral_memo_note_dim_plan` (testing build).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_lateral_memo_note_dim_plan() {
    LAT_MEMO.with(|m| m.borrow_mut().note_dim_plan());
}

/// Reads and optionally resets lateral memo statistics (`sift_test_lateral_plan_stats`).
///
/// # Safety
/// `out` covers 4 writable `i64` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lat_memo_take_stats(reset: bool, out: *mut i64) {
    let (a, b, c, d) = LAT_MEMO.with(|m| m.borrow_mut().take_stats(reset));
    // SAFETY: `out` covers 4 writable `i64` entries.
    let dst = unsafe { crate::guard::opt_slice_mut(out, 4) };
    if dst.len() == 4 {
        dst[0] = a;
        dst[1] = b;
        dst[2] = c;
        dst[3] = d;
    }
}
