use core::mem::size_of;
use sift_table_f2::{PartEscEntry, RowLockEntry};

#[test]
fn abi_sizes() {
    assert_eq!(size_of::<RowLockEntry>(), 128);
    assert_eq!(size_of::<PartEscEntry>(), 64);
}
