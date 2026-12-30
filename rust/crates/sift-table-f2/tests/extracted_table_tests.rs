use sift_table_f2::col_delta::TypedCell;
use sift_table_f2::col_delta::group_payload::decode_group_payload_with;
use sift_table_f2::col_delta::map_writers::MapWriters;
use sift_table_f2::lock::esc::SIFT_ESC_PART_ALL;
use sift_table_f2::lock::esc_state::{SIFT_LOCK_REL_BULK_BLKNO, esc_block_of, esc_key_block_of};

#[test]
fn group_payload_and_map_writers_and_esc() {
    let mut buf = Vec::new();
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.push(1);
    buf.push(0);
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.push(0);
    buf.extend_from_slice(&42i64.to_le_bytes());
    let decoded = decode_group_payload_with(4, &buf, |_| None);
    assert_eq!(decoded.non_elem.len(), 1);
    assert!(matches!(
        decoded.non_elem[0],
        (0, TypedCell::Int { val: 42, .. })
    ));

    let mut w = MapWriters::default();
    w.add(100);
    w.add(120);
    assert_eq!(w.settled_for_mvcc(130, 150, false, &[], &[]), Some(true));
    assert_eq!(
        w.settled_for_mvcc(110, 150, false, &[120], &[]),
        Some(false)
    );
    w.prune(110);
    assert_eq!(w.settled_through, 100);
    assert_eq!(w.min_recent, 120);

    assert_eq!(esc_block_of(SIFT_ESC_PART_ALL), SIFT_LOCK_REL_BULK_BLKNO);
    assert_ne!(esc_key_block_of(5), esc_key_block_of(6));
}
