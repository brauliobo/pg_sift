use sift_f2_preagg::cd_stamp::*;

#[test]
fn legacy_stamp_count_matches_exact_payload() {
    let mut bytes = SIFT_PREAGG_CD_MAGIC.to_le_bytes().to_vec();
    bytes.extend(0u32.to_le_bytes());
    assert_eq!(decode_legacy_cd_sec(&bytes), Some(vec![]));
    bytes[4..].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend(7u64.to_le_bytes());
    bytes.extend(u64::MAX.to_le_bytes());
    bytes.extend(1u64.to_le_bytes());
    for end in 0..bytes.len() {
        assert_eq!(decode_legacy_cd_sec(&bytes[..end]), None);
    }
    assert_eq!(
        decode_legacy_cd_sec(&bytes),
        Some(vec![LegacyCdEntry {
            slot: 7,
            h0: u64::MAX,
            h1: 1
        }])
    );
    for count in [0u32, 2, u32::MAX] {
        bytes[4..8].copy_from_slice(&count.to_le_bytes());
        assert_eq!(decode_legacy_cd_sec(&bytes), None);
    }
}
