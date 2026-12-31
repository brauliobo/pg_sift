use sift_bm25::facet_records::{
    pack_partial, pack_ranked, pack_row_value, row_superblock, unpack_partial, unpack_ranked, unpack_row_value,
};

const VALUES: [&[u8]; 6] = [b"", b"a", b"a\0", b"ab", b"b", b"\xff\xff"];

fn packed(pack: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut record = b"old".to_vec();
    pack(&mut record);
    record
}

#[test]
fn row_values_sort_by_row() {
    let mut records: Vec<_> = [(1 << 40, "b"), (65537, "a"), (3, "z"), (65536 * 300, "")]
        .iter()
        .map(|(row, value)| packed(|record| pack_row_value(*row, value.as_bytes(), record)))
        .collect();
    records.sort();
    let rows: Vec<_> = records.iter().map(|record| unpack_row_value(record).unwrap().0).collect();
    assert_eq!(rows, [3, 65537, 65536 * 300, 1 << 40]);
    assert_eq!(unpack_row_value(&records[1]), Some((65537, &b"a"[..])));
    assert_eq!(unpack_row_value(b"short"), None);
    assert_eq!(row_superblock((255 << 16) | 9), 0);
}

#[test]
fn partial_counts_of_a_value_sort_together() {
    let mut records: Vec<_> = (0..12)
        .map(|i| packed(|record| pack_partial(VALUES[i % 6], if i < 6 { 1 } else { i64::MAX - i as i64 }, record)))
        .collect();
    records.sort();
    let values: Vec<_> = records.iter().map(|record| unpack_partial(record).unwrap().0).collect();
    assert!(values.chunks(2).all(|pair| pair[0] == pair[1]), "{values:?}");
    assert_eq!(unpack_partial(&packed(|record| pack_partial(b"a\0", 7, record))), Some((&b"a\0"[..], 7)));
    assert_eq!(unpack_partial(b"\0\x01a"), None);
}

#[test]
fn ranked_counts_sort_as_the_result_does() {
    let mut expected: Vec<(Option<&[u8]>, i64)> = Vec::new();
    for count in [i64::MAX, 300, 256, 255, 2, 1] {
        expected.extend(VALUES.iter().map(|value| (Some(*value), count)));
        expected.push((None, count));
    }
    let mut records: Vec<_> =
        expected.iter().rev().map(|(value, count)| packed(|record| pack_ranked(*value, *count, record))).collect();
    records.sort();
    let found: Vec<_> = records.iter().map(|record| unpack_ranked(record).unwrap()).collect();
    assert_eq!(found, expected);
    assert_eq!(unpack_ranked(&[0; 8]), None);
}
