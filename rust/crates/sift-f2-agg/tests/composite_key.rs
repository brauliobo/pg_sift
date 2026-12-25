//! Composite keys keep their part boundaries.

use sift_f2_agg::key_buf::{KeyBuf, KeyPart};

#[test]
fn part_boundaries_are_part_of_the_key() {
    let encode = |parts: &[&[u8]]| {
        let mut key = KeyBuf::default();
        parts.iter().for_each(|p| key.push(KeyPart::Bytes(p)));
        key.as_slice().to_vec()
    };
    assert_ne!(encode(&[b"ab", b"c"]), encode(&[b"a", b"bc"]));
    assert_ne!(encode(&[b""]), encode(&[]));
}
