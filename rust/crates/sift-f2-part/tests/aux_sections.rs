#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use sift_f2_part::{
    AggTotalsBuilder, AggTotalsKind, AggTotalsReader, BumpAlloc, DefaultKind, DefaultVal,
    DefaultsStatus, DvGran, DvJoinIn, DvSet, GranuleColDigest, GranuleLiveness, GranuleState,
    GranuleStateBitmap, GranuleStateSec, GranuleVisClass, INVALID_BLOCK_NUMBER, PartWriteOpts,
    PointDir, PointDirBuilder, PointKeyKind, PointLookupKey, RdepBuilder, RdepDir,
    SIFT_AGGTOT_F_HAS_EXC, SIFT_GSTATE_DV_SETTLED, SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA,
    SIFT_GSTATE_HAS_DV, SIFT_GSTATE_HDR_APPLIED, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_SCOPE_MEMBER, SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS,
    SIFT_RDEP_ENC_SINGLETON, SIFT_TID_HASH_VER_V2, SIFT_TID_HASH_VER_V3, SchemaDefaults, SecInput,
    TidDir, TidHashBuilder, TidHashReader, advise_part_policy, build_dyn_jsonb_section,
    decode_tid_offsets, dv_concat_shifted, dv_join_keeps_sketch, dv_join_sparse,
    encode_composite_key, encode_tid_offsets, granule_vis_class, join_agg_totals,
    open_dyn_jsonb_section, open_part, part_vis_class, point_col_bytes, point_dir_fits,
    point_hash_bytes, point_hash_combine, point_hash_i64, tally_part_choices, verify_point_dir,
    verify_tid_hash, verify_tid_offsets, write_part,
};
use sift_f2_wire::tags::{
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED, SIFT_PARTHDR_VERSION_2_4, SiftSectionTag,
};
use sift_granule::{CompressTier, GDESC_ALL_FROZEN};
use sift_host::RelHandle;
use sift_shred::{DynConfig, DynValue, JsonbOwned};

use common::TrackingCompHost;

#[test]
fn tid_hash_v2_v3_tid_offsets_and_tid_dir_roundtrip_and_corrupt() {
    let host = TrackingCompHost::mem();
    let rel = RelHandle::null();
    let mut alloc = BumpAlloc::new(1);

    // 3 granules x 100 rows = 300 rows.
    let g0: Vec<u64> = (0..100u64).map(|r| (10 << 16) | (r + 1)).collect();
    let g1: Vec<u64> = (0..100u64).map(|r| (20 << 16) | (r + 1)).collect();
    let g2: Vec<u64> = (0..100u64).map(|r| (30 << 16) | (r + 1)).collect();

    for &force_v3 in &[false, true] {
        let mut b = TidHashBuilder::new(false).with_force_v3(force_v3);
        b.add_granule(&g0);
        b.add_granule(&g1);
        b.add_granule(&g2);
        let th_bytes = b.finish().unwrap();

        let tid_ends = [512u32, 640, 768];
        let off_bytes = encode_tid_offsets(&tid_ends);

        let opts = PartWriteOpts {
            version: SIFT_PARTHDR_VERSION_2_4,
            part_gen: if force_v3 { 2 } else { 1 },
            part_id: 1,
            nrows: 300,
            ngranules: 3,
            ..PartWriteOpts::default()
        };
        let res = write_part(
            &host,
            rel,
            &mut alloc,
            &opts,
            vec![
                SecInput::new(SiftSectionTag::SecTidHash, th_bytes.clone()),
                SecInput::new(SiftSectionTag::SecTidOffsets, off_bytes),
            ],
        )
        .unwrap();
        let part = open_part(&host, rel, res.header_blk, opts.part_gen, 1).unwrap();
        verify_tid_hash(&host, rel, &part, 300).unwrap();

        let reader = TidHashReader::open(&host, rel, &part, 300)
            .unwrap()
            .unwrap();
        assert_eq!(
            reader.hdr.version,
            if force_v3 {
                SIFT_TID_HASH_VER_V3
            } else {
                SIFT_TID_HASH_VER_V2
            }
        );

        // O(1) lookup for known TIDs in each granule.
        for &(tid, expect_g, expect_row) in &[
            (g0[42], 0u32, 42u32),
            (g1[77], 1u32, 177u32),
            (g2[99], 2u32, 299u32),
        ] {
            let hits = reader.find(&host, rel, &part, tid).unwrap();
            assert!(
                hits.iter()
                    .any(|h| h.granule_id == expect_g && h.row_idx == expect_row)
            );
        }

        // Retired v1 header must be rejected with Unsupported.
        let mut base_bytes = th_bytes.clone();
        base_bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
        let bad_opts = PartWriteOpts {
            part_gen: 90 + u64::from(force_v3),
            ..opts.clone()
        };
        let bad_res = write_part(
            &host,
            rel,
            &mut alloc,
            &bad_opts,
            vec![SecInput::new(SiftSectionTag::SecTidHash, base_bytes)],
        )
        .unwrap();
        let bad_part = open_part(&host, rel, bad_res.header_blk, bad_opts.part_gen, 1).unwrap();
        assert!(TidHashReader::open(&host, rel, &bad_part, 300).is_err());

        // Verify SEC_TID_OFFSETS round-trip & bounds check.
        let raw_offs = part
            .read_section(&host, rel, SiftSectionTag::SecTidOffsets as u16)
            .unwrap()
            .unwrap();
        let dec_offs = decode_tid_offsets(&raw_offs, 3).unwrap();
        assert_eq!(dec_offs, tid_ends);
        verify_tid_offsets(&dec_offs, &[1024, 1024, 1024]).unwrap();
        assert!(verify_tid_offsets(&dec_offs, &[1024, 500, 1024]).is_err());
        assert!(decode_tid_offsets(&raw_offs[..8], 3).is_err());
    }

    // In-memory TidDir binary search.
    let dir = TidDir::build(&[&g0, &g1, &g2]).unwrap();
    assert_eq!(dir.len(), 300);
    assert_eq!(dir.granules_for_tid(g1[15]), vec![1]);
    assert!(dir.granules_for_tid(999_999).is_empty());
}

