use sift_f2_tier::wire::*;

#[test]
fn tier_versions_preserve_their_distinct_tail_layouts() {
    let root = TierRefV2 { root_off: u64::MAX, root_len: 1, root_crc32c: 23, root_digest: 42 };
    for (flags, tail) in [(0, TierRefTail::BaseEtag([0x55; 24])), (SIFT_TIER_OBJ_V2, TierRefTail::V2(root))] {
        let entry = TierPartRef { flags, tail, part_id: u32::MAX, tiered_at: i64::MIN, ..Default::default() };
        let mut bytes = [0; TierPartRef::WIRE_SIZE];
        for end in 0..bytes.len() {
            assert!(entry.encode(&mut bytes[..end]).is_err());
            assert!(TierPartRef::decode(&bytes[..end]).is_err());
        }
        entry.encode(&mut bytes).unwrap();
        assert_eq!(TierPartRef::decode(&bytes).unwrap(), entry);
    }
}

#[test]
fn a_read_is_covered_by_the_ranges_that_it_touches() {
    let ranges = [0, 128].map(|off| sift_f2_tier::RemoteRange { off, len: 128, ..Default::default() });
    let cover = |off, len| sift_f2_tier::ranges_cover(&ranges, off, len);
    assert_eq!((cover(100, 40), cover(128, 1), cover(0, 128), cover(10, 0)), ((0, 2), (1, 1), (0, 1), (0, 0)));
}
