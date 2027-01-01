use sift_abi::SiftStatus;
use sift_alloc::Budget;
use sift_host::SiftError;

#[test]
fn full_budget_reports_needed_and_free_bytes() {
    let full = SiftError::from(Budget::new(10).charge(11).unwrap_err());
    assert_eq!(full.status(), SiftStatus::ErrLimit);
    assert_eq!(full.to_string(), "memory budget is full (11 bytes needed, 10 free)");
}
