pub use sift_planner::abi_ir::{SiftRsPgCaps, SiftRsPgCostParams};
#[cfg(feature = "host-pg")]
pub fn guard_or<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    crate::ffi_catch_or!(fallback, f())
}
