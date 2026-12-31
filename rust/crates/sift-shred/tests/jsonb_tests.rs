use sift_abi::hash::fmix64;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_host::SiftError;
use sift_shred::{kept_jsonb_len, shred_held_int, sift_term_hash64};

#[test]
fn term_hash64_deterministic_across_tail_lengths() {
    let mut hashes = Vec::new();
    for len in 0..=24 {
        let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let h = sift_term_hash64(&data);
        assert!(!hashes.contains(&h), "collision at len {len}");
        hashes.push(h);
    }
    assert_eq!(fmix64(0), 0);
    assert_ne!(fmix64(1), 0);
}

const ARRAY: u32 = 0x4000_0000;
const OBJECT: u32 = 0x2000_0000;
const SCALAR: u32 = 0x1000_0000;
const NUMERIC: u32 = 0x1000_0000;
const CONTAINER: u32 = 0x5000_0000;

fn kept(header_len: u32, body: &[u32]) -> Vec<u8> {
    [header_len << 2].iter().chain(body).flat_map(|word| word.to_le_bytes()).collect()
}

#[test]
fn a_kept_jsonb_gives_its_integer() {
    let seven = kept(20, &[ARRAY | SCALAR | 1, NUMERIC | 8, 8 << 2, 0x0007_8000]);
    assert_eq!(shred_held_int(Some(&seven)).unwrap(), Some(7));
    assert_eq!(shred_held_int(None).unwrap(), None);
    assert_eq!(shred_held_int(Some(&kept(8, &[OBJECT]))).unwrap(), None);
}

#[test]
fn a_kept_jsonb_that_is_none_is_refused_with_its_length() {
    let cases: [(&str, Vec<u8>); 15] = [
        ("empty", vec![]),
        ("a header only", kept(4, &[])),
        ("a header and less than a root", [&(7u32 << 2).to_le_bytes()[..], &[0; 3]].concat()),
        ("a header longer than the payload", kept(64, &[0, 0, 0])),
        ("a header shorter than the payload", kept(12, &[0, 0, 0])),
        ("a short header", vec![1; 16]),
        ("a scalar root and no entry", kept(8, &[ARRAY | SCALAR | 1])),
        ("a scalar root marked an object", kept(16, &[ARRAY | SCALAR | OBJECT | 1, NUMERIC | 4, 0])),
        ("a scalar root of two", kept(16, &[ARRAY | SCALAR | 2, NUMERIC | 4, 0])),
        ("an entry past the payload", kept(16, &[ARRAY | SCALAR | 1, 5, 0])),
        ("a numeric of no bytes", kept(12, &[ARRAY | SCALAR | 1, NUMERIC])),
        ("a numeric longer than its entry", kept(16, &[ARRAY | SCALAR | 1, NUMERIC | 4, 64 << 2])),
        ("a scalar root not marked an array", kept(8, &[SCALAR | 1])),
        ("a numeric whose header says less than a header", kept(16, &[ARRAY | SCALAR | 1, NUMERIC | 4, 0])),
        ("a container in a scalar", kept(16, &[ARRAY | SCALAR | 1, CONTAINER | 4, 0])),
    ];
    for (what, bytes) in cases {
        let error = shred_held_int(Some(&bytes)).expect_err(what);
        let text = format!("sift: a kept jsonb value of {} bytes is not one", bytes.len());
        assert_eq!(error, SiftError::corrupt_data(text), "{what}");
    }
}

#[test]
fn a_kept_jsonb_is_as_long_as_an_allocation_can_be() {
    let max = PG_MAX_ALLOC_SIZE as u32;
    assert_eq!([kept_jsonb_len(8).unwrap(), kept_jsonb_len(max).unwrap()], [8, PG_MAX_ALLOC_SIZE]);
    assert!([0, 7, max + 1].into_iter().all(|len| kept_jsonb_len(len).is_err()));
}
