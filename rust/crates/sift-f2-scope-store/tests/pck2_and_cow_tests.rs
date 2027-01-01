use sift_f2_scope_store::cow_select::{CowSpanMeta, cow_dir_dead_bytes, cow_dir_select, cow_span_bucket};
use sift_f2_scope_store::pck2_block::DecodedPck2Block;

#[test]
fn pck2_block_find_and_collect() {
    let blk = DecodedPck2Block {
        members: vec![10, 20, 30, 40, 50].into_boxed_slice(),
        keys: vec![1, 2, 1, 3, 2].into_boxed_slice(),
        offs: Box::new([]),
    };
    let mut hint = 0usize;
    assert_eq!(blk.find_member(10, &mut hint), Some(0));
    assert_eq!(blk.find_member(30, &mut hint), Some(2));
    assert_eq!(blk.find_member(35, &mut hint), None);
    assert_eq!(blk.find_member(50, &mut hint), Some(4));
    let mut out = Vec::new();
    blk.collect_key_members(2, &mut out);
    assert_eq!(out, vec![20, 50]);
    assert!(blk.byte_size() > 0);
}

#[test]
fn cow_select_dead_bytes_and_bucket() {
    let spans = [
        CowSpanMeta { tag: 1, len: 100, part_gen: 1, part_len: 1000, part_slot: 0 },
        CowSpanMeta { tag: 1, len: 900, part_gen: 2, part_len: 1000, part_slot: 1 },
    ];
    assert_eq!(cow_dir_dead_bytes(&spans), (1000, 2000));
    let mut write = [false; 2];
    assert!(cow_dir_select(&spans, Some(&mut write)));
    assert!(write[0]);
    assert!(!write[1]);
    assert!(cow_span_bucket(1, 100, 0x1234, 63) < 64);
}

#[test]
fn packed_offsets_omit_only_completed_borrowed_spans() {
    use sift_f2_scope_store::cow_select::{BorrowedEnd, packed_offset};
    for pattern in 0u32..256 {
        let mut borrowed = Vec::new();
        let (mut logical, mut written, mut total) = (0, 0, 0);
        for i in 0..8 {
            let len = 1 + (i * 7) % 5;
            if pattern & (1 << i) != 0 {
                total += len;
                borrowed.push(BorrowedEnd { end: logical + len, total });
            } else {
                for byte in 0..len {
                    assert_eq!(packed_offset(&borrowed, logical + byte), written + byte);
                }
                written += len;
            }
            logical += len;
            assert_eq!(packed_offset(&borrowed, logical), written);
        }
    }
}
