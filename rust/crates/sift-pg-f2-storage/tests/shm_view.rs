#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::cell::UnsafeCell;
use core::sync::atomic::AtomicU64;
use sift_pg_f2_storage::manifest::core_f2_dsm_rt::{attach_mc_table, attach_shm_slice, attach_shm_typed};

#[repr(C, align(8))]
struct SampleShm {
    version: AtomicU64,
    count: AtomicU64,
}

#[test]
fn shm_attach_rejects_wrong_size_and_alignment() {
    #[repr(align(16))]
    struct Buf([UnsafeCell<u8>; 32]);
    let buf = Buf([const { UnsafeCell::new(0) }; 32]);

    // Too small for SampleShm (16 bytes).
    let err = attach_shm_typed::<SampleShm>(&buf.0[..8]).err().expect("short buffer must error");
    assert!(err.to_string().contains("too small"));

    // Misaligned for align(8).
    let err = attach_shm_typed::<SampleShm>(&buf.0[1..17]).err().expect("misaligned buffer must error");
    assert!(err.to_string().contains("misaligned"));

    // Valid aligned buffer succeeds.
    let view = attach_shm_typed::<SampleShm>(&buf.0[..16]).expect("valid buffer must attach");
    assert_eq!(view.version.load(core::sync::atomic::Ordering::Relaxed), 0);

    // Slice attach rejects wrong size.
    let err = attach_shm_slice::<SampleShm>(&buf.0[..24], 2).err().expect("short slice must error");
    assert!(err.to_string().contains("too small"));
    let slice = attach_shm_slice::<SampleShm>(&buf.0[..32], 2).expect("valid slice must attach");
    assert_eq!(slice.len(), 2);

    // Manifest combiner table rejects wrong size.
    let err = attach_mc_table(&buf.0[..32]).err().expect("short combiner table must error");
    assert!(err.to_string().contains("too small"));
}
