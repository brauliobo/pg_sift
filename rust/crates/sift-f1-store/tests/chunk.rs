//! The chunk parser and its decoders, on chunks built here from the rules of the format.

use sift_abi::col::{SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN};
use sift_f1_store::abi_consts::{
    SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS, SIFT_COLENC_CONST, SIFT_COLENC_FOR, SIFT_COLENC_PACK,
};
use sift_f1_store::chunk::{Chunk, codes_below};
use sift_host::MemHost;

const ROWS: u32 = 70;

fn chunk_bytes(enc: u8, bits: u8, flags: u8, base: i64, parts: &[&[u8]]) -> Vec<u8> {
    let mut raw = vec![enc, bits, flags, 0];
    raw.extend(ROWS.to_le_bytes());
    raw.extend(base.to_le_bytes());
    parts.iter().for_each(|part| raw.extend(*part));
    raw
}

fn bitmap(rows: &[u32]) -> Vec<u8> {
    let mut words = [0u64; 2];
    rows.iter().for_each(|row| words[(row / 64) as usize] |= 1 << (row % 64));
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn packed(bits: usize) -> Vec<u8> {
    let mut out = vec![0; ROWS.div_ceil(64) as usize * 8 * bits];
    for row in 0..ROWS as usize {
        for bit in (0..bits).filter(|bit| (row % 7) >> bit & 1 != 0) {
            let at = row * bits + bit;
            out[at / 8] |= 1 << (at % 8);
        }
    }
    out
}

fn with_overflow() -> Vec<u8> {
    let codes = (0..ROWS as u8).collect::<Vec<_>>();
    let tags = [SIFT_COLTAG_STRING | SIFT_COLTAG_NUMBER << 4, 0, 0, 0, 0, 0, 0, 0];
    let flags = SIFT_COLC_NULLS | SIFT_COLC_OVF | SIFT_COLC_TAGS;
    chunk_bytes(SIFT_COLENC_FOR, 8, flags, 100, &[&bitmap(&[2, 5, 69]), &bitmap(&[5, 69]), &tags, &codes])
}

#[test]
fn each_encoding_gives_the_same_keys_for_all_rows_and_for_some() {
    let constant = chunk_bytes(SIFT_COLENC_CONST, 0, 0, -4, &[]);
    let bytes = chunk_bytes(SIFT_COLENC_FOR, 8, 0, -4, &[&(0..ROWS as u8).map(|row| row % 7).collect::<Vec<_>>()]);
    let bits = chunk_bytes(SIFT_COLENC_PACK, 3, 0, -4, &[&packed(3)]);
    let varied = (0..i64::from(ROWS)).map(|row| row % 7 - 4).collect::<Vec<_>>();
    for (raw, expected) in [(constant, vec![-4; ROWS as usize]), (bytes, varied.clone()), (bits, varied)] {
        let chunk = Chunk::parse(&raw).expect("the chunk is valid");
        assert_eq!(chunk.keys(&MemHost::default()).expect("keys"), expected);
        let rows = [0, 6, 63, 64, 69];
        let mut some = [0; 5];
        chunk.keys_at(&MemHost::default(), &rows, &mut some).expect("keys");
        assert_eq!(some, rows.map(|row| expected[row as usize]));
    }
}

#[test]
fn nulls_overflow_and_types_are_those_stored() {
    let raw = with_overflow();
    let chunk = Chunk::parse(&raw).expect("the chunk is valid");
    let keys = chunk.keys(&MemHost::default()).expect("keys");
    assert_eq!((keys[1], keys[2], keys[5], keys[68], keys[69]), (101, 0, 0, 168, 0));
    assert_eq!(chunk.ovf.rows().collect::<Vec<_>>(), [5, 69]);
    let mut tags = [0; ROWS as usize];
    assert!(chunk.tags_into(&mut tags));
    assert_eq!((tags[0], tags[5], tags[69]), (SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_STRING, SIFT_COLTAG_NUMBER));
    let mut rows = [0; 2];
    chunk.rows_of_tag(SIFT_COLTAG_NUMBER, &mut rows);
    assert_eq!(rows, [0, 1 << 5]);
}

#[test]
fn a_damaged_chunk_is_refused_or_read_without_a_panic() {
    let raw = with_overflow();
    for end in 0..raw.len() {
        assert!(Chunk::parse(&raw[..end]).is_none(), "{end} bytes");
    }
    for bit in 0..raw.len() * 8 {
        let mut damaged = raw.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        if let Some(chunk) = Chunk::parse(&damaged).filter(|chunk| chunk.n < 1 << 20) {
            let _ = chunk.keys(&MemHost::default());
            chunk.tags_into(&mut vec![0; chunk.n as usize]);
        }
    }
}

#[test]
fn a_code_past_its_table_is_refused() {
    assert!(codes_below(&[0, 3, 7], 8).is_ok());
    assert!(codes_below(&[0, 3, 7], 7).is_err());
}

#[test]
fn missing_ordered_chunk_replaces_previous_values_with_nulls() {
    use sift_f1_store::gorder::unit_values;
    let raw = with_overflow();
    let chunk = Chunk::parse(&raw).expect("valid chunk");
    let host = MemHost::default();
    let mut val = [0; 4];
    let mut state = [0; 4];
    assert!(unit_values(&host, Some(chunk), ROWS, &[1, 2, 5, 6], &mut val, &mut state).expect("first unit"));
    assert_eq!((val, state), ([101, 0, 0, 106], [1, 2, 0, 1]));
    assert!(unit_values(&host, None, ROWS, &[0, 1, 2], &mut val, &mut state).expect("second unit"));
    assert_eq!((val, state), ([0, 0, 0, 106], [2, 2, 2, 1]));
}
