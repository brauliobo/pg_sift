#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_codec::{CcKind, CcPolicy, encode_chunk};
use sift_host::MemHost;
use sift_pg_f2_storage::storage::granule::dec::decode_int_range;

#[test]
fn decoding_a_range_only_writes_the_requested_rows() {
    let rows = [7, 0, -3, 41, 12, 12];
    let mut chunk = Vec::new();
    encode_chunk(&mut chunk, CcKind::Int, &rows, None, &CcPolicy::default(), &MemHost::default()).unwrap();
    let mut blob = (chunk.len() as u64).to_le_bytes().to_vec();
    blob.extend_from_slice(&chunk);
    let n = rows.len() as u32;
    for start in 0..=rows.len() {
        for end in start..=rows.len() {
            let mut dst = [99; 7];
            decode_int_range(&blob, n, start as i32, end as i32, &mut dst, &MemHost::default()).unwrap();
            assert_eq!(&dst[..end - start], &rows[start..end]);
            assert!(dst[end - start..].iter().all(|&v| v == 99));
        }
    }
    let mut dst = [99; 5];
    for (start, end) in [(0, 6), (4, 3), (-1, 1), (6, 7)] {
        assert!(decode_int_range(&blob, n, start, end, &mut dst, &MemHost::default()).is_err());
        assert_eq!(dst, [99; 5]);
    }
    for len in 0..blob.len() {
        assert!(decode_int_range(&blob[..len], n, 0, 1, &mut dst, &MemHost::default()).is_err());
    }
}

use sift_codec::{AlpChunk, f8_key};
use sift_pg_f2_storage::storage::codec::granule_float::alp_bytes;
#[test]
fn alp_restores_nan_payloads_and_respects_the_size_limit() {
    let host = MemHost::default();
    for count in 0..=4 {
        let mut vals = [1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5];
        for i in 0..count {
            vals[2 * i] = f64::from_bits(0xfff8_0000_0000_0001 + i as u64);
        }
        let keys = vals.map(f8_key);
        let mut blob = Vec::new();
        encode_chunk(&mut blob, CcKind::F8, &keys, None, &CcPolicy::default(), &host).unwrap();
        let body = alp_bytes(&blob, &vals, &keys, u64::MAX).unwrap();
        assert!(alp_bytes(&blob, &vals, &keys, body.len() as u64).is_none());
        let alp = AlpChunk::open(&body, 8, false, &host).unwrap();
        let mut out = [0.; 8];
        alp.decode_all(&mut out).unwrap();
        assert_eq!(vals.map(f64::to_bits), out.map(f64::to_bits));
    }
}
