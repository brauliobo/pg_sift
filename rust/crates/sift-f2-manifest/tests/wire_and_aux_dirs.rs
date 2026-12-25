#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wire-parity, capability negotiation, `SiftBound`, `SiftL0Bounds`, TTL,
//! `ExtentReadStream`, and `UnitQueue` tests for `sift-f2-manifest`.

use core::mem::{offset_of, size_of};

use sift_abi::SiftStatus;
use sift_f2_wire::caps::{
    SIFT_COMPAT_EXT_WORD, SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PARTITIONED,
    SIFT_COMPAT_UNASSIGNED_62, SIFT_F2_FMT_2_0, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5,
    SIFT_F24_COMPAT_BASE, SIFT_F24_MERGEABLE_STATS, SIFT_F24_PLANNER_COST_SYNOPSIS,
    SIFT_F25_DERIVED_EPOCH_TREE, SIFT_ROCOMPAT_RETIRED_1, SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{
    BlockNo, ExtentRange, MemHost, RelHandle, SiftPageValidator, XlogGuard, init_sift_page,
    set_page_used,
};

use sift_f2_manifest::{
    ExtentReadStream, MetaPage, OwnerRef, SIFT_BOUND_BYTES, SIFT_CDDIR_ENTRY_SIZE,
    SIFT_CDDIR_HDR_SIZE, SIFT_COL_DELTA_ANCHOR_SIZE, SIFT_COL_DELTA_HDR_SIZE, SIFT_COL_META_SIZE,
    SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KJ_EDIT_SIZE, SIFT_KJ_HEADER_SIZE, SIFT_KJ_REC_SIZE,
    SIFT_L0_BOUNDS_SIZE, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_NONEMPTY,
    SIFT_META_INLINE_HDR_SIZE, SIFT_OWNER_ROOT_SIZE, SIFT_PART_EXT_EXPIRED,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_TAIL_LEGACY_SIZE,
    SIFT_PART_TAIL_SIZE, SIFT_PARTDESC_SIZE, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_KEY_SIZE,
    SIFT_PARTENTRY_SIZE, SIFT_PARTLIST_DELTA_HDR_SIZE, SIFT_PARTLIST_HDR_SIZE,
    SIFT_SCOPEDIR_HDR_SIZE, SIFT_SCOPEREF_SIZE, SIFT_TIER_DELETE_GRACE_US,
    SIFT_TIER_DELETE_PENDING, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY, SIFT_TIERDIR_HDR_SIZE,
    SIFT_TIERDIR_KEY_SIZE, SIFT_TIERREF_SIZE, SIFT_TIERREF_V2_SIZE, SIFT_UNIT_QUEUE_BYTES,
    SiftBlockReq, SiftBound, SiftColDeltaAnchor, SiftColDeltaDirEntry, SiftColDeltaDirHdr,
    SiftColDeltaEntryHdr, SiftColDeltaPageData, SiftColMetaPageData, SiftComp, SiftCopySlice,
    SiftIoMode, SiftKeyJrnlEdit, SiftKeyJrnlHeader, SiftKeyJrnlPageHdr, SiftKeyJrnlRec,
    SiftKeyJrnlSummary, SiftL0Bounds, SiftManifestScopeRef, SiftMetaInlineHeader, SiftOwnerRoot,
    SiftPartDesc, SiftPartDirKey, SiftPartDirPageData, SiftPartListDeltaHdr, SiftPartListPageData,
    SiftPartTailPageData, SiftPartitionEntry, SiftScopeDirPageData, SiftTierDirIntPageData,
    SiftTierDirKey, SiftTierDirPageData, SiftTierPartRef, SiftTierRefV2, TtlVerdict, UnitQueue,
    WriteFormatPolicy, ZERO_BOUND, bound_contains, bound_overlaps, classify_ttl,
    decode_part_tail_page, expire_tier_ref, format_part_tail_page, l0_bounds_contains,
    l0_bounds_widen, plan_ttl, time_meets, ttl_cut_gens, ttl_due_deletes,
};

#[test]
fn wire_abi_sizes_offsets_and_roundtrips() {
    assert_eq!(size_of::<SiftColMetaPageData>(), SIFT_COL_META_SIZE);
    assert_eq!(SIFT_COL_META_SIZE, 432);
    assert_eq!(size_of::<SiftOwnerRoot>(), SIFT_OWNER_ROOT_SIZE);
    assert_eq!(size_of::<SiftMetaInlineHeader>(), SIFT_META_INLINE_HDR_SIZE);
    assert_eq!(size_of::<SiftPartitionEntry>(), SIFT_PARTENTRY_SIZE);
    assert_eq!(size_of::<SiftPartDirKey>(), SIFT_PARTDIR_KEY_SIZE);
    assert_eq!(size_of::<SiftPartDirPageData>(), SIFT_PARTDIR_HDR_SIZE);
    assert_eq!(size_of::<SiftPartDesc>(), SIFT_PARTDESC_SIZE);
    assert_eq!(size_of::<SiftPartListPageData>(), SIFT_PARTLIST_HDR_SIZE);
    assert_eq!(
        size_of::<SiftPartListDeltaHdr>(),
        SIFT_PARTLIST_DELTA_HDR_SIZE
    );
    assert_eq!(size_of::<SiftColDeltaAnchor>(), SIFT_COL_DELTA_ANCHOR_SIZE);
    assert_eq!(size_of::<SiftL0Bounds>(), SIFT_L0_BOUNDS_SIZE);
    assert_eq!(size_of::<SiftPartTailPageData>(), SIFT_PART_TAIL_SIZE);
    assert_eq!(SIFT_PART_TAIL_LEGACY_SIZE, 88);
    assert_eq!(size_of::<SiftManifestScopeRef>(), SIFT_SCOPEREF_SIZE);
    assert_eq!(size_of::<SiftScopeDirPageData>(), SIFT_SCOPEDIR_HDR_SIZE);
    assert_eq!(size_of::<SiftTierRefV2>(), SIFT_TIERREF_V2_SIZE);
    assert_eq!(size_of::<SiftTierPartRef>(), SIFT_TIERREF_SIZE);
    assert_eq!(size_of::<SiftTierDirPageData>(), SIFT_TIERDIR_HDR_SIZE);
    assert_eq!(size_of::<SiftTierDirKey>(), SIFT_TIERDIR_KEY_SIZE);
    assert_eq!(size_of::<SiftTierDirIntPageData>(), SIFT_TIERDIR_HDR_SIZE);
    assert_eq!(size_of::<OwnerRef>(), 16);
    assert_eq!(size_of::<SiftColDeltaPageData>(), SIFT_COL_DELTA_HDR_SIZE);
    assert_eq!(size_of::<SiftColDeltaEntryHdr>(), 32);
    assert_eq!(size_of::<SiftColDeltaDirHdr>(), SIFT_CDDIR_HDR_SIZE);
    assert_eq!(size_of::<SiftColDeltaDirEntry>(), SIFT_CDDIR_ENTRY_SIZE);
    assert_eq!(size_of::<SiftKeyJrnlHeader>(), SIFT_KJ_HEADER_SIZE);
    assert_eq!(size_of::<SiftKeyJrnlPageHdr>(), 24);
    assert_eq!(size_of::<SiftKeyJrnlRec>(), SIFT_KJ_REC_SIZE);
    assert_eq!(size_of::<SiftKeyJrnlSummary>(), SIFT_KJ_REC_SIZE);
    assert_eq!(size_of::<SiftKeyJrnlEdit>(), SIFT_KJ_EDIT_SIZE);
    assert_eq!(size_of::<UnitQueue>(), SIFT_UNIT_QUEUE_BYTES);
    assert_eq!(offset_of!(SiftPartDirPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftPartListPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftPartTailPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftScopeDirPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftTierDirPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(
        offset_of!(SiftTierDirIntPageData, crc32c),
        SIFT_PAGE_CRC_OFF
    );
    assert_eq!(offset_of!(SiftColDeltaPageData, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftColDeltaDirHdr, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftKeyJrnlHeader, crc32c), SIFT_PAGE_CRC_OFF);
    assert_eq!(offset_of!(SiftKeyJrnlPageHdr, crc32c), SIFT_PAGE_CRC_OFF);

    // Round-trip PTAL v1 (88 B) and PTAL v2 (208 B).
    let mut ptal_base = SiftPartTailPageData::new_base();
    ptal_base.l0_head = 17;
    ptal_base.l0_pages = 3;
    ptal_base.l0_rows = 420;
    let mut img = [0u8; BLCKSZ];
    format_part_tail_page(&mut img, 5, 1, &ptal_base, true).unwrap();
    let tv1 = decode_part_tail_page(&img, BlockNo::new(9), 1).unwrap();
    assert_eq!(tv1.tail_ver, 1);
    assert_eq!(tv1.l0_head, BlockNo::new(17));
    assert_eq!(tv1.l0_rows, 420);

    let mut ptal_v2 = SiftPartTailPageData::new_v2();
    ptal_v2.l0_head = 23;
    ptal_v2.l0_bounds = SiftL0Bounds {
        time_min: [100, 200],
        time_max: [500, 600],
        key_lo: SiftBound::pack_i64(10),
        key_hi: SiftBound::pack_i64(99),
        flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
        key_sig: 0xDEAD_BEEF,
    };
    format_part_tail_page(&mut img, 6, 2, &ptal_v2, true).unwrap();
    let tv2 = decode_part_tail_page(&img, BlockNo::new(11), 2).unwrap();
    assert_eq!(tv2.tail_ver, 2);
    assert_eq!(tv2.l0_bounds, ptal_v2.l0_bounds);

    // Round-trip TierPartRef v2 locator union.
    let mut tref = SiftTierPartRef {
        part_gen: 77,
        part_id: 3,
        flags: SIFT_TIER_REMOTE_ONLY,
        byte_len: 1_048_576,
        header_len: 8192,
        ..SiftTierPartRef::default()
    };
    let v2 = SiftTierRefV2 {
        root_off: 1_000_000,
        root_len: 48_576,
        root_crc32c: 0x1234_5678,
        root_digest: 0xA5A5_5A5A_1111_2222,
    };
    tref.set_v2_locator(&v2);
    assert_ne!(tref.flags & SIFT_TIER_OBJ_V2, 0);
    let mut raw = [0u8; SIFT_TIERREF_SIZE];
    tref.encode(&mut raw).unwrap();
    let dec = SiftTierPartRef::decode(&raw).unwrap();
    assert_eq!(dec, tref);
    assert_eq!(dec.v2_locator(), Some(v2));
}

#[test]
fn metapage_capability_negotiation_and_tail_synopsis_preservation() {
    let initial = SiftPartitionEntry::empty(1, ZERO_BOUND, ZERO_BOUND, true);
    let mut meta = MetaPage::build_initial(
        SiftAmKind::Col,
        SIFT_F2_FMT_2_5,
        SIFT_COMPAT_PACK_OWNERS,
        0,
        0xCAFE_BABE,
        0,
        initial,
    )
    .unwrap();
    // Attach a Block 0 tail synopsis alongside SiftOwnerRoot + MINL inline entries.
    let syn = vec![0x50, 0x43, 0x53, 0x59, 1, 2, 3, 4, 5, 6, 7, 8];
    meta.set_tail_synopsis(SIFT_F24_PLANNER_COST_SYNOPSIS, syn.clone())
        .unwrap();

    let mut page = [0u8; BLCKSZ];
    meta.encode_into(&mut page, true).unwrap();
    let decoded = MetaPage::decode(&page, Some(SiftAmKind::Col), true).unwrap();
    assert_eq!(decoded.data.schema_hash, 0xCAFE_BABE);
    assert!(decoded.owner_root.is_some());
    assert_eq!(decoded.inline_entries.as_ref().unwrap().len(), 1);
    assert_eq!(decoded.tail_synopsis, syn);

    // Unknown compat bits (62 & 63) must refuse open even for read-only.
    for unknown_bit in [SIFT_COMPAT_UNASSIGNED_62, SIFT_COMPAT_EXT_WORD] {
        let mut bad = meta.clone();
        bad.data.common.compat_flags |= unknown_bit;
        let mut bad_page = [0u8; BLCKSZ];
        bad.encode_into(&mut bad_page, true).unwrap();
        let err = MetaPage::decode(&bad_page, Some(SiftAmKind::Col), false).unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrUnsupported);
    }

    // Unknown ro_compat bit allows read-only open, refuses write open.
    let mut ro_meta = meta.clone();
    ro_meta.data.common.ro_compat_flags |= SIFT_ROCOMPAT_RETIRED_1;
    let mut ro_page = [0u8; BLCKSZ];
    ro_meta.encode_into(&mut ro_page, true).unwrap();
    assert!(MetaPage::decode(&ro_page, Some(SiftAmKind::Col), false).is_ok());
    let err = MetaPage::decode(&ro_page, Some(SiftAmKind::Col), true).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrUnsupported);

    // WriteFormatPolicy ceiling & f24_compat enforcement.
    let base_24 = WriteFormatPolicy {
        write_ceiling: SIFT_F2_FMT_2_4,
        format_24_compat: SIFT_F24_COMPAT_BASE,
    };
    assert!(base_24.can_upgrade_to_24(SIFT_F2_FMT_2_0));
    assert!(!base_24.allows_25(SIFT_F2_FMT_2_4));
    assert_eq!(
        base_24
            .validate_upgrade(
                SIFT_F2_FMT_2_4,
                SIFT_F2_FMT_2_5,
                SIFT_F25_DERIVED_EPOCH_TREE
            )
            .unwrap_err()
            .status(),
        SiftStatus::ErrUnsupported
    );
    assert_eq!(
        base_24
            .validate_upgrade(SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_4, SIFT_F24_MERGEABLE_STATS)
            .unwrap_err()
            .status(),
        SiftStatus::ErrUnsupported
    );

    // Monotonic upgrade on MemHost via XlogGuard.
    let host = MemHost::new();
    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s0 = tx.register_full(BlockNo::META).unwrap();
    let m23 = MetaPage::build_initial(
        SiftAmKind::Col,
        SIFT_F2_FMT_2_3,
        SIFT_COMPAT_PARTITIONED,
        0,
        1,
        0,
        initial,
    )
    .unwrap();
    m23.encode_into(tx.page_mut(s0), true).unwrap();
    let _ = tx.commit(&SiftPageValidator).unwrap();

    let latest = WriteFormatPolicy::default();
    assert!(
        MetaPage::upgrade_minor(
            &host,
            RelHandle::null(),
            SIFT_F2_FMT_2_5,
            SIFT_F25_DERIVED_EPOCH_TREE,
            &latest,
        )
        .unwrap()
        .is_some()
    );
    let upgraded = MetaPage::read(&host, RelHandle::null(), Some(SiftAmKind::Col), true).unwrap();
    assert_eq!(upgraded.data.common.format_minor, SIFT_F2_FMT_2_5);
    assert_ne!(
        upgraded.data.common.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE,
        0
    );
    let _ = m23;
}

#[test]
fn bounds_l0_bounds_ttl_stream_and_unit_queue() {
    // SiftBound ordering: negative < zero < positive < NULL (NULLS LAST), DESC reverses, NULLS FIRST precedes.
    let neg = SiftBound::from_i64(-100);
    let zero = SiftBound::from_i64(0);
    let pos = SiftBound::from_i64(100);
    let mut null_last = SiftBound::empty();
    assert!(null_last.push_key_null(0));
    let mut null_first = SiftBound::empty();
    assert!(null_first.push_key_null(SIFT_KEY_NULLS_FIRST));
    assert!(null_first < neg && neg < zero && zero < pos && pos < null_last);

    let mut desc_lo = SiftBound::empty();
    assert!(desc_lo.push_key_i64(50, SIFT_KEY_DESC));
    let mut desc_hi = SiftBound::empty();
    assert!(desc_hi.push_key_i64(10, SIFT_KEY_DESC));
    assert!(desc_lo < desc_hi);

    // Pack / unpack with TID.
    let mut with_tid = SiftBound::from_i64(42);
    assert!(with_tid.push_tid(0x0123_4567_89AB));
    let packed = with_tid.pack();
    assert_eq!(packed.len(), SIFT_BOUND_BYTES);
    let unpacked = SiftBound::unpack(&packed).unwrap();
    assert_eq!(unpacked.comp(0), SiftComp::Value(42));
    assert_eq!(unpacked.tid(), Some(0x0123_4567_89AB));
    assert!(bound_contains(&neg.pack(), &pos.pack(), &zero.pack()));
    assert!(bound_overlaps(
        &neg.pack(),
        &pos.pack(),
        Some(&zero.pack()),
        None
    ));
    assert!(time_meets(10, 20, 20, 30));
    assert!(!time_meets(10, 19, 20, 30));

    // SiftL0Bounds widen & contains.
    let b1 = SiftL0Bounds {
        time_min: [100, i64::MAX],
        time_max: [200, i64::MIN],
        key_lo: SiftBound::pack_i64(10),
        key_hi: SiftBound::pack_i64(20),
        flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
        key_sig: 7,
    };
    let b2 = SiftL0Bounds {
        time_min: [50, i64::MAX],
        time_max: [300, i64::MIN],
        key_lo: SiftBound::pack_i64(5),
        key_hi: SiftBound::pack_i64(25),
        flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
        key_sig: 7,
    };
    let wide = l0_bounds_widen(true, &b1, &b2);
    assert!(l0_bounds_contains(&wide, &b1));
    assert!(l0_bounds_contains(&wide, &b2));
    assert_eq!(wide.time_min[0], 50);
    assert_eq!(wide.time_max[0], 300);

    // TTL classification & planning.
    let mk_part =
        |gen_id: u64, tmin: i64, tmax: i64, max_xid: u64, flags: u16, ext_flags: u8| SiftPartDesc {
            part_gen: gen_id,
            flags: flags | (SIFT_PART_FLAG_HAS_TIME0 as u16),
            ext_flags,
            max_xid,
            time_min: [tmin, i64::MAX],
            time_max: [tmax, i64::MIN],
            ..SiftPartDesc::default()
        };
    let parts = [
        mk_part(1, 10, 49, 50, SIFT_PART_FLAG_ALL_VISIBLE as u16, 0), // expired + settled -> drop
        mk_part(2, 10, 49, 200, 0, 0),                                // expired + unsettled -> mark
        mk_part(
            3,
            40,
            80,
            50,
            SIFT_PART_FLAG_ALL_VISIBLE as u16,
            SIFT_PART_EXT_EXPIRED,
        ), // partial -> unmark + cut
        mk_part(4, 60, 90, 50, SIFT_PART_FLAG_ALL_VISIBLE as u16, 0), // keep
    ];
    assert_eq!(classify_ttl(&parts[0], 0, 50), TtlVerdict::Expired);
    assert_eq!(classify_ttl(&parts[2], 0, 50), TtlVerdict::Partial);
    assert_eq!(classify_ttl(&parts[3], 0, 50), TtlVerdict::Keep);
    let plan = plan_ttl(&parts, 0, 50, 100);
    assert_eq!(plan.drop_gens, vec![1]);
    assert_eq!(plan.mark_gens, vec![2]);
    assert_eq!(plan.unmark_gens, vec![3]);
    assert_eq!(plan.npartial, 1);
    assert_eq!(plan.nkeep, 1);
    assert_eq!(ttl_cut_gens(&parts, 0, 50, 100), vec![3]);

    let r1 = expire_tier_ref(
        &SiftTierPartRef {
            part_gen: 1,
            flags: SIFT_TIER_REMOTE_ONLY,
            byte_len: 100,
            header_len: 100,
            ..SiftTierPartRef::default()
        },
        1_000,
        SIFT_TIER_DELETE_GRACE_US,
    );
    assert_ne!(r1.flags & SIFT_TIER_DELETE_PENDING, 0);
    assert!(ttl_due_deletes(&[r1], 1_000 + SIFT_TIER_DELETE_GRACE_US - 1).is_empty());
    assert_eq!(
        ttl_due_deletes(&[r1], 1_000 + SIFT_TIER_DELETE_GRACE_US),
        vec![1]
    );

    // ExtentReadStream (linear range & SiftBlockReq/SiftCopySlice).
    let host = MemHost::new();
    for blk in 10u32..14 {
        let mut p = [0u8; BLCKSZ];
        init_sift_page(&mut p, SiftPageType::Data as u16, 0, 1, 99);
        set_page_used(&mut p, 16).unwrap();
        let tag = (blk - 10) as u8 + 0xA0;
        p[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 16].fill(tag);
        host.put_page(blk, p);
    }
    let extents = [
        ExtentRange::new(BlockNo::new(10), 2).unwrap(),
        ExtentRange::new(BlockNo::new(12), 2).unwrap(),
    ];
    let mut stream = ExtentReadStream::begin_range(
        &host,
        RelHandle::null(),
        &extents,
        1,
        4,
        SiftPageType::Data,
        99,
        1,
        SiftIoMode::FullSeq,
    );
    let mut page = [0u8; BLCKSZ];
    let mut seen_blks = Vec::new();
    while let Some(meta) = stream.next_page(&mut page).unwrap() {
        seen_blks.push(meta.blkno.as_u32());
    }
    assert_eq!(seen_blks, vec![11, 12, 13]);

    let reqs = [
        SiftBlockReq {
            blkno: 10,
            logical_page: 0,
            slice_first: 0,
            slice_count: 1,
            tag: 0,
        },
        SiftBlockReq {
            blkno: 13,
            logical_page: 3,
            slice_first: 1,
            slice_count: 1,
            tag: 1,
        },
    ];
    let slices = [
        SiftCopySlice {
            page_off: 0,
            len: 4,
            dst_off: 0,
        },
        SiftCopySlice {
            page_off: 4,
            len: 4,
            dst_off: 4,
        },
    ];
    let mut dst = [0u8; 8];
    ExtentReadStream::exec_slices(
        &host,
        RelHandle::null(),
        &reqs,
        &slices,
        &mut dst,
        SiftPageType::Data,
        99,
        1,
        SiftIoMode::Selective,
    )
    .unwrap();
    assert_eq!(dst, [0xA0, 0xA0, 0xA0, 0xA0, 0xA3, 0xA3, 0xA3, 0xA3]);

    // UnitQueue parallel work-stealing drain & reset.
    let q = UnitQueue::new(100);
    let mut covered = 0u64;
    while let Some((lo, hi)) = q.claim(0, 4) {
        assert!(lo < hi && hi <= 100);
        covered += hi - lo;
    }
    assert_eq!(covered, 100);
    q.reset();
    assert_eq!(q.claim(25, 1), Some((0, 25)));
}
