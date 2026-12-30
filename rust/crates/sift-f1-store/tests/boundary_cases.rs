use sift_f1_store::wire::WireCursor;

#[test]
fn failed_read_and_alignment_preserve_cursor_position() {
    let bytes = u64::MAX.to_le_bytes();
    for end in 0..bytes.len() {
        let mut cursor = WireCursor::new(&bytes[..end]);
        assert!(cursor.read_u64().is_err());
        assert_eq!(cursor.read_u32().is_ok(), end >= 4);
    }
    let mut cursor = WireCursor::new(&bytes);
    assert_eq!(cursor.read_u32().unwrap(), u32::MAX);
    assert!(cursor.align(16).is_err());
    assert_eq!(cursor.read_u32().unwrap(), u32::MAX);
    cursor.align(8).unwrap();
    assert!(cursor.read_u32().is_err());
}
