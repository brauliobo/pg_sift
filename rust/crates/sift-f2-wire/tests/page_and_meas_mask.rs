#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_f2_wire::meas_mask::*;
use sift_f2_wire::page::*;

fn ref_crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    crc ^ 0xFFFF_FFFF
}

#[test]
fn crc32c_matches_rfc3720_and_streaming() {
    // Standard Castagnoli CRC32C check value for ASCII "123456789".
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0);

    let mut h = Crc32cHasher::new();
    h.update(b"1234");
    h.update(b"56789");
    assert_eq!(h.finalize(), 0xE306_9283);

    // Exhaustive lengths 0..=4096 (with unaligned offsets) & incremental updates across SIMD modes
    let buf: Vec<u8> = (0usize..(4096 + 16))
        .map(|i| ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8)
        .collect();
    for mode in [
        sift_simd::SimdMode::Scalar,
        sift_simd::SimdMode::Sse42,
        sift_simd::SimdMode::Auto,
    ] {
        sift_simd::rebind_mode(mode);
        for len in 0..=4096usize {
            let off = len & 15;
            let data = &buf[off..off + len];
            let expected = ref_crc32c(data);
            assert_eq!(crc32c(data), expected, "mode={mode:?} len={len}");
            if len % 257 == 0 || len == 1536 || len == 4096 {
                let mut hasher = Crc32cHasher::new();
                let mid = len / 3;
                hasher.update(&data[..mid]);
                hasher.update(&data[mid..]);
                assert_eq!(hasher.finalize(), expected, "inc mode={mode:?} len={len}");
            }
        }
    }
    sift_simd::rebind_mode(sift_simd::SimdMode::Auto);
}

#[test]
fn page_writer_reader_seal_and_expect() {
    let mut buf = [0u8; BLCKSZ];
    let mut w = PageWriter::init(&mut buf, SiftPageType::PartDir, 99, 7);
    let mut payload = [0u8; 64];
    payload[0..4].copy_from_slice(&0x5044_4952u32.to_le_bytes()); // "PDIR"
    payload[12..64].fill(0x5A);
    w.write_payload_at(0, &payload).unwrap();
    let crc = w.seal().unwrap();
    assert_ne!(crc, 0);

    // Full-image pre-commit validation succeeds
    validate_f2_page(None, &buf).unwrap();

    let r = PageReader::open(&buf).unwrap();
    assert_eq!(r.used(), 64);
    assert_eq!(r.page_type(), Some(SiftPageType::PartDir));
    assert!(r.sum_ok());
    r.verify_sum().unwrap();
    r.expect(SiftPageType::PartDir, 99, 7).unwrap();
    r.expect(SiftPageType::PartDir, 99, SIFT_PART_ID_ANY)
        .unwrap();

    // Mismatched type / gen / part rejected
    assert_eq!(
        r.expect(SiftPageType::PartList, 99, 7)
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );
    assert_eq!(
        r.expect(SiftPageType::PartDir, 100, 7)
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );
    assert_eq!(
        r.expect(SiftPageType::PartDir, 99, 8).unwrap_err().status(),
        SiftStatus::ErrCorruptIndex
    );

    // Recycled-by-gen page with gen == 0 rejected even when expected_gen == 0
    let mut zero_gen = [0u8; BLCKSZ];
    PageWriter::init(&mut zero_gen, SiftPageType::PartTail, 0, 1);
    let rz = PageReader::open(&zero_gen).unwrap();
    assert_eq!(
        rz.expect(SiftPageType::PartTail, 0, 1)
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );

    // Corrupt checksum detected
    let mut bad = buf;
    bad[SIFT_PAGE_DATA_OFFSET + 20] ^= 0xFF;
    let rb = PageReader::open(&bad).unwrap();
    assert!(!rb.sum_ok());
    assert_eq!(
        rb.verify_sum().unwrap_err().status(),
        SiftStatus::ErrCorruptIndex
    );
}

