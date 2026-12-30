use sift_f2_manifest::edit::apply_full_partlist_edit;
use sift_f2_manifest::fold_entry;
use sift_f2_manifest::tree_tail::eval_fast_add_path;
use sift_f2_manifest::wire::{SIFT_PARTLIST_CAP, SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};

const FROZEN: u64 = 2;
const REAL: u64 = 500;

fn part(part_gen: u64, min_xid: u64) -> SiftPartDesc {
    SiftPartDesc { part_gen, header_blk: 10 + part_gen as u32, min_xid, max_xid: min_xid, ..SiftPartDesc::default() }
}

fn full(min_xids: &[u64]) -> u64 {
    let parts: Vec<_> = (1..).zip(min_xids).map(|(g, &x)| part(g, x)).collect();
    let mut ent = SiftPartitionEntry::default();
    let none = SiftColDeltaAnchor::none();
    apply_full_partlist_edit(true, false, &mut ent, Vec::new(), &[], &[], None, &parts, false, none, none, 0)
        .unwrap()
        .new_min_xid
}

fn fast(min_xids: &[u64]) -> u64 {
    let old: Vec<_> = (1..=SIFT_PARTLIST_CAP as u64).map(|g| part(g, FROZEN)).collect();
    let mut ent = SiftPartitionEntry::default();
    let none = SiftColDeltaAnchor::none();
    apply_full_partlist_edit(true, false, &mut ent, Vec::new(), &[], &[], None, &old, false, none, none, 0).unwrap();
    ent.manifest_blk = 7;
    let parts: Vec<_> = (1000..).zip(min_xids).map(|(g, &x)| part(g, x)).collect();
    eval_fast_add_path(true, &ent, false, 0, 0, &parts, 0, false, 0).unwrap().expect("fast path taken")
}

#[test]
fn full_edit_real_only() {
    assert_eq!(full(&[REAL]), REAL)
}
#[test]
fn full_edit_frozen_and_real() {
    assert_eq!(full(&[FROZEN, REAL]), REAL)
}
#[test]
fn full_edit_real_and_frozen() {
    assert_eq!(full(&[REAL, FROZEN]), REAL)
}
#[test]
fn fast_add_real_only() {
    assert_eq!(fast(&[REAL]), REAL)
}
#[test]
fn fast_add_frozen_and_real() {
    assert_eq!(fast(&[FROZEN, REAL]), REAL)
}
#[test]
fn fast_add_real_and_frozen() {
    assert_eq!(fast(&[REAL, FROZEN]), REAL)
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
