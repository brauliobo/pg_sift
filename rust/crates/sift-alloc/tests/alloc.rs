use sift_alloc::{BudgetClass, MemPressure};

#[test]
fn budget_and_pressure_conversions() {
    assert_eq!(BudgetClass::from_u8(0), Some(BudgetClass::WorkMem));
    assert_eq!(BudgetClass::from_u8(1), Some(BudgetClass::HashMem));
    assert_eq!(BudgetClass::from_u8(2), Some(BudgetClass::MaintMem));
    assert_eq!(BudgetClass::from_u8(3), None);

    assert_eq!(MemPressure::from_u8(0), MemPressure::Ok);
    assert_eq!(MemPressure::from_u8(1), MemPressure::Soft);
    assert_eq!(MemPressure::from_u8(2), MemPressure::Hard);
    assert_eq!(MemPressure::from_u8(99), MemPressure::Hard);
    assert!(MemPressure::Ok < MemPressure::Soft && MemPressure::Soft < MemPressure::Hard);
}