#[test]
fn fsm_trailer_crc_and_precommit_validators() {
    let mut fsm = [0u8; BLCKSZ];
    {
        let mut w = PageWriter::init(&mut fsm, SiftPageType::FsmMeta, 1, 0);
        let mut body = [0u8; 40];
        body[12..40].fill(0x11);
        w.write_payload_at(0, &body).unwrap();
        // Reserve 80-byte trailer at end of payload
        let trailer_upper = SIFT_PAGE_SPECIAL_OFFSET - 80;
        w.set_fsm_trailer_upper(trailer_upper).unwrap();
        w.trailer_mut().fill(0x22);
        w.seal().unwrap();
    }
    validate_f2_page(None, &fsm).unwrap();
    let r = PageReader::open(&fsm).unwrap();
    assert_eq!(r.trailer().len(), 80);
    assert!(r.sum_ok());

    // Flipping a byte inside the FSM trailer breaks the page CRC!
    let mut fsm_bad_trailer = fsm;
    fsm_bad_trailer[SIFT_PAGE_SPECIAL_OFFSET - 1] ^= 0x01;
    assert!(!PageReader::open(&fsm_bad_trailer).unwrap().sum_ok());

    // Non-FSM page cannot lower pd_upper
    let mut non_fsm = [0u8; BLCKSZ];
    {
        let mut w = PageWriter::init(&mut non_fsm, SiftPageType::PartList, 1, 1);
        assert!(
            w.set_fsm_trailer_upper(SIFT_PAGE_SPECIAL_OFFSET - 16)
                .is_err()
        );
    }

    // Delta update pre-commit validation (`validate_f2_page(Some(before), after)`)
    let mut before = [0u8; BLCKSZ];
    {
        let mut w = PageWriter::init(&mut before, SiftPageType::PartTail, 5, 2);
        w.write_payload_at(0, &[0xAA; 128]).unwrap();
        w.seal().unwrap();
    }

    // Valid delta: mutate inside [24..pd_lower) and shrink pd_lower while zeroing freed bytes
    let mut valid_after = before;
    {
        let mut w = PageWriter::from_existing(&mut valid_after).unwrap();
        w.payload_area_mut()[16..64].fill(0xBB);
        w.payload_area_mut()[64..128].fill(0x00);
        w.set_used(64).unwrap();
        w.seal().unwrap();
    }
    validate_f2_page(Some(&before), &valid_after).unwrap();

    // Violation 1: non-zero byte written past pd_lower
    let mut bad_past_lower = before;
    bad_past_lower[SIFT_PAGE_DATA_OFFSET + 200] = 0x77;
    assert_eq!(
        validate_f2_page(Some(&before), &bad_past_lower),
        Err(PageViolation::NonZeroPastLower {
            offset: SIFT_PAGE_DATA_OFFSET + 200
        })
    );

    // Violation 2: special space byte modified on delta update
    let mut bad_special = before;
    bad_special[SIFT_PAGE_SPECIAL_OFFSET + 8] ^= 1;
    assert_eq!(
        validate_f2_page(Some(&before), &bad_special),
        Err(PageViolation::SpecialSpaceChanged)
    );

    // Violation 3: pd_special changed
    let mut bad_hdr = before;
    bad_hdr[16..18].copy_from_slice(&8160u16.to_le_bytes());
    assert_eq!(
        validate_f2_page(Some(&before), &bad_hdr),
        Err(PageViolation::SpecialOrUpperChanged)
    );

    // Violation 4: pd_lower < 24
    let mut bad_lower = before;
    bad_lower[12..14].copy_from_slice(&16u16.to_le_bytes());
    assert_eq!(
        validate_f2_page(Some(&before), &bad_lower),
        Err(PageViolation::LowerOutOfBounds)
    );

    // Violation 5: corrupt full-image layout (non-FSM pd_upper < pd_special)
    let mut bad_full = before;
    bad_full[14..16].copy_from_slice(&(SIFT_PAGE_SPECIAL_OFFSET as u16 - 8).to_le_bytes());
    assert_eq!(
        validate_f2_page(None, &bad_full),
        Err(PageViolation::InvalidLayout)
    );
}

#[test]
fn meas_mask_bitset_ops_and_backward_compat_wire() {
    assert_eq!(SiftMeasMask::ZERO.popcount(), 0);
    assert!(!SiftMeasMask::ZERO.any());
    assert_eq!(SiftMeasMask::ALL.popcount(), 128);
    assert_eq!(SiftMeasMask::low_bits(0), SiftMeasMask::ZERO);
    assert_eq!(SiftMeasMask::low_bits(32).low32(), u32::MAX);
    assert!(!SiftMeasMask::low_bits(32).has_high32());
    assert!(SiftMeasMask::low_bits(33).has_high32());
    assert_eq!(SiftMeasMask::low_bits(64), SiftMeasMask::new(u64::MAX, 0));
    assert_eq!(SiftMeasMask::low_bits(65), SiftMeasMask::new(u64::MAX, 1));
    assert_eq!(SiftMeasMask::low_bits(128), SiftMeasMask::ALL);

    let mut m = SiftMeasMask::ZERO;
    for b in [0u32, 31, 32, 63, 64, 95, 127] {
        m.set(b);
    }
    assert_eq!(m.popcount(), 7);
    assert_eq!(m.popcount_below(0), 0);
    assert_eq!(m.popcount_below(32), 2);
    assert_eq!(m.popcount_below(64), 4);
    assert_eq!(m.popcount_below(65), 5);
    assert_eq!(m.popcount_below(128), 7);
    assert_eq!(
        m.iter().collect::<Vec<_>>(),
        vec![0, 31, 32, 63, 64, 95, 127]
    );

    m.clear(64);
    assert!(!m.test(64));
    assert_eq!(m.andnot(SiftMeasMask::bit(127)).popcount(), 5);

    // Format 2.0–2.4 backward compatibility: <= 32 and <= 64 emit 1 varint (byte-identical!)
    let legacy = SiftMeasMask::from_u32(0x0015_0081);
    let mut wire_32 = Vec::new();
    legacy.encode_wire(32, &mut wire_32);
    let mut raw_varint = Vec::new();
    put_varint_vec(&mut raw_varint, 0x0015_0081);
    assert_eq!(wire_32, raw_varint);
    assert_eq!(wire_32.len(), legacy.wire_len(32));
    assert_eq!(
        SiftMeasMask::decode_wire(&wire_32, 32).unwrap(),
        (legacy, wire_32.len())
    );
    assert_eq!(
        SiftMeasMask::decode_wire(&wire_32, 64).unwrap(),
        (legacy, wire_32.len())
    );

    // > 64 measures emit 2 varints preserving high word w[1]
    let wide = SiftMeasMask::new(0xDEAD_BEEF_0000_0001, 0x8000_0000_0000_0005);
    let mut wire_128 = Vec::new();
    wide.encode_wire(128, &mut wire_128);
    assert_eq!(wire_128.len(), wide.wire_len(128));
    let (decoded, consumed) = SiftMeasMask::decode_wire(&wire_128, 128).unwrap();
    assert_eq!(decoded, wide);
    assert_eq!(consumed, wire_128.len());

    // Zigzag round-trips across signed extremes
    for v in [0i64, -1, 1, -2, 2, i64::MIN, i64::MAX] {
        assert_eq!(unzigzag(zigzag(v)), v);
    }

    // Corrupt varint rejected
    assert!(get_varint(&[]).is_err());
    assert!(get_varint(&[0x80; 11]).is_err());
}