#[test]
fn sec_point_single_and_composite_lookup_and_corruption() {
    let host = TrackingCompHost::mem();
    let rel = RelHandle::null();
    let mut alloc = BumpAlloc::new(1);

    let mut pb = PointDirBuilder::new();
    // Key 0: single i64 column (leaf 1), 2 granules x 64 rows.
    let mut h_int = Vec::new();
    let mut r_int = Vec::new();
    // Key 1: composite (leaf 2: text, leaf 3: i64).
    let mut h_comp = Vec::new();
    let mut r_comp = Vec::new();

    for g in 0..2u32 {
        for row in 0..64u16 {
            let id = i64::from(g) * 1000 + i64::from(row);
            let packed = PointDirBuilder::pack_ref(g, row);
            h_int.push(point_hash_i64(id));
            r_int.push(packed);

            let tag = format!("tenant-{}", row % 8);
            let hc = point_hash_combine(point_hash_bytes(tag.as_bytes()), point_hash_i64(id));
            h_comp.push(hc);
            r_comp.push(packed);
        }
    }
    pb.add_key(&[1], PointKeyKind::Int64, h_int, r_int).unwrap();
    pb.add_key(&[2, 3], PointKeyKind::Composite, h_comp, r_comp)
        .unwrap();
    let sec_bytes = pb.finish().unwrap();

    assert!(point_dir_fits(8, point_col_bytes(128), 1_000_000, 0));
    assert!(!point_dir_fits(8, point_col_bytes(10_000), 1024, 0));

    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_gen: 11,
        part_id: 2,
        nrows: 128,
        ngranules: 2,
        ..PartWriteOpts::default()
    };
    let res = write_part(
        &host,
        rel,
        &mut alloc,
        &opts,
        vec![SecInput::new(SiftSectionTag::SecPoint, sec_bytes.clone())],
    )
    .unwrap();
    let part = open_part(&host, rel, res.header_blk, 11, 2).unwrap();
    verify_point_dir(&host, rel, &part).unwrap();

    let pd = PointDir::open(&host, rel, &part).unwrap().unwrap();
    let (k0_idx, _) = pd.find_key(&[1]).unwrap();
    let cands = pd
        .lookup(
            &host,
            rel,
            &part,
            k0_idx,
            &[PointLookupKey::Int64(1042), PointLookupKey::Int64(17)],
        )
        .unwrap();
    assert_eq!(cands.next_granule(0), Some(0));
    assert!(cands.rows_in_granule(0).contains(&17));
    assert!(cands.rows_in_granule(1).contains(&42));

    // Composite key lookup.
    let (k1_idx, _) = pd.find_key(&[2, 3]).unwrap();
    let comp_key = PointLookupKey::Composite(vec![
        PointLookupKey::Bytes(b"tenant-2"),
        PointLookupKey::Int64(1042),
    ]);
    let ccands = pd.lookup(&host, rel, &part, k1_idx, &[comp_key]).unwrap();
    assert!(ccands.rows_in_granule(1).contains(&42));

    // Corrupt magic must fail open.
    let mut bad = sec_bytes;
    bad[0] ^= 0xFF;
    let bad_opts = PartWriteOpts {
        part_gen: 12,
        ..opts
    };
    let bad_res = write_part(
        &host,
        rel,
        &mut alloc,
        &bad_opts,
        vec![SecInput::new(SiftSectionTag::SecPoint, bad)],
    )
    .unwrap();
    let bad_part = open_part(&host, rel, bad_res.header_blk, 12, 2).unwrap();
    assert!(PointDir::open(&host, rel, &bad_part).is_err());
}

