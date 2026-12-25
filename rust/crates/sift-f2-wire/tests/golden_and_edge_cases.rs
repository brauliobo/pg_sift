#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_f2_wire::caps::*;
use sift_f2_wire::daymask::*;
use sift_f2_wire::epoch_wire::*;
use sift_f2_wire::key_marks::*;
use sift_f2_wire::meas_mask::*;
use sift_f2_wire::page::*;
use sift_f2_wire::synopses::*;
use sift_f2_wire::tags::*;

#[test]
fn retired_enums_and_page_slice_bounds_rejected() {
    // Retired AM kind 4 and page type 44
    assert_eq!(SiftAmKind::from_u16(4), None);
    assert!(SiftAmKind::Proj.is_derived());
    assert!(SiftAmKind::Preagg.is_derived());
    assert!(SiftAmKind::Scope.is_derived());
    assert!(!SiftAmKind::Col.is_derived());
    assert!(!SiftAmKind::Table.is_derived());

    assert_eq!(SiftPageType::from_u16(44), None);
    assert_eq!(SiftPageType::from_u16(49), Some(SiftPageType::PartTail));
    assert_eq!(SiftPageType::from_u16(50), Some(SiftPageType::DerivedLink));
    assert_eq!(SiftPageType::from_u16(51), Some(SiftPageType::PackOwners));

    // PageReader::open_slice rejects non-8192 buffers
    assert_eq!(
        PageReader::open_slice(&[0u8; 4096]).unwrap_err().status(),
        SiftStatus::ErrCorruptIndex
    );

    // Payload paging math matches `SIFT_PAYLOAD_*`
    assert_eq!(payload_pages(0), 0);
    assert_eq!(payload_pages(1), 1);
    assert_eq!(payload_pages(SIFT_PAGE_PAYLOAD as u64), 1);
    assert_eq!(payload_pages(SIFT_PAGE_PAYLOAD as u64 + 1), 2);
    assert_eq!(payload_page(SIFT_PAGE_PAYLOAD as u64), 1);
    assert_eq!(payload_off(SIFT_PAGE_PAYLOAD as u64), 0);
    assert_eq!(payload_bytes(3), 3 * SIFT_PAGE_PAYLOAD as u64);
}

#[test]
fn golden_c_wire_bytes_meta_common_and_secdir() {
    // Exact little-endian byte layout for SiftMetaCommon (32 bytes)
    let hdr = SiftMetaCommon {
        magic: SIFT_MAGIC,
        format_major: SIFT_FORMAT2_MAJOR,
        format_minor: SIFT_F2_FMT_2_5,
        am_kind: SiftAmKind::Scope as u16,
        struct_size: 32,
        crc32c: 0,
        compat_flags: SIFT_COMPAT_PARTITIONED | SIFT_F25_SCOPE_OPT_SPLIT | SIFT_F25_SCOPE_SYNOPSIS,
        ro_compat_flags: SIFT_ROCOMPAT_SCOPE_BASE_ROWS,
    };
    let mut raw = [0u8; 32];
    hdr.encode(&mut raw).unwrap();
    // Magic "SIFT" in LE: 0x54, 0x46, 0x49, 0x53
    assert_eq!(&raw[0..4], &[0x54, 0x46, 0x49, 0x53]);
    assert_eq!(&raw[4..6], &2u16.to_le_bytes());
    assert_eq!(&raw[6..8], &5u16.to_le_bytes());
    assert_eq!(&raw[8..10], &7u16.to_le_bytes());
    assert_eq!(&raw[10..12], &32u16.to_le_bytes());
    let crc = crc32c(&raw[SIFT_META_CRC_FROM..]);
    raw[12..16].copy_from_slice(&crc.to_le_bytes());
    let validated = validate_meta_common(&raw, SiftAmKind::Scope, 32, true).unwrap();
    assert_eq!(validated.crc32c, crc);

    // SiftSecDirEntry golden layout (24 bytes)
    let entry = SiftSecDirEntry {
        tag: SiftSectionTag::SecTimeDaymask as u16,
        flags: SIFT_SEC_FLAG_INLINE,
        crc32c: 0xAABB_CCDD,
        off: 0x0102_0304_0506_0708,
        len: 0x1112_1314_1516_1718,
    };
    let mut ebuf = [0u8; 24];
    entry.encode(&mut ebuf).unwrap();
    assert_eq!(&ebuf[0..2], &0x0223u16.to_le_bytes());
    assert_eq!(&ebuf[2..4], &SIFT_SEC_FLAG_INLINE.to_le_bytes());
    assert_eq!(&ebuf[4..8], &0xAABB_CCDDu32.to_le_bytes());
    assert_eq!(SiftSecDirEntry::decode(&ebuf).unwrap(), entry);
}

