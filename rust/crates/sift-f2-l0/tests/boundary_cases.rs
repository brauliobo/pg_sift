use sift_f2_l0::{check_v2_coverage, delvec::*};

#[test]
fn coverage_requires_the_declared_base_bytes() {
    let header = DvHeader {
        magic: SIFT_DV_MAGIC,
        version: 2,
        flags: 1 << 5,
        ..Default::default()
    };
    let mut bytes = [0; SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE];
    header.encode(&mut bytes);
    DvCoverage {
        entries_off: bytes.len() as u32,
        ..Default::default()
    }
    .encode(&mut bytes[SIFT_DV_HDR_SIZE..]);
    assert_eq!(DvHeader::decode(&bytes).unwrap(), header);
    for end in 0..bytes.len() {
        assert!(check_v2_coverage(&bytes[..end], bytes.len()).is_err());
    }
    assert_eq!(
        check_v2_coverage(&bytes, bytes.len()).unwrap(),
        (bytes.len(), Some(vec![]))
    );
}
