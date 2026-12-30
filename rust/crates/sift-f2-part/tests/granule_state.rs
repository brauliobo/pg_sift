use sift_f2_part::granule_state::*;

#[test]
fn legacy_entries_preserve_the_prefix_and_initialize_the_column_range() {
    let mut bytes = [0u8; 48];
    bytes[..4].copy_from_slice(&17u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&(SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST).to_le_bytes());
    bytes[8..16].copy_from_slice(&11u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&12u64.to_le_bytes());
    bytes[24..32].copy_from_slice(&13u64.to_le_bytes());
    bytes[32..40].copy_from_slice(&14u64.to_le_bytes());
    bytes[40..44].copy_from_slice(&15u32.to_le_bytes());
    bytes[44..].copy_from_slice(&16u32.to_le_bytes());
    let entry = decode_legacy_entry(&bytes);
    assert_eq!((entry.slot, entry.flags), (17, SIFT_GSTATE_HAS_DELTA));
    assert_eq!((entry.dv_gen, entry.delta_cut), (11, 12));
    assert_eq!((entry.hash_lo, entry.hash_hi), (13, 14));
    assert_eq!((entry.ndead, entry.dv_slice), (15, 16));
    assert_eq!((entry.col_off, entry.col_count), (0, 0));
}

#[test]
fn projected_digest_distinguishes_no_match_from_cancelling_matches() {
    let a = GranuleColDigest {
        attnum: 1,
        hash_lo: 7,
        hash_hi: 9,
        ..Default::default()
    };
    let b = GranuleColDigest { attnum: 2, ..a };
    assert_eq!(project_digest(&[a, b], 1), None);
    assert_eq!(project_digest(&[a, b], 2), Some((7, 9)));
    assert_eq!(project_digest(&[a, b], 6), Some((1, 0)));
    assert_eq!(finish_digest((0, 8)), (0, 8));
}

#[test]
fn entries_must_be_ordered_and_within_the_digest_section() {
    let a = GranuleState {
        slot: 1,
        col_count: 1,
        ..Default::default()
    };
    let b = GranuleState {
        slot: 2,
        col_off: 1,
        ..a
    };
    assert!(valid_entries(&[a, b], 2));
    assert!(!valid_entries(&[b, a], 2));
    assert!(!valid_entries(&[a, a], 2));
    assert!(!valid_entries(&[a, b], 1));
    assert!(!valid_entries(
        &[GranuleState {
            col_off: u32::MAX,
            ..a
        }],
        u32::MAX
    ));
    assert!(!valid_entries(
        &[GranuleState {
            flags: !SIFT_GSTATE_KNOWN,
            ..a
        }],
        2
    ));
}

#[test]
fn failed_digest_growth_does_not_publish_an_unallocated_slot() {
    for (mut capacity, next) in [(0, 8), (8, 16)] {
        let len = capacity;
        let result = reserve_digest_slot(len, &mut capacity, |requested| Err(requested));
        assert_eq!(result, Err(next));
        assert_eq!(capacity, len);
        let result = reserve_digest_slot(len, &mut capacity, |_| Ok::<_, ()>(()));
        assert_eq!(result, Ok(()));
        assert_eq!(capacity as usize, next);
    }
}