#[test]
fn daymask_corrupt_sparse_and_bitset_variants_rejected() {
    // Build a valid sparse granule (span 100, 2 distinct days: offsets 0 and 100)
    let mut b = DaymaskBuilder::new(0, false);
    b.add_granule(&[Some(10), Some(110)]);
    let blob = b.finish().unwrap();
    let dm = Daymask::verify(&blob, 1).unwrap();
    assert_eq!(dm.granule(0).unwrap().mode, SiftDaymaskMode::Sparse as u8);

    // Corrupt sparse: out-of-order offsets (swap 0 and 100 -> [100, 0])
    let mut bad_order = blob.clone();
    let p0 = SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE;
    bad_order[p0..p0 + 2].copy_from_slice(&100u16.to_le_bytes());
    bad_order[p0 + 2..p0 + 4].copy_from_slice(&0u16.to_le_bytes());
    assert!(Daymask::verify(&bad_order, 1).is_err());

    // Corrupt sparse: offset > span
    let mut bad_off = blob.clone();
    bad_off[p0 + 2..p0 + 4].copy_from_slice(&101u16.to_le_bytes());
    assert!(Daymask::verify(&bad_off, 1).is_err());

    // Corrupt bitset: wrong word count
    let mut bb = DaymaskBuilder::new(0, false);
    let days: Vec<Option<i64>> = (0..40).map(|i| Some(i * 3)).collect();
    bb.add_granule(&days);
    let bblob = bb.finish().unwrap();
    assert_eq!(
        Daymask::verify(&bblob, 1).unwrap().granule(0).unwrap().mode,
        SiftDaymaskMode::Bitset as u8
    );
    let mut bad_words = bblob;
    bad_words[SiftDaymaskHdr::WIRE_SIZE + 7] = 1; // count != need (2)
    assert!(Daymask::verify(&bad_words, 1).is_err());
}

