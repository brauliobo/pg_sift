//! The key journal over in-memory slot pages: spilling across the 16 slots,
//! reclaiming aborted records, evicting the oldest, trimming, legacy pages and
//! the held records of a transaction.

use sift_f2_wire::key_journal::precedes;

#[test]
fn transaction_ids_compare_modulo_their_width() {
    assert!(precedes(u32::MAX - 1, 5));
    assert!(!precedes(5, u32::MAX - 1));
    assert!(precedes(2, u32::MAX));
}