#[test]
fn sec_agg_totals_roundtrip_128bit_join_and_corruption() {
    let mut b1 =
        AggTotalsBuilder::new(&[(0, AggTotalsKind::Int, 0), (2, AggTotalsKind::Num64, 2)]).unwrap();
    // Large values that overflow i64 sum and exercise 128-bit arithmetic.
    b1.add_granule_col(
        0,
        0,
        &[i64::MAX - 10, i64::MAX - 20, 0],
        Some(&[false, false, true]),
        false,
    )
    .unwrap();
    b1.add_granule_col(0, 1, &[-50, 100], None, false).unwrap();
    b1.add_granule_col(1, 0, &[100, 250], None, false).unwrap();
    b1.add_granule_col(1, 1, &[300], None, true).unwrap(); // has exception
    let sec1 = b1.finish(2).unwrap();

    let r1 = AggTotalsReader::verify(&sec1, 2, 4).unwrap();
    let c0 = r1.find_col(0).unwrap();
    assert_eq!(c0.nn, 4);
    assert_eq!(c0.min, -50);
    assert_eq!(c0.max, i64::MAX - 10);
    let expected_sum = i128::from(i64::MAX - 10) + i128::from(i64::MAX - 20) - 50 + 100;
    assert_eq!(c0.sum_i128(), expected_sum);
    let gsums = r1.col_sums(c0).unwrap();
    assert_eq!(gsums.len(), 2);
    assert_eq!(gsums[1].to_i128(), 50);

    let c2 = r1.find_col(2).unwrap();
    assert_ne!(c2.flags & SIFT_AGGTOT_F_HAS_EXC, 0);

    // Join with a second part's SEC_AGG_TOTALS.
    let mut b2 =
        AggTotalsBuilder::new(&[(0, AggTotalsKind::Int, 0), (2, AggTotalsKind::Num64, 2)]).unwrap();
    b2.add_granule_col(0, 0, &[10, 20], None, false).unwrap();
    b2.add_granule_col(1, 0, &[50], None, false).unwrap();
    let sec2 = b2.finish(1).unwrap();

    let joined = join_agg_totals(&[(&sec1, 2), (&sec2, 1)]).unwrap().unwrap();
    let rj = AggTotalsReader::verify(&joined, 3, 4).unwrap();
    let cj0 = rj.find_col(0).unwrap();
    assert_eq!(cj0.nn, 6);
    assert_eq!(cj0.sum_i128(), expected_sum + 30);

    // Tamper a granule sum byte -> CRC failure rejected.
    let mut bad = sec1.clone();
    let last = bad.len() - 1;
    bad[last] ^= 0x01;
    assert!(AggTotalsReader::verify(&bad, 2, 4).is_err());
}

