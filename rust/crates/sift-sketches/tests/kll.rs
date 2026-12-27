#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_sketches::kll::{
    KLL_WHOLE_PART, KLL_WIRE_HDR_LEN, Kll, KllSecInput, dirty_ok, parse_sketch_spec, sec_build,
    sec_check, sec_find,
};

const CRC32C_POLY: u32 = 0x82F6_3B78;

fn crc32c_bitwise_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (CRC32C_POLY & 0u32.wrapping_sub(crc & 1));
        }
    }
    crc
}

fn crc32c_with_hole_ref(data: &[u8], hdr: usize, crc_off: usize) -> u32 {
    let mut crc = !0u32;
    crc = crc32c_bitwise_update(crc, &data[..crc_off]);
    crc = crc32c_bitwise_update(crc, &[0u8; 4]);
    crc = crc32c_bitwise_update(crc, &data[crc_off + 4..hdr]);
    !crc32c_bitwise_update(crc, &data[hdr..])
}

#[test]
fn crc32c_reference_matches_standard_and_wire_checksum() {
    // Standard Castagnoli check value for "123456789"
    assert_eq!(!crc32c_bitwise_update(!0u32, b"123456789"), 0xE306_9283);

    let kll = Kll::new(200).unwrap();
    let blob = kll.encode();
    let stored = u32::from_le_bytes(blob[52..56].try_into().unwrap());
    assert_eq!(stored, crc32c_with_hole_ref(&blob, KLL_WIRE_HDR_LEN, 52));
}

#[test]
fn empty_kll_golden_header_and_roundtrip() {
    let kll = Kll::new(200).unwrap();
    assert!(kll.is_empty());
    assert_eq!(kll.count(), 0);
    assert_eq!(kll.size(), 0);
    assert_eq!(kll.weight(), 0);
    assert_eq!(kll.nlevels(), 1);
    assert_eq!(kll.min(), None);
    assert_eq!(kll.max(), None);
    assert!(kll.quantile(0.5).is_err());
    assert!(kll.cdf(&[0.0]).is_err());

    // Exact SplitMix64 seeding check (matches C golden rng & flips for k=200, seed=0)
    assert_eq!(kll.rng_state(), 0x3c6e_f372_fe94_f8f2);
    assert_eq!(kll.parity_bits(), 0xa765_4391_24f7_d3d9);

    let blob = kll.encode();
    // Exact C golden bytes for empty KLL(k=200, seed=0)
    assert_eq!(
        blob,
        vec![
            0x31, 0x4c, 0x4c, 0x4b, 0xc8, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0xf2, 0xf8, 0x94, 0xfe, 0x72, 0xf3, 0x6e, 0x3c, 0xd9, 0xd3,
            0xf7, 0x24, 0x91, 0x43, 0x65, 0xa7, 0x00, 0x00, 0x00, 0x00, 0xf7, 0xd3, 0xbc, 0x27,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ]
    );

    let decoded = Kll::decode(&blob).unwrap();
    assert_eq!(decoded.encode(), blob);
}

