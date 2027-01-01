#![cfg(feature = "host-pg")]

#[path = "../src/preagg/sorted.rs"]
mod sorted;

use sorted::sorted_record;

#[test]
fn sorted_records_require_exact_size() {
    let bytes = [core::mem::MaybeUninit::new(1u8); 10];
    unsafe {
        assert!(sorted_record::<u64>(&bytes[..7]).is_err());
        assert!(sorted_record::<u64>(&bytes[..9]).is_err());
        assert_eq!(sorted_record::<u64>(&bytes[1..9]).ok(), Some(u64::from_ne_bytes([1; 8])));
    }
}
