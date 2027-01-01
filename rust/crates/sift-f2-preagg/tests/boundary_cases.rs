use sift_abi::ffi::CSiftGranuleState;
use sift_f2_preagg::cd_stamp::*;
use sift_f2_wire::abi_consts::derived_cube::{SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_NO_DV_SLICE};
use sift_f2_wire::abi_consts::shared::SIFT_GSTATE_EXACT_DIGEST;

#[test]
fn legacy_stamp_count_matches_exact_payload() {
    let states = |raw: &[u8]| legacy_cd_states(raw).map(Iterator::collect::<Vec<_>>);
    let mut bytes = SIFT_PREAGG_CD_MAGIC.to_le_bytes().to_vec();
    bytes.extend(0u32.to_le_bytes());
    assert_eq!(states(&bytes), Some(vec![]));
    bytes[4..].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend(7u64.to_le_bytes());
    bytes.extend(u64::MAX.to_le_bytes());
    bytes.extend(1u64.to_le_bytes());
    for end in 0..bytes.len() {
        assert_eq!(states(&bytes[..end]), None);
    }
    let state = CSiftGranuleState {
        slot: 7,
        flags: SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST,
        hash_lo: u64::MAX,
        hash_hi: 1,
        dv_slice: SIFT_GSTATE_NO_DV_SLICE,
        ..CSiftGranuleState::default()
    };
    assert_eq!(states(&bytes), Some(vec![state]));
    for count in [0u32, 2, u32::MAX] {
        bytes[4..8].copy_from_slice(&count.to_le_bytes());
        assert_eq!(states(&bytes), None);
    }
}