#[test]
fn golden_c_parity_single_level_compacted_and_sec_kll() {
    // 1) Exact C golden 88-byte KLL1 blob for k=64 with {30.0, 10.0, 20.0}
    let mut k3 = Kll::new(64).unwrap();
    assert!(k3.add_f64(30.0));
    assert!(k3.add_f64(10.0));
    assert!(k3.add_f64(20.0));
    let k3_blob = k3.encode();
    let expected_k3: [u8; 88] = [
        0x31, 0x4c, 0x4c, 0x4b, 0x40, 0x00, 0x01, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x3e, 0x40, 0x6a, 0xf8, 0x94, 0xfe, 0x72, 0xf3, 0x6e, 0x3c, 0x1d, 0xcf, 0x58, 0x6c, 0xe2,
        0xf6, 0xb0, 0x27, 0x03, 0x00, 0x00, 0x00, 0x31, 0xb7, 0x3b, 0xc0, 0x03, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x40, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x34, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3e, 0x40,
    ];
    assert_eq!(k3_blob, expected_k3);

    // 2) Exact C golden 40-byte SEC_KLL header + directory for (col=3, granule=7, k3)
    let sec = sec_build(&[KllSecInput {
        col: 3,
        granule: 7,
        sketch: &k3,
    }])
    .unwrap();
    assert_eq!(sec.len(), 128);
    assert_eq!(
        &sec[0..40],
        &[
            0x4b, 0x4c, 0x53, 0x31, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x82, 0xfe,
            0x90, 0x0f, 0x03, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00,
            0x58, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ]
    );
    sec_check(&sec).unwrap();

    // 3) Exact C golden multi-level compacted KLL(k=64) over 500 scrambled values:
    // proves SplitMix64 seeding, flip parity alternation, compaction, and CRC32C match C bit-for-bit!
    let mut k500 = Kll::new(64).unwrap();
    for i in 0..500i64 {
        k500.add_i64((i * 73) % 500);
    }
    let blob500 = k500.encode();
    assert_eq!(blob500.len(), 1216);
    assert_eq!(k500.nlevels(), 4);
    assert_eq!(k500.size(), 144);
    assert_eq!(k500.parity_bits(), 0x27b0_f6e2_6c58_cf1a);
    assert_eq!(
        &blob500[0..64],
        &[
            0x31, 0x4c, 0x4c, 0x4b, 0x40, 0x00, 0x01, 0x04, 0xf4, 0x01, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x30, 0x7f, 0x40, 0x6a, 0xf8, 0x94, 0xfe, 0x72, 0xf3, 0x6e, 0x3c, 0x1a, 0xcf,
            0x58, 0x6c, 0xe2, 0xf6, 0xb0, 0x27, 0x90, 0x00, 0x00, 0x00, 0x7e, 0x7c, 0xf5, 0x01,
            0x4c, 0x00, 0x14, 0x00, 0x00, 0x00, 0x30, 0x00,
        ]
    );
    // Full blob CRC32C = 0x01f57c7e confirms all 144 items across all 4 levels match C!
    assert_eq!(
        u32::from_le_bytes(blob500[52..56].try_into().unwrap()),
        0x01f5_7c7e
    );
    let dec = Kll::decode(&blob500).unwrap();
    assert_eq!(dec.encode(), blob500);
}

#[test]
fn rejects_invalid_k_and_nan_and_normalizes_neg_zero() {
    assert!(Kll::new(63).is_err());
    assert!(Kll::new(1025).is_err());

    let mut kll = Kll::new(64).unwrap();
    assert!(!kll.add_f64(f64::NAN));
    assert!(kll.is_empty());

    assert!(kll.add_f64(-0.0));
    assert_eq!(kll.count(), 1);
    assert_eq!(kll.min().unwrap().to_bits(), 0);
    assert_eq!(kll.max().unwrap().to_bits(), 0);
    assert_eq!(kll.quantile(0.0).unwrap().to_bits(), 0);
    assert_eq!(kll.quantile(0.5).unwrap().to_bits(), 0);
    assert_eq!(kll.quantile(1.0).unwrap().to_bits(), 0);

    let blob = kll.encode();
    Kll::check_blob(&blob).unwrap();
    let dec = Kll::decode(&blob).unwrap();
    assert_eq!(dec.encode(), blob);
}

#[test]
fn c_unit_test_merge_promotes_k() {
    // Mirrors test/unit/col/kll.c
    let mut events = Kll::new(64).unwrap();
    let mut facts = Kll::new(400).unwrap();
    for i in 0..256i64 {
        facts.add_i64(i);
    }
    events.merge(&facts);
    assert_eq!(events.k(), facts.k());
    assert_eq!(events.weight(), 256);
    assert_eq!(events.size(), 256);
}

