use sift_f2_tier::wire::*;

#[test]
fn tier_versions_preserve_their_distinct_tail_layouts() {
    let root = TierRefV2 {
        root_off: u64::MAX,
        root_len: 1,
        root_crc32c: 23,
        root_digest: 42,
    };
    for (flags, tail) in [
        (0, TierRefTail::BaseEtag([0x55; 24])),
        (SIFT_TIER_OBJ_V2, TierRefTail::V2(root)),
    ] {
        let entry = TierPartRef {
            flags,
            tail,
            part_id: u32::MAX,
            tiered_at: i64::MIN,
            ..Default::default()
        };
        let mut bytes = [0; TierPartRef::WIRE_SIZE];
        for end in 0..bytes.len() {
            assert!(entry.encode(&mut bytes[..end]).is_err());
            assert!(TierPartRef::decode(&bytes[..end]).is_err());
        }
        entry.encode(&mut bytes).unwrap();
        assert_eq!(TierPartRef::decode(&bytes).unwrap(), entry);
    }
}
