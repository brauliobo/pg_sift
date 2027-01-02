use sift_f2_wire::scan_cost::{self, ScanCost, ScanCostIn};
pub extern "C" fn sift_scattered_in_hit(sel: f64) -> f64 {
    scan_cost::scattered_in_hit(sel)
}
pub extern "C" fn sift_scan_cost_of(input: &ScanCostIn, out: &mut ScanCost) {
    *out = scan_cost::scan_cost(input);
}