#[test]
fn large_100k_stream_quantiles_cdf_and_wire_roundtrip() {
    let mut kll = Kll::new(200).unwrap();
    for i in 0..100_000i64 {
        // Scramble order deterministically
        let v = (i.wrapping_mul(37_199)) % 100_000;
        kll.add_i64(v);
    }
    assert_eq!(kll.count(), 100_000);
    assert_eq!(kll.weight(), 100_000);
    assert_eq!(kll.min(), Some(0.0));
    assert_eq!(kll.max(), Some(99_999.0));
    assert!(kll.nlevels() > 1);

    let qs = kll.quantiles(&[0.0, 0.25, 0.5, 0.75, 0.99, 1.0]).unwrap();
    assert_eq!(qs[0], 0.0);
    assert_eq!(qs[5], 99_999.0);
    assert!((qs[1] - 25_000.0).abs() < 1500.0, "p25={}", qs[1]);
    assert!((qs[2] - 50_000.0).abs() < 1500.0, "p50={}", qs[2]);
    assert!((qs[3] - 75_000.0).abs() < 1500.0, "p75={}", qs[3]);
    assert!((qs[4] - 99_000.0).abs() < 1500.0, "p99={}", qs[4]);

    let cdf = kll
        .cdf(&[-1.0, 0.0, 25_000.0, 50_000.0, 99_999.0, 200_000.0])
        .unwrap();
    assert_eq!(cdf[0], 0.0);
    assert!((cdf[2] - 0.25).abs() < 0.02);
    assert!((cdf[3] - 0.50).abs() < 0.02);
    assert_eq!(cdf[4], 1.0);
    assert_eq!(cdf[5], 1.0);

    let blob = kll.encode();
    let dec = Kll::decode(&blob).unwrap();
    assert_eq!(dec.encode(), blob);
    assert_eq!(
        dec.quantiles(&[0.0, 0.5, 1.0]).unwrap(),
        vec![qs[0], qs[2], qs[5]]
    );
}

#[test]
fn quantiles_without_excludes_common_values() {
    let mut kll = Kll::new(200).unwrap();
    for _ in 0..50 {
        kll.add_f64(0.0);
    }
    for i in 1..=10 {
        kll.add_i64(i);
    }
    let q = kll.quantiles_without(&[0.0], &[0.0, 0.5, 1.0]).unwrap();
    assert_eq!(q, vec![1.0, 5.0, 10.0]);
    assert!(
        kll.quantiles_without(
            &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0],
            &[0.5]
        )
        .is_err()
    );
}

#[test]
fn sec_kll_build_check_find_and_corruption() {
    let mut s0 = Kll::new(100).unwrap();
    for i in 0..500i64 {
        s0.add_i64(i);
    }
    let s1 = Kll::new(200).unwrap(); // empty sketch entry
    let mut s2 = Kll::new(64).unwrap();
    for i in 0..2000i64 {
        s2.add_i64(i * 3);
    }

    let sec = sec_build(&[
        KllSecInput {
            col: 0,
            granule: 0,
            sketch: &s0,
        },
        KllSecInput {
            col: 0,
            granule: KLL_WHOLE_PART,
            sketch: &s1,
        },
        KllSecInput {
            col: 2,
            granule: 7,
            sketch: &s2,
        },
    ])
    .unwrap();

    assert_eq!(&sec[0..4], b"KLS1");
    sec_check(&sec).unwrap();

    let f0 = sec_find(&sec, 0, 0).unwrap().unwrap();
    assert_eq!(f0.n, 500);
    assert_eq!(f0.blob, s0.encode().as_slice());

    let f1 = sec_find(&sec, 0, KLL_WHOLE_PART).unwrap().unwrap();
    assert_eq!(f1.n, 0);
    assert_eq!(f1.blob, s1.encode().as_slice());

    let f2 = sec_find(&sec, 2, 7).unwrap().unwrap();
    assert_eq!(f2.n, 2000);
    assert_eq!(f2.blob, s2.encode().as_slice());

    assert_eq!(sec_find(&sec, 1, 0).unwrap(), None);

    // Corrupt a byte in the header/directory -> CRC failure
    let mut bad_crc = sec.clone();
    bad_crc[18] ^= 0x01;
    assert!(sec_check(&bad_crc).is_err());

    // Trailing extra byte
    let mut trailing = sec.clone();
    trailing.push(0);
    assert!(sec_check(&trailing).is_err());

    // Truncated section
    assert!(sec_check(&sec[..sec.len() - 1]).is_err());

    // Unsorted input rejected by sec_build
    assert!(
        sec_build(&[
            KllSecInput {
                col: 1,
                granule: 0,
                sketch: &s0
            },
            KllSecInput {
                col: 0,
                granule: 0,
                sketch: &s1
            },
        ])
        .is_err()
    );
}