#[test]
fn sec_granule_state_base_v2_visibility_bitmaps_and_dv_join() {
    let entries = vec![
        GranuleState {
            slot: 0,
            flags: SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED | SIFT_GSTATE_EXACT_DIGEST,
            dv_gen: 10,
            delta_cut: 5,
            hash_lo: 0x1111,
            hash_hi: 0x2222,
            ndead: 3,
            dv_slice: 0,
            col_off: 0,
            col_count: 2,
        },
        GranuleState {
            slot: 3,
            flags: SIFT_GSTATE_HAS_DELTA,
            dv_gen: 0,
            delta_cut: 9,
            hash_lo: 0x3333,
            hash_hi: 0x4444,
            ndead: 0,
            dv_slice: u32::MAX,
            col_off: 2,
            col_count: 1,
        },
    ];
    let cols = vec![
        GranuleColDigest {
            attnum: 1,
            reserved: [0; 3],
            hash_lo: 0xAA,
            hash_hi: 0xBB,
        },
        GranuleColDigest {
            attnum: 3,
            reserved: [0; 3],
            hash_lo: 0xCC,
            hash_hi: 0xDD,
        },
        GranuleColDigest {
            attnum: 2,
            reserved: [0; 3],
            hash_lo: 0xEE,
            hash_hi: 0xFF,
        },
    ];

    let wire_v2 = GranuleStateSec::serialize(&entries, &cols, SIFT_GSTATE_HDR_APPLIED).unwrap();
    let dec = GranuleStateSec::decode(&wire_v2).unwrap();
    assert_eq!(dec.entries, entries);
    assert_eq!(dec.cols, cols);
    let st0 = dec.find(0).unwrap();
    // Project digest onto attnum 1 (bit 1) and attnum 3 (bit 3), matching `sift_cd_att_bit`.
    assert_eq!(dec.project_digest(st0, 1u64 << 1), Some((0xAA, 0xBB)));
    assert_eq!(
        dec.project_digest(st0, (1u64 << 1) | (1u64 << 3)),
        Some((0xAA ^ 0xCC, 0xBB ^ 0xDD))
    );
    assert_eq!(dec.project_digest(st0, 1u64 << 5), None);

    // Legacy v1 (48-byte entries) upgrades cleanly and clears EXACT_DIGEST.
    let wire_base = GranuleStateSec::serialize_base(&entries, SIFT_GSTATE_HDR_APPLIED).unwrap();
    let dec_base = GranuleStateSec::decode(&wire_base).unwrap();
    assert_eq!(dec_base.entries.len(), 2);
    assert_eq!(dec_base.entries[0].flags & SIFT_GSTATE_EXACT_DIGEST, 0);

    // Corruption: bad magic or truncated body rejected.
    let mut bad = wire_v2.clone();
    bad[0] ^= 0xFF;
    assert!(GranuleStateSec::decode(&bad).is_err());
    assert!(GranuleStateSec::decode(&wire_v2[..wire_v2.len() - 4]).is_err());

    // Granule liveness bitmap + visibility classification.
    let bm = GranuleStateBitmap::from_granules(&[
        (100, 0, true, true),   // AllVisible
        (100, 100, true, true), // AllDead
        (100, 10, true, true),  // Mixed
        (100, 0, false, true),  // Mixed (inserts not settled)
    ]);
    assert_eq!(bm.classify(0), GranuleLiveness::AllVisible);
    assert_eq!(bm.classify(1), GranuleLiveness::AllDead);
    assert_eq!(bm.classify(2), GranuleLiveness::Mixed);
    assert_eq!(bm.classify(3), GranuleLiveness::Mixed);
    assert_eq!(bm.count_all_visible(), 1);
    assert_eq!(bm.count_all_dead(), 1);
    assert_eq!(bm.count_mixed(), 2);

    assert_eq!(
        part_vis_class(
            SIFT_PART_FLAG_ALL_VISIBLE,
            50,
            INVALID_BLOCK_NUMBER,
            0,
            false,
            100
        ),
        GranuleVisClass::PartClean
    );
    assert_eq!(
        part_vis_class(
            SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED,
            50,
            42,
            80,
            false,
            100
        ),
        GranuleVisClass::PartSettledDv
    );
    assert_eq!(
        granule_vis_class(0, GDESC_ALL_FROZEN, 50, 0, false, 100),
        GranuleVisClass::GranuleSettled
    );

    // dv_join: shift + settle deletes below strip_horizon.
    let dv1 = DvSet {
        part_gen: 1,
        dv_gen: 1,
        ngranules: 2,
        granules: vec![DvGran {
            granule_id: 1,
            dead_rows: vec![(5, 40), (9, 150)],
        }],
    };
    let dv2 = DvSet {
        part_gen: 2,
        dv_gen: 2,
        ngranules: 3,
        granules: vec![DvGran {
            granule_id: 2,
            dead_rows: vec![(1, 80)],
        }],
    };
    let (joined, stripped) = dv_concat_shifted(
        &[
            DvJoinIn {
                dv: Some(&dv1),
                ngranules: 2,
            },
            DvJoinIn {
                dv: Some(&dv2),
                ngranules: 3,
            },
        ],
        99,
        100,
        100,
    );
    let jdv = joined.unwrap();
    assert_eq!(jdv.ngranules, 5);
    assert_eq!(jdv.granules.len(), 2);
    assert_eq!(jdv.granules[0].granule_id, 1);
    assert_eq!(jdv.granules[0].dead_rows, vec![(5, 0), (9, 150)]);
    assert_eq!(jdv.granules[1].granule_id, 4);
    assert_eq!(jdv.granules[1].dead_rows, vec![(1, 0)]);
    assert_eq!(stripped, 80);

    assert!(dv_join_sparse(&[1000, 1000], &[10, 5], 5));
    assert!(!dv_join_sparse(&[1000, 1000], &[60, 5], 5));
    assert!(dv_join_keeps_sketch(&[1000, 1000], &[10, 10]));
    assert!(!dv_join_keeps_sketch(&[1000, 1000], &[15, 10]));
}

