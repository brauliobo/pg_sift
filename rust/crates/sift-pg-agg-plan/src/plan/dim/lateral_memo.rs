use core::ffi::c_void;
use sift_agg_vexpr::lateral_memo::LateralMemoRegistry;
sift_pg_base::pg_backend_local! {
    static LAT_MEMO: LateralMemoRegistry = LateralMemoRegistry::new();
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLatDimPlan {
    pub sub: *mut c_void,
    pub subpath: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLatKeyedPlan {
    pub planned: *mut c_void,
    pub final_path: *mut c_void,
    pub outerjoinpath: *mut c_void,
    pub run_cost: f64,
}
pub fn lat_memo_with_reg<R>(f: impl FnOnce(&LateralMemoRegistry) -> R) -> R {
    LAT_MEMO.with(f)
}
pub(crate) unsafe extern "C-unwind" fn sift_rs_lat_memo_gone(glob: *mut c_void) {
    LAT_MEMO.with(|m| m.remove_glob(glob as u64));
}
#[cfg(feature = "testing")]
pub fn sift_agg_lateral_memo_note_dim_plan() {
    LAT_MEMO.with(|m| m.note_dim_plan());
}
pub unsafe extern "C" fn sift_rs_lat_memo_take_stats(reset: bool, out: *mut i64) {
    let (a, b, c, d) = LAT_MEMO.with(|m| m.take_stats(reset));
    let dst = unsafe { crate::guard::opt_slice_mut(out, 4) };
    if dst.len() == 4 {
        dst[0] = a;
        dst[1] = b;
        dst[2] = c;
        dst[3] = d;
    }
}