#[test]
fn kll_blob_corruption_cases() {
    let mut kll = Kll::new(64).unwrap();
    for i in 1..=20i64 {
        kll.add_i64(i);
    }
    let valid = kll.encode();

    // Truncated
    assert!(Kll::decode(&valid[..10]).is_err());
    assert!(Kll::decode(&valid[..valid.len() - 1]).is_err());
    // Oversized
    let mut over = valid.clone();
    over.push(0);
    assert!(Kll::decode(&over).is_err());
    // Bad magic
    let mut bad_magic = valid.clone();
    bad_magic[0] ^= 0xFF;
    assert!(Kll::decode(&bad_magic).is_err());
    // Bad version
    let mut bad_ver = valid.clone();
    bad_ver[6] = 2;
    assert!(Kll::decode(&bad_ver).is_err());
    // Bit flip in payload breaks CRC
    let mut bad_payload = valid.clone();
    *bad_payload.last_mut().unwrap() ^= 1;
    assert!(Kll::decode(&bad_payload).is_err());

    // Craft a valid-CRC blob with unsorted level items -> rejected
    let mut unsorted = valid.clone();
    let pre = KLL_WIRE_HDR_LEN + 8;
    let a = unsorted[pre..pre + 8].to_vec();
    let b = unsorted[pre + 8..pre + 16].to_vec();
    unsorted[pre..pre + 8].copy_from_slice(&b);
    unsorted[pre + 8..pre + 16].copy_from_slice(&a);
    let crc = crc32c_with_hole_ref(&unsorted, KLL_WIRE_HDR_LEN, 52);
    unsorted[52..56].copy_from_slice(&crc.to_le_bytes());
    assert!(Kll::decode(&unsorted).is_err());

    // Craft a valid-CRC blob with -0.0 item -> rejected
    let mut negz = Kll::new(64).unwrap();
    negz.add_f64(0.0);
    let mut negz_blob = negz.encode();
    negz_blob[pre..pre + 8].copy_from_slice(&(-0.0_f64).to_bits().to_le_bytes());
    let crc = crc32c_with_hole_ref(&negz_blob, KLL_WIRE_HDR_LEN, 52);
    negz_blob[52..56].copy_from_slice(&crc.to_le_bytes());
    assert!(Kll::decode(&negz_blob).is_err());

    // Craft a valid-CRC blob with non-zero level_cnt padding -> rejected
    let mut bad_pad = valid;
    bad_pad[KLL_WIRE_HDR_LEN + 2] = 1;
    let crc = crc32c_with_hole_ref(&bad_pad, KLL_WIRE_HDR_LEN, 52);
    bad_pad[52..56].copy_from_slice(&crc.to_le_bytes());
    assert!(Kll::decode(&bad_pad).is_err());
}

#[test]
fn sketch_spec_parser_parity_with_c_test() {
    let cols = parse_sketch_spec(r#"kll("Mixed Case"(k=200), kll); hll("a""b")"#).unwrap();
    assert_eq!(cols.len(), 3);
    assert!(cols[0].is_kll && cols[0].k == 200);
    assert!(cols[0].matches_name("Mixed Case"));
    assert!(!cols[0].matches_name("mixed case"));
    assert!(cols[1].matches_name("kll"));
    assert!(!cols[1].matches_name("kl"));
    assert!(!cols[2].is_kll);
    assert!(cols[2].matches_name("a\"b"));
    assert!(!cols[2].matches_name("a\"\"b"));

    assert!(parse_sketch_spec(r#"kll("open)"#).is_err());
    assert!(parse_sketch_spec(r#"kll("")"#).is_err());
    assert!(parse_sketch_spec(r#"kll("a", "a")"#).is_err());
    assert!(parse_sketch_spec("kll(x(k=10))").is_err());
}

#[test]
fn dirty_ok_exact_integer_arithmetic() {
    assert!(dirty_ok(1_000_000, 10_000, 10_000));
    assert!(!dirty_ok(1_000_000, 10_001, 10_000));
    assert!(dirty_ok(0, 0, 10_000));
    assert!(!dirty_ok(0, 1, 10_000));
    assert!(dirty_ok(u64::MAX, 0, 10_000));
}
