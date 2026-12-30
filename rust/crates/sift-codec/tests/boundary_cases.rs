use sift_codec::{
    CcPolicy,
    blob::{decode_strs, encode_strs, strs_total_bytes},
};
use sift_host::MemHost;

#[test]
fn string_lists_distinguish_no_strings_from_one_empty_string() {
    let host = MemHost::default();
    for (offsets, bytes) in [
        (vec![0], &b""[..]),
        (vec![0, 0], b""),
        (vec![0, 3], b"a\0b"),
        (vec![0, 1, 1, 3], b"abc"),
    ] {
        let mut blob = Vec::new();
        let n = offsets.len() as u32 - 1;
        encode_strs(
            &mut blob,
            &offsets,
            bytes,
            &CcPolicy::default(),
            None,
            &host,
        )
        .unwrap();
        assert_eq!(
            decode_strs(&blob, n, &host).unwrap(),
            (offsets, bytes.to_vec())
        );
        assert!(strs_total_bytes(&blob, u32::MAX).is_err());
        for end in 0..24 {
            assert!(decode_strs(&blob[..end], n, &host).is_err());
        }
    }
}
