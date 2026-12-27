use core::mem::size_of;
use sift_table_f2::{
    LockConflictMatrix, LockTupleMode, PartEscEntry, RowLockEntry, esc_coarse_modes,
    esc_intent_modes, esc_modes_conflict,
};

#[test]
fn abi_and_conflict_matrix_exact_pg_parity() {
    assert_eq!(size_of::<RowLockEntry>(), 128);
    assert_eq!(size_of::<PartEscEntry>(), 64);

    let all = [
        LockTupleMode::KeyShare,
        LockTupleMode::Share,
        LockTupleMode::NoKeyExclusive,
        LockTupleMode::Exclusive,
    ];
    for a in all {
        for b in all {
            let expected = LockConflictMatrix::conflicts(a, b);
            // Coarse(a) vs Intent(b) must match exact heap tuple conflict matrix!
            let coarse_vs_intent = esc_modes_conflict(esc_coarse_modes(a), esc_intent_modes(b));
            let intent_vs_coarse = esc_modes_conflict(esc_intent_modes(a), esc_coarse_modes(b));
            assert_eq!(
                coarse_vs_intent, expected,
                "coarse({a:?}) vs intent({b:?}) mismatch"
            );
            assert_eq!(
                intent_vs_coarse, expected,
                "intent({a:?}) vs coarse({b:?}) mismatch"
            );
        }
    }
}
