use sift_f2_scope_store::chunk_wire::ScopeEmSpan;

#[test]
fn appended_spans_decode_independently() {
    let mut bytes = Vec::new();
    for entries in [0, 1, u32::MAX] {
        let span = ScopeEmSpan {
            raw_off: u64::MAX,
            blob_off: 3,
            cube_base: 5,
            raw_len: 7,
            blob_len: 11,
            encoded_len: 13,
            entries,
        };
        let start = bytes.len();
        span.encode(&mut bytes);
        assert_eq!(bytes.len() - start, ScopeEmSpan::WIRE_SIZE);
        for end in start..bytes.len() {
            assert!(ScopeEmSpan::decode(&bytes[start..end]).is_err());
        }
        assert_eq!(ScopeEmSpan::decode(&bytes[start..]).unwrap(), span);
    }
}
