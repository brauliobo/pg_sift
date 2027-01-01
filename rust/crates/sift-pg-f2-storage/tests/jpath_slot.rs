#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_f2_storage::storage::store::jpath_slot::{JpathKey, JpathShmSlot};

fn key(first: u64, last: u64) -> JpathKey {
    JpathKey { manifest_version: first, schema_hash: last as u32, ..JpathKey::default() }
}

#[test]
fn a_reader_never_sees_a_mix_of_two_writes() {
    let (slot, done) = (JpathShmSlot::default(), AtomicBool::new(false));
    assert!(slot.is_empty());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for round in 0..200_000 {
                let (value, covered) = if round % 2 == 0 { (1, true) } else { (2, false) };
                slot.store(&key(value, value), covered);
            }
            done.store(true, Ordering::Release);
        });
        while !done.load(Ordering::Acquire) {
            assert_ne!(slot.load(&key(1, 1)), Some(false));
            assert_ne!(slot.load(&key(2, 2)), Some(true));
            assert_eq!(slot.load(&key(1, 2)), None);
            assert_eq!(slot.load(&key(2, 1)), None);
        }
    });
    assert_eq!(slot.load(&key(2, 2)), Some(false));
}