#[test]
fn sec_dyn_jsonb_and_rdep_and_defaults_and_choices_roundtrip() {
    let host = TrackingCompHost::mem();
    let rel = RelHandle::null();
    let mut alloc = BumpAlloc::new(1);

    // 1. SEC_DYN_JSONB round-trip inside a real PHD2 part.
    let d0 = JsonbOwned::Object(vec![
        ("hotel".to_owned(), JsonbOwned::Int64(101)),
        ("city".to_owned(), JsonbOwned::String("Lisbon".to_owned())),
    ]);
    let d1 = JsonbOwned::Object(vec![
        ("hotel".to_owned(), JsonbOwned::Int64(202)),
        ("city".to_owned(), JsonbOwned::String("Porto".to_owned())),
    ]);
    let d2 = JsonbOwned::Object(vec![
        ("hotel".to_owned(), JsonbOwned::Int64(303)),
        ("city".to_owned(), JsonbOwned::String("Faro".to_owned())),
    ]);
    let dyn_cfg = DynConfig {
        min_rows_promote: 2,
        granule_rows: 2,
        ..DynConfig::default()
    };
    let dyn_sec = build_dyn_jsonb_section(dyn_cfg, &[Some(&d0), Some(&d1), Some(&d2)], false)
        .unwrap()
        .unwrap();

    // 2. SEC_SCHEMA_DEFAULTS round-trip + catalog check + error cases.
    let mut defs = SchemaDefaults::new();
    assert_eq!(defs.add(DefaultVal::int(2, 42)), DefaultsStatus::Ok);
    assert_eq!(defs.add(DefaultVal::f8(4, 3.5)), DefaultsStatus::Ok);
    assert_eq!(
        defs.add(DefaultVal::bytes(6, b"usd".to_vec())),
        DefaultsStatus::Ok
    );
    assert_eq!(
        defs.add(DefaultVal::null(8, DefaultKind::Int)),
        DefaultsStatus::Ok
    );
    assert_eq!(defs.add_dropped(5), DefaultsStatus::Ok);
    assert_eq!(defs.add_dropped(2), DefaultsStatus::OrderBad);
    assert_eq!(defs.add_dropped(6), DefaultsStatus::Overlap);
    let defs_wire = defs.encode().unwrap();
    let dec_defs = SchemaDefaults::decode(&defs_wire).unwrap();
    assert_eq!(dec_defs, defs);
    assert_eq!(dec_defs.check_against_catalog(&defs), Ok(()));

    let mut diff_cat = defs.clone();
    diff_cat.entries[0].int_val = 99;
    assert_eq!(dec_defs.check_against_catalog(&diff_cat), Err(2));

    let mut bad_defs = defs_wire.clone();
    bad_defs.push(0);
    assert_eq!(
        SchemaDefaults::decode_with_status(&bad_defs),
        Err(DefaultsStatus::Trailing)
    );
    let mut bad_crc = defs_wire.clone();
    let tail = bad_crc.len() - 1;
    bad_crc[tail] ^= 1;
    assert_eq!(
        SchemaDefaults::decode_with_status(&bad_crc),
        Err(DefaultsStatus::CrcBad)
    );

    // 3. Write part carrying SEC_DYN_JSONB + SEC_SCHEMA_DEFAULTS and verify choices.
    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_gen: 88,
        part_id: 4,
        level: 2,
        ncols: 40,
        nrows: 25_000,
        ngranules: 4,
        ..PartWriteOpts::default()
    };
    let wres = write_part(
        &host,
        rel,
        &mut alloc,
        &opts,
        vec![
            dyn_sec,
            SecInput::new(SiftSectionTag::SecSchemaDefaults, defs_wire),
        ],
    )
    .unwrap();
    let part = open_part(&host, rel, wres.header_blk, 88, 4).unwrap();
    let dp = open_dyn_jsonb_section(&host, rel, &part).unwrap().unwrap();
    assert_eq!(dp.get_value(0, b"hotel"), Some(DynValue::Int64(101)));
    assert_eq!(dp.get_value(2, b"city"), Some(DynValue::String(b"Faro")));

    let advice = advise_part_policy(2, 40, 25_000, 4, true);
    assert_eq!(advice.compress_tier, CompressTier::ColdL2);
    assert!(advice.use_wide_layout);
    assert!(advice.build_tid_hash);
    assert!(advice.build_point_dir);

    let summary = tally_part_choices(&[&part]);
    assert_eq!(summary.parts, 1);
    assert_eq!(summary.cold_l2_parts, 1);
    assert!(summary.section_rows.iter().any(|r| r.choice == "dyn_jsonb"));

    // 4. RDEP v1 exercising ALL 4 adaptive encodings: SINGLETON, DELTA, RUNS, BITMAP.
    let mut rb = RdepBuilder::new(0);
    // Singleton: 1 slice
    rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 10, 7);
    // Delta: sparse widely spaced slices
    for &s in &[5u32, 50_000, 120_000, 300_000] {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 20, s);
    }
    // Runs: 2 contiguous runs of length 50 separated by gap
    for s in 100..150u32 {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 30, s);
    }
    for s in 1000..1050u32 {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 30, s);
    }
    // Bitmap: dense alternating slices in a compact span
    for s in (0..64u32).step_by(2) {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 40, s);
    }
    // Composite key
    rb.add_composite(
        SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
        9,
        0xCAFE,
        Some(b"US"),
        None,
        Some(b"VIP"),
        12,
    );
    let rdep_bytes = rb.finish(300_000).unwrap().unwrap();
    let rdir = RdepDir::verify(&rdep_bytes).unwrap();

    let encs: Vec<u8> = rdir.entries().iter().map(|e| e.enc).collect();
    assert!(encs.contains(&SIFT_RDEP_ENC_SINGLETON));
    assert!(encs.contains(&SIFT_RDEP_ENC_DELTA));
    assert!(encs.contains(&SIFT_RDEP_ENC_RUNS));
    assert!(encs.contains(&SIFT_RDEP_ENC_BITMAP));

    assert_eq!(
        rdir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 10)
            .unwrap(),
        vec![7]
    );
    assert_eq!(
        rdir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 20)
            .unwrap(),
        vec![5, 50_000, 120_000, 300_000]
    );
    assert_eq!(
        rdir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 30)
            .unwrap()
            .len(),
        100
    );
    assert_eq!(
        rdir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, 1, 40)
            .unwrap()
            .len(),
        32
    );
    let canon = encode_composite_key(Some(b"US"), None, Some(b"VIP")).unwrap();
    assert_eq!(
        rdir.lookup_hash(SIFT_RDEP_DOMAIN_SCOPE_MEMBER, 9, 0xCAFE, Some(&canon))
            .unwrap(),
        vec![12]
    );

    // Corrupt RDEP magic rejected.
    let mut bad_rdep = rdep_bytes;
    bad_rdep[0] ^= 0x11;
    assert!(RdepDir::verify(&bad_rdep).is_err());
}
