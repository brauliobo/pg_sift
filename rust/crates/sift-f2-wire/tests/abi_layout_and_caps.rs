#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::mem::{offset_of, size_of};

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
fn c_abi_struct_sizes_and_offsets_match_headers() {
    // Page envelope
    assert_eq!(BLCKSZ, 8192);
    assert_eq!(SIFT_PAGE_DATA_OFFSET, 24);
    assert_eq!(SIFT_PAGE_OPAQUE_SIZE, 16);
    assert_eq!(SIFT_PAGE_SPECIAL_OFFSET, 8176);
    assert_eq!(SIFT_PAGE_PAYLOAD, 8152);
    assert_eq!(size_of::<PgPageHeader>(), 24);
    assert_eq!(offset_of!(PgPageHeader, pd_lower), 12);
    assert_eq!(offset_of!(PgPageHeader, pd_upper), 14);
    assert_eq!(offset_of!(PgPageHeader, pd_special), 16);
    assert_eq!(offset_of!(PgPageHeader, pd_pagesize_version), 18);
    assert_eq!(size_of::<SiftPageOpaque>(), 16);
    assert_eq!(offset_of!(SiftPageOpaque, page_type), 0);
    assert_eq!(offset_of!(SiftPageOpaque, flags), 2);
    assert_eq!(offset_of!(SiftPageOpaque, part_id), 4);
    assert_eq!(offset_of!(SiftPageOpaque, generation), 8);

    // Metapage common & derived links (`src/core/f2/meta.h`)
    assert_eq!(size_of::<SiftMetaCommon>(), 32);
    assert_eq!(offset_of!(SiftMetaCommon, format_major), 4);
    assert_eq!(offset_of!(SiftMetaCommon, crc32c), 12);
    assert_eq!(offset_of!(SiftMetaCommon, compat_flags), 16);
    assert_eq!(offset_of!(SiftMetaCommon, ro_compat_flags), 24);

    assert_eq!(size_of::<SiftDerivedLinkHeader>(), 48);
    assert_eq!(offset_of!(SiftDerivedLinkHeader, base_relnumber), 0);
    assert_eq!(
        offset_of!(SiftDerivedLinkHeader, synced_base_manifest_version),
        24
    );
    assert_eq!(size_of::<SiftDerivedLinkEntry>(), 32);
    assert_eq!(offset_of!(SiftDerivedLinkEntry, src_gen), 0);
    assert_eq!(offset_of!(SiftDerivedLinkEntry, derived_gen), 8);
    assert_eq!(offset_of!(SiftDerivedLinkEntry, flags), 28);

    // Part container (`src/col/f2/part/format.h`)
    assert_eq!(size_of::<SiftSecDirEntry>(), 24);
    assert_eq!(offset_of!(SiftSecDirEntry, tag), 0);
    assert_eq!(offset_of!(SiftSecDirEntry, flags), 2);
    assert_eq!(offset_of!(SiftSecDirEntry, crc32c), 4);
    assert_eq!(offset_of!(SiftSecDirEntry, off), 8);
    assert_eq!(offset_of!(SiftSecDirEntry, len), 16);

    assert_eq!(size_of::<SiftPartHeaderData>(), 104);
    assert_eq!(offset_of!(SiftPartHeaderData, magic), 0);
    assert_eq!(offset_of!(SiftPartHeaderData, version), 4);
    assert_eq!(offset_of!(SiftPartHeaderData, crc32c), 8);
    assert_eq!(offset_of!(SiftPartHeaderData, part_gen), 16);
    assert_eq!(offset_of!(SiftPartHeaderData, fmt21_flags), 100);

    assert_eq!(size_of::<SiftSecBlockHdr>(), 32);
    assert_eq!(size_of::<SiftSecBlockDesc>(), 24);
    assert_eq!(size_of::<SiftPackedSlot>(), 16);
    assert_eq!(size_of::<SiftPackedPageData>(), 272);
    assert_eq!(offset_of!(SiftPackedPageData, crc32c), SIFT_PAGE_CRC_OFF);

    // Measure mask, daymask, key marks
    assert_eq!(size_of::<SiftMeasMask>(), 16);
    assert_eq!(size_of::<SiftDaymaskHdr>(), 24);
    assert_eq!(size_of::<SiftDaymaskGran>(), 16);
    assert_eq!(size_of::<SiftKeyMarksHdr>(), 16);
    assert_eq!(size_of::<SiftKeySubMarksHdr>(), 8);

    // Block 0 synopses (`PCSY`, `CPSY`, `SPSY`)
    assert_eq!(size_of::<SiftPreaggCostSynopsisHdr>(), 104);
    assert_eq!(offset_of!(SiftPreaggCostSynopsisHdr, derived_link_gen), 16);
    assert_eq!(size_of::<SiftPreaggCostSynopsisCube>(), 64);
    assert_eq!(offset_of!(SiftPreaggCostSynopsisCube, soa_blocks), 40);
    assert_eq!(offset_of!(SiftPreaggCostSynopsisCube, fm_elem_count), 48);

    assert_eq!(size_of::<SiftColPlanSynopsisHdr>(), 64);
    assert_eq!(offset_of!(SiftColPlanSynopsisHdr, manifest_version), 16);
    assert_eq!(size_of::<SiftColPlanSynopsisCol>(), 64);
    assert_eq!(size_of::<SiftCardJoint>(), 16);

    assert_eq!(size_of::<SiftScopeStampImage>(), 24);
    assert_eq!(size_of::<SiftScopeLayoutRollup>(), 4);
    assert_eq!(size_of::<SiftScopePlanSynopsisHdr>(), 496);
    assert_eq!(offset_of!(SiftScopePlanSynopsisHdr, derived_link_gen), 16);
    assert_eq!(size_of::<SiftScopePlanSynopsisKey>(), 24);

    // Derived ledger V0..V4 & EpochTree (`src/col/f2/derived/ledger_dir_int.h`)
    assert_eq!(size_of::<SiftConnStamp>(), 16);
    assert_eq!(size_of::<SiftDerivedWatermark>(), 16);
    assert_eq!(offset_of!(SiftDerivedWatermark, head), 8);
    assert_eq!(size_of::<SiftDerivedResumeCursor>(), 16);
    assert_eq!(offset_of!(SiftDerivedResumeCursor, granule), 8);
    assert_eq!(size_of::<SiftDerivedEpoch>(), 32);
    assert_eq!(offset_of!(SiftDerivedEpoch, src_gen), 0);
    assert_eq!(offset_of!(SiftDerivedEpoch, dv_gen), 8);
    assert_eq!(offset_of!(SiftDerivedEpoch, ndead), 16);

    assert_eq!(size_of::<GranuleDirPageHdr>(), 64);
    assert_eq!(offset_of!(GranuleDirPageHdr, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(size_of::<DerivedBranchEntry>(), 24);
    assert_eq!(size_of::<DerivedRootV3>(), 96);
    assert_eq!(size_of::<DerivedRootV4>(), 112);
    assert_eq!(size_of::<DerivedV4LeafHeader>(), 8);
    assert_eq!(size_of::<SiftDerivedSliceRecord>(), 48);
    assert_eq!(size_of::<DerivedCompactPart>(), 16);
    assert_eq!(size_of::<EpochPageHdr>(), 16);
    assert_eq!(offset_of!(EpochPageHdr, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(size_of::<EpochTreePageHdr>(), 16);
    assert_eq!(offset_of!(EpochTreePageHdr, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(EpochTreePageHdr, flags), 12);
    assert_eq!(offset_of!(EpochTreePageHdr, reserved), 14);
    assert_eq!(size_of::<EpochBranchEntry>(), 16);

    // TransformLog (`TRMR`, `TRME`, `TRMC`)
    assert_eq!(size_of::<SiftTransformRoot>(), 48);
    assert_eq!(size_of::<SiftTransformEvent>(), 80);
    assert_eq!(offset_of!(SiftTransformEvent, crc32c), 12);
    assert_eq!(offset_of!(SiftTransformEvent, seq), 16);
    assert_eq!(offset_of!(SiftTransformEvent, ncol_digests), 76);
    assert_eq!(size_of::<SiftTransformPart>(), 48);
    assert_eq!(size_of::<SiftTransformRun>(), 24);
    assert_eq!(size_of::<SiftTransformDict>(), 24);
    assert_eq!(size_of::<SiftTransformState>(), 48);
    assert_eq!(size_of::<SiftTransformColDigest>(), 24);
    assert_eq!(size_of::<SiftTransformCorrection>(), 40);
    assert_eq!(size_of::<SiftTransformFoldPayload>(), 16);
    assert_eq!(size_of::<SiftTransformCorrHdr>(), 16);
    assert_eq!(size_of::<SiftTransformDirHdr>(), 16);
    assert_eq!(size_of::<SiftTransformDirEntry>(), 32);
    assert_eq!(size_of::<SiftTransformOutEntry>(), 16);
}

#[test]
fn capability_bits_all_64_and_refusal_rules() {
    // Bits 0..=61 are all known; bits 62 and 63 are unknown/reserved.
    assert_eq!(SIFT_KNOWN_COMPAT_MASK, (1u64 << 62) - 1);
    assert_eq!(SIFT_KNOWN_ROCOMPAT_MASK, 0x07F5);

    // Every Format minor 2.0..2.5 with all known bits passes both read and write.
    for minor in SIFT_F2_FMT_2_0..=SIFT_F2_FMT_2_5 {
        sift_f2_check_caps(
            SIFT_FORMAT2_MAJOR,
            minor,
            SIFT_KNOWN_COMPAT_MASK,
            SIFT_KNOWN_ROCOMPAT_MASK,
            false,
        )
        .unwrap();
        sift_f2_check_caps(
            SIFT_FORMAT2_MAJOR,
            minor,
            SIFT_KNOWN_COMPAT_MASK,
            SIFT_KNOWN_ROCOMPAT_MASK,
            true,
        )
        .unwrap();
    }

    // Wrong format major -> ErrPrereq (never corruption).
    let err_ver1 = sift_f2_check_caps(1, 11, 0, 0, false).unwrap_err();
    assert_eq!(err_ver1.status(), SiftStatus::ErrPrereq);
    let err_v3 = sift_f2_check_caps(3, 0, 0, 0, false).unwrap_err();
    assert_eq!(err_v3.status(), SiftStatus::ErrPrereq);

    // Future minor 2.6 -> ErrUnsupported.
    let err_future = sift_f2_check_caps(2, 6, 0, 0, false).unwrap_err();
    assert_eq!(err_future.status(), SiftStatus::ErrUnsupported);

    // Unassigned bit 62 and reserved bit 63 (SIFT_COMPAT_EXT_WORD) refused on read and write.
    for bit in [SIFT_COMPAT_UNASSIGNED_62, SIFT_COMPAT_EXT_WORD] {
        for for_write in [false, true] {
            let err = sift_f2_check_caps(2, 5, bit, 0, for_write).unwrap_err();
            assert_eq!(err.status(), SiftStatus::ErrUnsupported);
        }
    }

    // Unknown or retired ro_compat_flags: read-only succeeds, write refused.
    for unknown_ro in [
        SIFT_ROCOMPAT_RETIRED_1,
        SIFT_ROCOMPAT_RETIRED_3,
        1u64 << 11,
        1u64 << 63,
    ] {
        sift_f2_check_caps(2, 5, SIFT_F25_SCOPE_SYNOPSIS, unknown_ro, false).unwrap();
        let err = sift_f2_check_caps(2, 5, SIFT_F25_SCOPE_SYNOPSIS, unknown_ro, true).unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrUnsupported);
    }

    // Write-ceiling helpers
    assert!(!f24_ext_write_allowed(
        SIFT_F2_FMT_2_3,
        SIFT_F24_COMPAT_LATEST
    ));
    assert!(!f24_ext_write_allowed(
        SIFT_F2_FMT_2_4,
        SIFT_F24_COMPAT_BASE
    ));
    assert!(f24_ext_write_allowed(
        SIFT_F2_FMT_2_4,
        SIFT_F24_COMPAT_LATEST
    ));
    assert!(!f25_write_allowed(SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5));
    assert!(!f25_write_allowed(SIFT_F2_FMT_2_5, SIFT_F2_FMT_2_4));
    assert!(f25_write_allowed(SIFT_F2_FMT_2_5, SIFT_F2_FMT_2_5));
}

#[test]
fn meta_common_validation_and_seal_roundtrip() {
    let mut page = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(&mut page, SiftPageType::Meta, 0, 0);
    let hdr = SiftMetaCommon {
        magic: SIFT_MAGIC,
        format_major: SIFT_FORMAT2_MAJOR,
        format_minor: SIFT_F2_FMT_2_5,
        am_kind: SiftAmKind::Col as u16,
        struct_size: 432,
        crc32c: 0,
        compat_flags: SIFT_COMPAT_PARTITIONED | SIFT_F25_SUBGRAN_MARKS | SIFT_F25_COL_SYNOPSIS,
        ro_compat_flags: SIFT_ROCOMPAT_META_INLINE | SIFT_ROCOMPAT_FSM_ROOT_V2,
    };
    let mut meta_buf = [0u8; 432];
    hdr.encode(&mut meta_buf).unwrap();
    meta_buf[400] = 0xAB;
    pw.write_payload_at(0, &meta_buf).unwrap();
    let crc = pw.seal_meta(432).unwrap();
    assert_ne!(crc, 0);

    let pr = PageReader::open(&page).unwrap();
    let parsed = validate_meta_common(pr.payload(), SiftAmKind::Col, 432, true).unwrap();
    assert_eq!(parsed.magic, SIFT_MAGIC);
    assert_eq!(parsed.format_minor, SIFT_F2_FMT_2_5);
    assert_eq!(parsed.crc32c, crc);
    assert!(parsed.is_f21());

    // Wrong access method -> CorruptIndex
    let err = validate_meta_common(pr.payload(), SiftAmKind::Scope, 432, false).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);

    // Pre-release smaller struct_size -> Prereq
    let err = validate_meta_common(pr.payload(), SiftAmKind::Col, 448, false).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrPrereq);

    // Bit flip in payload -> CRC32C CorruptIndex
    let mut corrupt = page;
    corrupt[SIFT_PAGE_DATA_OFFSET + 400] ^= 0x01;
    let pr_bad = PageReader::open(&corrupt).unwrap();
    let err = validate_meta_common(pr_bad.payload(), SiftAmKind::Col, 432, false).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
}

#[test]
fn section_tag_registry_completeness_and_rules() {
    // Verify exact count from `src/col/f2/part/tags.h` and strict ascending tag order.
    assert_eq!(SECTION_REGISTRY.len(), 82);
    for pair in SECTION_REGISTRY.windows(2) {
        assert!(
            pair[0].tag < pair[1].tag,
            "registry not sorted: 0x{:04x} >= 0x{:04x}",
            pair[0].tag,
            pair[1].tag
        );
    }

    // Format 2.5 tags present with exact codes
    assert_eq!(SiftSectionTag::SecTimeDaymask as u16, 0x0223);
    assert_eq!(SiftSectionTag::SecScopeOptDir as u16, 0x0424);
    assert_eq!(SiftSectionTag::SecScopeListCube as u16, 0x0425);
    assert_eq!(SiftSectionTag::SecScopeDeltaJournal as u16, 0x0426);
    for tag in [0x0223u16, 0x0424, 0x0425, 0x0426] {
        assert!(section_known(tag));
    }

    // Retired tags explicitly omitted
    for retired in [0x020Au16, 0x0301, 0x0302, 0x0303, 0x0304] {
        assert!(!section_known(retired));
        assert!(SiftSectionTag::from_u16(retired).is_none());
    }

    // Flag and codec rules
    assert!(section_allows_no_crc(SiftSectionTag::SecGranules as u16));
    assert!(!section_allows_no_crc(SiftSectionTag::SecSchema as u16));
    assert!(section_allows_blocked(SiftSectionTag::SecPreagg as u16));
    assert!(section_allows_compress(
        SiftSectionTag::SecTransformEvent as u16
    ));
    assert!(!section_allows_blocked(
        SiftSectionTag::SecTransformEvent as u16
    ));
    assert!(section_codec_valid(SiftSectionTag::SecPreagg as u16, 1)); // LZ4
    assert!(section_codec_valid(SiftSectionTag::SecPreagg as u16, 2)); // ZSTD
    assert!(!section_codec_valid(SiftSectionTag::SecPreagg as u16, 0));
    assert!(!section_codec_valid(SiftSectionTag::SecSchema as u16, 1));

    // COMPRESSED and BLOCKED are mutually exclusive
    assert!(section_flags_allowed(
        SiftSectionTag::SecPreagg as u16,
        SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_BLOCKED
    ));
    assert!(!section_flags_allowed(
        SiftSectionTag::SecPreagg as u16,
        SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED
    ));
    // Unknown tag allows only REQUIRED | INLINE
    assert!(section_flags_allowed(
        0x9999,
        SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE
    ));
    assert!(!section_flags_allowed(0x9999, SIFT_SEC_FLAG_COMPRESSED));

    // Part header & packed page round-trip
    let ph = SiftPartHeaderData {
        magic: SIFT_PARTHDR_MAGIC,
        version: SIFT_PARTHDR_VERSION_2_4,
        nsec: 5,
        part_gen: 42,
        part_id: 7,
        nrows: 100_000,
        fmt21_flags: SIFT_PART_F21_WIDE | SIFT_PART_F24_BLOCKED_SEC,
        ..SiftPartHeaderData::default()
    };
    let mut ph_buf = [0u8; SiftPartHeaderData::WIRE_SIZE];
    ph.encode(&mut ph_buf).unwrap();
    assert_eq!(SiftPartHeaderData::decode(&ph_buf).unwrap(), ph);

    let mut pp = SiftPackedPageData {
        magic: SIFT_PACKED_MAGIC,
        version: SIFT_PACKED_VERSION,
        nslots: 2,
        used_end: 512,
        ..SiftPackedPageData::default()
    };
    pp.slots[0] = SiftPackedSlot {
        part_gen: 10,
        part_id: 1,
        off: 272,
        len: 120,
    };
    let mut pp_buf = [0u8; SiftPackedPageData::WIRE_SIZE];
    pp.encode(&mut pp_buf).unwrap();
    assert_eq!(SiftPackedPageData::decode(&pp_buf).unwrap(), pp);
}
