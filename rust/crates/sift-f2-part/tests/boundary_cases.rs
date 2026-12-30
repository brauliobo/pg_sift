use sift_f2_part::tid::*;

#[test]
fn tid_header_requires_all_fields_in_both_versions() {
    for (version, flags, nrows) in [
        (SIFT_TID_HASH_VER_V2, 0, 0),
        (SIFT_TID_HASH_VER_V3, SIFT_TID_HASH_FLAG_RPACK, u32::MAX),
    ] {
        let header = TidHashHdr {
            magic: SIFT_TID_HASH_MAGIC,
            version,
            flags,
            log2_buckets: 17,
            nrows,
        };
        let mut bytes = [0; TidHashHdr::WIRE_SIZE];
        header.encode(&mut bytes);
        for end in 0..bytes.len() {
            assert!(TidHashHdr::decode(&bytes[..end]).is_err());
        }
        assert_eq!(TidHashHdr::decode(&bytes).unwrap(), header);
    }
}
