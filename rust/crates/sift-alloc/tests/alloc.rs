#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_alloc::{ArenaFull, BudgetClass, BumpArena, MemPressure};

#[test]
fn bump_alloc_align_rewind_reset() {
    let mut backing = [0xAAu8; 256];
    let mut arena = BumpArena::new(&mut backing);
    assert_eq!(arena.capacity(), 256);
    assert_eq!(arena.used(), 0);
    assert_eq!(arena.remaining(), 256);

    let m0 = arena.mark();
    let a = arena.alloc_bytes(3, 1).unwrap();
    assert_eq!(a.len(), 3);
    a.copy_from_slice(b"abc");

    let m1 = arena.mark();
    let b = arena.alloc_zeroed(16, 16).unwrap();
    assert_eq!((b.as_ptr() as usize) % 16, 0);
    assert!(b.iter().all(|&x| x == 0));

    let c = arena.alloc_copy(b"hello", 8).unwrap();
    assert_eq!((c.as_ptr() as usize) % 8, 0);
    assert_eq!(c, b"hello");

    arena.rewind(m1);
    assert_eq!(arena.used(), 3);

    arena.rewind(m0);
    assert_eq!(arena.used(), 0);

    let _ = arena.alloc_bytes(10, 1).unwrap();
    arena.reset();
    assert_eq!(arena.used(), 0);
}

#[test]
fn bump_arena_full_reports_exact_sizes() {
    let mut backing = [0u8; 32];
    let mut arena = BumpArena::new(&mut backing);
    let _ = arena.alloc_bytes(20, 1).unwrap();
    let err = arena.alloc_bytes(16, 1).unwrap_err();
    assert_eq!(
        err,
        ArenaFull {
            requested: 16,
            remaining: 12,
        }
    );
    assert_eq!(arena.used(), 20);
}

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
