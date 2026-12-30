use core::ffi::c_char;
use sift_plan_ir::{PlanDecision, QueryIr, StoreCatalogSnapshot};
use sift_planner::CteTrialDriver;
pub use sift_planner::abi_ir::{
    SiftRsPathCost, SiftRsPgCaps, SiftRsPgCostParams, SiftRsPlannerConfig, decode_hook_stage,
};
#[derive(Debug)]
pub struct SiftRsQueryIr {
    pub inner: QueryIr,
}
#[derive(Debug)]
pub struct SiftRsCatalog {
    pub inner: StoreCatalogSnapshot,
}
#[derive(Debug)]
pub struct SiftRsPlanDecision {
    pub inner: PlanDecision,
}
#[derive(Debug)]
pub struct SiftRsCteDriver {
    pub inner: CteTrialDriver,
}
#[cfg(feature = "host-pg")]
pub fn guard_or<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    crate::ffi_catch_or!(fallback, f())
}
pub unsafe fn c_bytes_to_string(ptr: *const c_char, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let bytes = unsafe { crate::guard::opt_slice(ptr.cast::<u8>(), len) };
    String::from_utf8_lossy(bytes).into_owned()
}
pub unsafe fn drop_boxed<T>(ptr: *mut T) {
    unsafe { sift_pg_base::guard::drop_raw_box(ptr) };
}
