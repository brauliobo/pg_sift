use sift_sketches::kll::{KLL_WIRE_HDR_LEN, Kll, KllSpecCol, dirty_ok};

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
    assert!(kll.quantiles_without(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0], &[0.5]).is_err());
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
fn dirty_ok_exact_integer_arithmetic() {
    assert!(dirty_ok(1_000_000, 10_000, 10_000));
    assert!(!dirty_ok(1_000_000, 10_001, 10_000));
    assert!(dirty_ok(0, 0, 10_000));
    assert!(!dirty_ok(0, 1, 10_000));
    assert!(dirty_ok(u64::MAX, 0, 10_000));
}

#[test]
fn kll_merge_adopts_larger_k_and_spec_parse() {
    let mut events = Kll::new(64).unwrap();
    let mut facts = Kll::new(400).unwrap();
    for i in 0..256 {
        facts.add_i64(i);
    }
    events.merge(&facts);
    assert_eq!(events.k(), facts.k());
    assert_eq!(events.count(), 256);
    assert_eq!(events.size(), 256);

    let cols = KllSpecCol::parse_spec(r#"kll("Mixed Case"(k=200), kll); hll("a""b")"#, false).unwrap();
    assert_eq!(cols.len(), 3);
    assert!(cols[0].is_kll && cols[0].k == 200);
    assert!(cols[0].matches_name("Mixed Case") && !cols[0].matches_name("mixed case"));
    assert!(cols[1].matches_name("kll") && !cols[1].matches_name("kl"));
    assert!(!cols[2].is_kll && cols[2].matches_name("a\"b") && !cols[2].matches_name("a\"\"b"));

    for (input, want) in [
        (r#"kll("open)"#, "a quoted column name is not closed or is empty"),
        (r#"kll("")"#, "a quoted column name is not closed or is empty"),
        (r#"kll("a", "a")"#, "a column is listed once in kll(...)"),
    ] {
        assert_eq!(KllSpecCol::parse_spec(input, false).unwrap_err().reported_message(), want);
    }
}
