#![cfg(feature = "host-pg")]

use core::mem::MaybeUninit;
use sift_pg_f2_agg::preagg::scope::CSiftPreaggGroupHdr;

#[test]
fn new_cell_initializes_only_its_own_storage() {
    for len in [0, 48, 96, 176] {
        let mut header = MaybeUninit::uninit();
        let mut buf = [MaybeUninit::uninit(); 178];
        buf[0].write(91);
        buf[len + 1].write(93);
        CSiftPreaggGroupHdr::init_live_cell(&mut header, &mut buf[1..1 + len], 2, &[-1, 0, 7]);
        // SAFETY: init_live_cell initializes the header and payload, and both canaries were written above.
        let (group, bytes) = unsafe { (header.assume_init(), buf[..len + 2].assume_init_ref()) };
        assert_eq!(
            (group.row_count, group.flags, group.pad, group.pad2),
            (0, 0, 0, 0)
        );
        assert_eq!(group.dim_null_mask, 2);
        assert_eq!(group.keys[..3], [-1, 0, 7]);
        assert!(group.keys[3..].iter().all(|&k| k == 0));
        assert_eq!((bytes[0], bytes[len + 1]), (91, 93));
        assert!(bytes[1..len + 1].iter().all(|&b| b == 0));
    }
}
