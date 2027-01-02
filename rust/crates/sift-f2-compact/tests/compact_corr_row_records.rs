use sift_f2_compact::compact_corr_row_records::{CCorrVal, CorrRows};
use sift_f2_wire::transform_log::{SIFT_TRANSFORM_CORR_CAP, SiftTransformCorrection};

#[test]
fn corrections_keep_offsets_and_zero_padding() {
    let mut rows = CorrRows::default();
    assert_eq!(rows.mem_bytes(), 0);
    let value = CCorrVal { leaf: 513, kind: 3, str_len: 3, val: -2, isnull: 0 };
    rows.push(1, &[value], b"abc", SiftTransformCorrection::default());
    rows.push(0, &[], &[], SiftTransformCorrection::default());
    assert!(
        rows.mem_bytes() >= rows.payload.len() + rows.corrs.len() * core::mem::size_of::<SiftTransformCorrection>()
    );
    assert_eq!(rows.corrs[0].payload_len, 27);
    assert_eq!(rows.corrs[1].payload_off, 32);
    assert_eq!(&rows.payload[..16], &[1, 0, 1, 0, 3, 0, 0, 0, 1, 2, 3, 0, 3, 0, 0, 0]);
    assert_eq!(&rows.payload[16..24], &(-2i64).to_le_bytes());
    assert_eq!(&rows.payload[24..27], b"abc");
    assert_eq!(&rows.payload[27..], &[0; 13]);
}

#[test]
fn full_payload_rejects_the_next_row_without_partial_writes() {
    let mut rows = CorrRows::default();
    rows.push(0, &[], &vec![1; SIFT_TRANSFORM_CORR_CAP as usize - 8], SiftTransformCorrection::default());
    assert!(!rows.overflow);
    rows.push(0, &[], &[], SiftTransformCorrection::default());
    assert!(rows.overflow);
    assert_eq!(rows.corrs.len(), 1);
    assert_eq!(rows.payload.len(), SIFT_TRANSFORM_CORR_CAP as usize);
}
