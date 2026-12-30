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
