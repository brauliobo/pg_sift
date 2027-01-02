use sift_f2_manifest::col_delta_helpers::xid_fxid_at;
use sift_f2_manifest::fold_entry;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};

const FROZEN: u64 = 2;
const REAL: u64 = 500;

fn part(part_gen: u64, min_xid: u64) -> SiftPartDesc {
    SiftPartDesc { part_gen, header_blk: 10 + part_gen as u32, min_xid, max_xid: min_xid, ..SiftPartDesc::default() }
}

#[test]
fn partition_entry_keeps_the_real_writer() {
    for min_xids in [&[REAL][..], &[FROZEN, REAL], &[REAL, FROZEN], &[0, FROZEN, REAL + 1, REAL]] {
        let parts: Vec<_> = (1..).zip(min_xids).map(|(g, &x)| part(g, x)).collect();
        let mut entry = SiftPartitionEntry::default();
        fold_entry(&mut entry, &parts);
        assert_eq!(entry.min_xid, REAL, "{min_xids:?}");
    }
}

#[test]
fn xid_fxid_at_handles_wraparound_future_and_frozen() {
    let cases = [
        (1u32, 1000u32, 900u32, 1u32),
        (1, 1000, 1000, 1),
        (1, 1000, 1500, 1),
        (1, 1000, 4_000_000_000, 0),
        (1, 4_294_967_290, 20, 2),
    ];
    for (epoch, next_xid, xid, want_epoch) in cases {
        let next = (u64::from(epoch) << 32) | u64::from(next_xid);
        let fxid = xid_fxid_at(next, xid);
        assert_eq!(((fxid >> 32) as u32, fxid as u32), (want_epoch, xid));
    }
    let next = (1u64 << 32) | 1000;
    let horizon = (1u64 << 32) | 900;
    assert_eq!(xid_fxid_at(next, FROZEN as u32), FROZEN);
    assert!(xid_fxid_at(next, FROZEN as u32) < horizon);
    assert!(xid_fxid_at(next, 1500) >= horizon);
}