#[test]
fn key_marks_text_nul_uuid_and_concat_downgrade() {
    // Text with embedded NUL orders properly
    let col_txt = SiftKeyCol::new(SiftKeyKind::Text, false, false);
    let mut t1 = [0u8; 16];
    let mut t2 = [0u8; 16];
    let mut t3 = [0u8; 16];
    let (n1, _) = encode_key_val(&col_txt, SiftKeyVal::Bytes(b"a"), &mut t1).unwrap();
    let (n2, _) = encode_key_val(&col_txt, SiftKeyVal::Bytes(b"a\x00"), &mut t2).unwrap();
    let (n3, _) = encode_key_val(&col_txt, SiftKeyVal::Bytes(b"a\x00a"), &mut t3).unwrap();
    assert!(t1[..n1] < t2[..n2] && t2[..n2] < t3[..n3]);

    // UUID length validation
    let col_uuid = SiftKeyCol::new(SiftKeyKind::Uuid, false, false);
    let mut uout = [0u8; 24];
    assert!(encode_key_val(&col_uuid, SiftKeyVal::Bytes(&[1u8; 15]), &mut uout).is_err());
    let (nu, trunc) = encode_key_val(&col_uuid, SiftKeyVal::Bytes(&[7u8; 16]), &mut uout).unwrap();
    assert_eq!(nu, 17);
    assert!(!trunc);

    // Concat v2 + v1 downgrades cleanly to v1
    let mut spec = SiftKeySpec {
        ncols: 1,
        key_bytes: 16,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    spec.cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);

    let mut b_v2 = KeyMarksBuilder::new(spec, true).unwrap();
    b_v2.enable_subgran(1);
    b_v2.add_sub(&[SiftKeyVal::Int(1)], &[SiftKeyVal::Int(5)], 10, 20)
        .unwrap();
    b_v2.add(&[SiftKeyVal::Int(1)], Some(&[SiftKeyVal::Int(5)]))
        .unwrap();
    let blob_v2 = b_v2.finish().unwrap();

    let mut b_base = KeyMarksBuilder::new(spec, true).unwrap();
    b_base
        .add(&[SiftKeyVal::Int(10)], Some(&[SiftKeyVal::Int(20)]))
        .unwrap();
    let blob_base = b_base.finish().unwrap();

    let merged = concat_key_marks(&[&blob_v2, &blob_base]).unwrap();
    let km = KeyMarks::verify(&merged, &spec, 2).unwrap();
    assert!(!km.has_sub());
    assert_eq!(km.ngranules(), 2);

    // Out-of-order concat rejected
    assert!(concat_key_marks(&[&blob_base, &blob_v2]).is_err());
}

#[test]
fn derived_root_v2_resume_and_corrupt_flags_rejected() {
    let page_hdr = GranuleDirPageHdr {
        magic: KEYED_DIR_MAGIC,
        level: 0,
        n: 0,
        crc32c: 0,
        ordinal: 1,
        root: SiftDerivedLinkHeader {
            derived_state: SiftDerivedState::Building as u8,
            link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
            ..SiftDerivedLinkHeader::default()
        },
    };
    let v2_res = DerivedRootWire::V2 {
        page_hdr,
        has_dv: false,
        validated: None,
        resume: Some(SiftDerivedResumeCursor::with_target(100, 4, 150)),
        certified_lookup: None,
    };
    let mut buf = [0u8; 128];
    let n = v2_res.encode(&mut buf).unwrap();
    assert_eq!(n, 80);
    let dec = DerivedRootWire::decode(&buf[..n]).unwrap();
    assert_eq!(dec, v2_res);

    // Unknown V3 flag rejected
    let mut v3_raw = [0u8; 96];
    v3_raw[64..68].copy_from_slice(&(1u32 << 20).to_le_bytes());
    assert!(DerivedRootV3::decode(&v3_raw).is_err());

    // Unknown V4 flag rejected
    let mut v4_raw = [0u8; 112];
    v4_raw[106..108].copy_from_slice(&1u16.to_le_bytes());
    assert!(DerivedRootV4::decode(&v4_raw).is_err());

    // Empty SortedEpochs digest == 0
    let empty = SortedEpochs::validate(&[]).unwrap();
    assert_eq!(empty.digest(), 0);
    assert!(empty.is_empty());

    // PCSY 0-cube valid across v1..v3
    for ver in [
        SIFT_PREAGG_SYNOPSIS_VERSION_1,
        SIFT_PREAGG_SYNOPSIS_VERSION_2,
        SIFT_PREAGG_SYNOPSIS_VERSION,
    ] {
        let empty_pcsy = SiftPreaggCostSynopsis::default();
        let w = empty_pcsy.encode_version(ver, 64).unwrap();
        assert_eq!(w.len(), SiftPreaggCostSynopsisHdr::WIRE_SIZE);
        let d = SiftPreaggCostSynopsis::decode_raw(&w).unwrap();
        assert_eq!(d.cubes.len(), 0);
    }

    // MeasMask slice encode error on short buffer
    let mut tiny = [0u8; 1];
    assert!(
        SiftMeasMask::new(u64::MAX, 1)
            .encode_wire_slice(128, &mut tiny)
            .is_err()
    );
}
