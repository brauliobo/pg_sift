//! C ABI of the arithmetic of `cost_model.h`.

use sift_f2_wire::scan_cost::{self, ScanCost, ScanCostIn};

#[unsafe(no_mangle)]
pub extern "C" fn sift_scattered_in_hit(sel: f64) -> f64 {
    scan_cost::scattered_in_hit(sel)
}

/// # Safety
/// `input` is readable and `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scan_cost_of(input: *const ScanCostIn, out: *mut ScanCost) {
    // SAFETY: the caller's contract above.
    unsafe { *out = scan_cost::scan_cost(&*input) };
}
