#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)]

use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_OBJECT};
use sift_f1_store::enc::{ChunkMeta, encode_i64_chunk, parse_f1_chunk};
use sift_host::MemHost;

fn encode(meta: &ChunkMeta<'_>) -> Vec<u8> {
    encode_i64_chunk(&MemHost::new(), &[5, 5], meta, None).unwrap()
}

fn json_null_slot_1(tag: u8) -> Vec<u8> {
    let mut kinds: [Option<&[u64]>; 8] = Default::default();
    kinds[tag as usize] = Some(&[0b10]);
    encode(&ChunkMeta {
        nulls: Some(&[0b10]),
        kinds,
        ..ChunkMeta::default()
    })
}

fn overflow_slot_1(tag: u8) -> Vec<u8> {
    encode(&ChunkMeta {
        nulls: Some(&[0b10]),
        ovf: Some(&[0b10]),
        ovf_tags: Some(&[tag]),
        ..ChunkMeta::default()
    })
}

#[test]
fn json_null_kind_bitmap_roundtrips_under_the_c_tag() {
    let blob = json_null_slot_1(SIFT_COLTAG_JNULL);
    let chunk = parse_f1_chunk(&blob).unwrap();
    assert_eq!(chunk.kmask, 1 << SIFT_COLTAG_JNULL);
    assert_eq!(chunk.slot_tag(0), 0);
    assert_eq!(chunk.slot_tag(1), SIFT_COLTAG_JNULL);
}

#[test]
fn kind_bitmap_of_a_path_without_value_is_rejected() {
    let mut blob = json_null_slot_1(SIFT_COLTAG_JNULL);
    let kmask_at = blob.len() - 16;
    blob[kmask_at] = 1 << SIFT_COLTAG_NONE;
    assert!(parse_f1_chunk(&blob).is_err());
}

#[test]
fn overflow_tags_end_at_no_value_and_exclude_json_null() {
    for tag in [SIFT_COLTAG_OBJECT, SIFT_COLTAG_NONE] {
        assert_eq!(
            parse_f1_chunk(&overflow_slot_1(tag)).unwrap().slot_tag(1),
            tag
        );
    }
    assert!(parse_f1_chunk(&overflow_slot_1(SIFT_COLTAG_JNULL)).is_err());
}
