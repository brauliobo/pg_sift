#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_wire::caps::*;
use sift_f2_wire::epoch_wire::*;
use sift_f2_wire::synopses::*;

#[test]
fn pcsy_ver1_v2_v3_roundtrip_and_corruption() {
    let syn = SiftPreaggCostSynopsis {
        hdr: SiftPreaggCostSynopsisHdr {
            magic: SIFT_PREAGG_SYNOPSIS_MAGIC,
            version: SIFT_PREAGG_SYNOPSIS_VERSION,
            ncubes: 2,
            flags: SIFT_PSYN_HAS_CUBE_STATS | SIFT_PSYN_HAS_FAMILY_META,
            crc32c: 0,
            derived_link_gen: 77,
            derived_link_blk: 12,
            nderived_links: 5,
            link_hdr: SiftDerivedLinkHeader {
                base_relnumber: 16384,
                base_spc_oid: 1663,
                base_schema_hash: 0xDEAD_BEEF,
                spec_hash: 0x1234_5678,
                derived_state: SiftDerivedState::Ready as u8,
                link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
                global_derived_bytes: [1, 2, 3, 4, 5, 6],
                synced_base_manifest_version: 99,
                total_linked_rows: 1_000_000,
                total_derived_bytes: 65536,
            },
            sample_part_bytes: 8192,
            fm_total_stream_bytes: 4096,
            fm_grain: 2,
            pad0: 0,
            fm_ncond_preds: 3,
            fm_flags: 1,
        },
        cubes: vec![
            SiftPreaggCostSynopsisCube {
                cube_bytes: 1024,
                cube_cells: 500,
                fm_cell_count: 5000,
                fm_stream_bytes: 2048,
                fm_block_count: 4,
                fm_ndims: 2,
                fm_nmeasures: 3,
                fm_ncond_streams: 1,
                soa_blocks: 8,
                lead_keys: 128,
                fm_elem_count: 9000,
                fm_member_row_count: 10000,
            },
            SiftPreaggCostSynopsisCube {
                cube_bytes: 512,
                cube_cells: 100,
                fm_cell_count: 1000,
                fm_stream_bytes: 1024,
                fm_block_count: 2,
                fm_ndims: 1,
                fm_nmeasures: 2,
                fm_ncond_streams: 0,
                soa_blocks: 2,
                lead_keys: 32,
                fm_elem_count: 0,
                fm_member_row_count: 0,
            },
        ],
    };

    // v3 round-trip (64 B/cube)
    let wire_v3 = syn.encode().unwrap();
    assert_eq!(wire_v3.len(), SiftPreaggCostSynopsis::wire_bytes(2));
    let dec_v3 =
        SiftPreaggCostSynopsis::decode(&wire_v3, SIFT_F24_PLANNER_COST_SYNOPSIS, 77, 12, 5)
            .unwrap();
    assert_eq!(dec_v3.cubes, syn.cubes);
    assert_eq!(dec_v3.hdr.link_hdr, syn.hdr.link_hdr);

    // v1 (40 B/cube) decodes cleanly with zeroed tail fields
    let wire_base = syn
        .encode_version(
            SIFT_PREAGG_SYNOPSIS_VERSION_1,
            SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE,
        )
        .unwrap();
    let dec_base = SiftPreaggCostSynopsis::decode_raw(&wire_base).unwrap();
    assert_eq!(dec_base.cubes[0].fm_block_count, 4);
    assert_eq!(dec_base.cubes[0].soa_blocks, 0);
    assert_eq!(dec_base.cubes[0].fm_elem_count, 0);

    // v2 (48 B/cube) decodes soa_blocks/lead_keys and zeroes elem/member counts
    let wire_v2 = syn
        .encode_version(
            SIFT_PREAGG_SYNOPSIS_VERSION_2,
            SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE,
        )
        .unwrap();
    let dec_v2 = SiftPreaggCostSynopsis::decode_raw(&wire_v2).unwrap();
    assert_eq!(dec_v2.cubes[0].soa_blocks, 8);
    assert_eq!(dec_v2.cubes[0].lead_keys, 128);
    assert_eq!(dec_v2.cubes[0].fm_elem_count, 0);

    // Bit 53 missing / link mismatch / CRC tamper rejected
    assert!(SiftPreaggCostSynopsis::decode(&wire_v3, 0, 77, 12, 5).is_err());
    assert!(
        SiftPreaggCostSynopsis::decode(&wire_v3, SIFT_F24_PLANNER_COST_SYNOPSIS, 78, 12, 5)
            .is_err()
    );
    let mut bad = wire_v3;
    bad[40] ^= 0x01;
    assert!(SiftPreaggCostSynopsis::decode_raw(&bad).is_err());
}

#[test]
fn cpsy_and_spsy_roundtrip_bloom_and_list_cube() {
    // CPSY v1
    let cpsy = SiftColPlanSynopsis {
        hdr: SiftColPlanSynopsisHdr {
            magic: SIFT_COL_SYNOPSIS_MAGIC,
            version: SIFT_COL_SYNOPSIS_VERSION,
            ncols: 1,
            njoints: 1,
            flags: SIFT_CSYN_ALL_PARTS | SIFT_CSYN_HAS_PREAGG,
            crc32c: 0,
            manifest_version: 50,
            schema_hash: 0xABCD_1234,
            nfiles: 8,
            total_live_rows: 250_000,
            total_granules: 32,
            column_bytes: 1_048_576,
            reserved: 0,
        },
        cols: vec![SiftColPlanSynopsisCol {
            flags: 0x03,
            ndv_est: 1024.5,
            avg_comp_bytes_row: 3.25,
            min_i64: -500,
            max_i64: 50_000,
            ..SiftColPlanSynopsisCol::default()
        }],
        joints: vec![SiftCardJoint {
            col_a: 0,
            col_b: 1,
            pad: 0,
            ndv_est: 4096.0,
        }],
    };
    let cwire = cpsy.encode().unwrap();
    let cdec = SiftColPlanSynopsis::decode(
        &cwire,
        SIFT_F25_COL_SYNOPSIS,
        55,
        Some(0xABCD_1234),
        Some(1),
    )
    .unwrap();
    assert_eq!(cdec.cols, cpsy.cols);
    assert_eq!(cdec.joints, cpsy.joints);
    // Future manifest_version or bad schema_hash rejected
    assert!(SiftColPlanSynopsis::decode(&cwire, SIFT_F25_COL_SYNOPSIS, 49, None, None).is_err());
    assert!(
        SiftColPlanSynopsis::decode(&cwire, SIFT_F25_COL_SYNOPSIS, 55, Some(0x9999), None).is_err()
    );

    // SPSY v1 with SIFT_SSYN_HAS_LIST_CUBE + 512-bit Bloom + sorted top_keys
    let mut bloom = [0u64; 8];
    scope_synopsis_bloom_add(&mut bloom, 100);
    scope_synopsis_bloom_add(&mut bloom, 500);
    assert!(scope_synopsis_bloom_test(&bloom, 100));
    assert!(scope_synopsis_bloom_test(&bloom, 500));

    let spsy = SiftScopePlanSynopsis {
        hdr: SiftScopePlanSynopsisHdr {
            magic: SIFT_SCOPE_SYNOPSIS_MAGIC,
            version: SIFT_SCOPE_SYNOPSIS_VERSION,
            ntop_keys: 2,
            flags: SIFT_SSYN_HAS_SUMMARY | SIFT_SSYN_HAS_LAYOUT | SIFT_SSYN_HAS_LIST_CUBE,
            crc32c: 0,
            derived_link_gen: 11,
            derived_link_blk: 3,
            nderived_links: 1,
            summary_gen: 99,
            covered_base_rows: 100_000,
            total_keys: 1000,
            key_min: 1,
            key_max: 2000,
            key_bloom: bloom,
            ndims: 2,
            nrollups: 1,
            nrings: 1,
            njournals: 1,
            topk: 64,
            time_leaf: 1,
            ..SiftScopePlanSynopsisHdr::default()
        },
        top_keys: vec![
            SiftScopePlanSynopsisKey {
                scope_key: 10,
                row_count: 5000,
                granule_count: 12,
                member_count: 8,
            },
            SiftScopePlanSynopsisKey {
                scope_key: 20,
                row_count: 4000,
                granule_count: 9,
                member_count: 6,
            },
        ],
    };
    let swire = spsy.encode().unwrap();
    assert_eq!(swire.len(), SiftScopePlanSynopsis::wire_bytes(2));
    let sdec = SiftScopePlanSynopsis::decode(&swire, SIFT_F25_SCOPE_SYNOPSIS, 11, 3, 1).unwrap();
    assert!(sdec.has_list_cube());
    assert_eq!(sdec.find_key(10).unwrap().row_count, 5000);
    assert!(sdec.find_key(15).is_none());
    assert!(sdec.may_have_key(10));
    assert!(sdec.may_have_key(500));
    assert!(!sdec.may_have_key(5000)); // outside [key_min, key_max]

    let mut sbad = swire;
    sbad[200] ^= 0x80;
    assert!(SiftScopePlanSynopsis::decode_raw(&sbad).is_err());
}

#[test]
fn derived_roots_v0_to_v4_epoch_key_and_sorted_epochs() {
    let base_link = SiftDerivedLinkHeader {
        base_relnumber: 5000,
        base_spc_oid: 1663,
        base_schema_hash: 0xCAFE_BABE,
        spec_hash: 0x0102_0304,
        derived_state: SiftDerivedState::Ready as u8,
        link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
        global_derived_bytes: [0; 6],
        synced_base_manifest_version: 10,
        total_linked_rows: 100,
        total_derived_bytes: 4096,
    };
    let page_hdr = GranuleDirPageHdr {
        magic: 0,
        level: 0,
        n: 1,
        crc32c: 0,
        ordinal: 1,
        root: base_link,
    };

    // V0/V1 (PGD1)
    let mut buf = [0u8; 256];
    let v1 = DerivedRootWire::V0V1 { page_hdr };
    let n1 = v1.encode(&mut buf).unwrap();
    assert_eq!(n1, 64);
    assert!(matches!(
        DerivedRootWire::decode(&buf[..n1]).unwrap(),
        DerivedRootWire::V0V1 { .. }
    ));

    // V2 (PGD2 with watermark + lookup cert)
    let v2 = DerivedRootWire::V2 {
        page_hdr,
        has_dv: true,
        validated: Some(SiftDerivedWatermark {
            version: 10,
            head: 42,
            count: 3,
        }),
        resume: None,
        certified_lookup: Some([
            SiftConnStamp {
                lineage: 1,
                xmin: 100,
                reserved: 2,
            },
            SiftConnStamp {
                lineage: 2,
                xmin: 200,
                reserved: 2,
            },
        ]),
    };
    let n2 = v2.encode(&mut buf).unwrap();
    assert_eq!(n2, 64 + 16 + 32);
    let dec_v2 = DerivedRootWire::decode(&buf[..n2]).unwrap();
    assert_eq!(
        dec_v2,
        DerivedRootWire::V2 {
            page_hdr: GranuleDirPageHdr {
                magic: KEYED_DIR_MAGIC,
                ..page_hdr
            },
            has_dv: true,
            validated: Some(SiftDerivedWatermark {
                version: 10,
                head: 42,
                count: 3,
            }),
            resume: None,
            certified_lookup: Some([
                SiftConnStamp {
                    lineage: 1,
                    xmin: 100,
                    reserved: 2,
                },
                SiftConnStamp {
                    lineage: 2,
                    xmin: 200,
                    reserved: 2,
                },
            ]),
        }
    );

    // V3 (PGD3)
    let root_v3 = DerivedRootV3 {
        validated: SiftDerivedWatermark {
            version: 10,
            head: 7,
            count: 2,
        },
        resume: SiftDerivedResumeCursor::with_target(5, 1, 20),
        certified_lookup: [SiftConnStamp::default(); 2],
        flags: DERIVED_ROOT_V3_HAS_VALIDATED | DERIVED_ROOT_V3_HAS_DIAG,
        next_slice_id: 9,
        corr_ack_seq: 4,
        total_slack_bytes: 128,
        diag_version: DERIVED_ROOT_V3_DIAG_VERSION,
        diag_dirty_granules: 1,
    };
    assert_eq!(root_v3.resume.target(), 20);
    let v3 = DerivedRootWire::V3 {
        page_hdr,
        root: root_v3,
    };
    let n3 = v3.encode(&mut buf).unwrap();
    assert_eq!(n3, 64 + 96);
    assert!(
        matches!(DerivedRootWire::decode(&buf[..n3]).unwrap(), DerivedRootWire::V3 { root, .. } if root == root_v3)
    );

    // V4 (PGD4)
    let root_v4 = DerivedRootV4 {
        v3: root_v3,
        epoch_digest: 0xDEAD_BEEF_CAFE_BABE,
        epoch_levels: 2,
        v4_flags: 0,
        epoch_pages: 5,
    };
    let v4 = DerivedRootWire::V4 {
        page_hdr,
        root: root_v4,
    };
    let n4 = v4.encode(&mut buf).unwrap();
    assert_eq!(n4, 64 + 112);
    assert!(
        matches!(DerivedRootWire::decode(&buf[..n4]).unwrap(), DerivedRootWire::V4 { root, .. } if root == root_v4)
    );

    // Multi-partition EpochKey & typestate SortedEpochs (rc18-1 regression prevention!)
    let k_p1_hi = EpochKey::new(1, 999);
    let k_p2_lo = EpochKey::new(2, 1);
    assert!(k_p1_hi < k_p2_lo); // part_id is primary key!

    let mut epochs = [
        SiftDerivedEpoch {
            src_gen: 1,
            dv_gen: 0,
            ndead: 0,
            part_id: 2,
            settled: 1,
        },
        SiftDerivedEpoch {
            src_gen: 999,
            dv_gen: 5,
            ndead: 12,
            part_id: 1,
            settled: 1,
        },
        SiftDerivedEpoch {
            src_gen: 10,
            dv_gen: 0,
            ndead: 0,
            part_id: 1,
            settled: 0,
        },
    ];
    // Unsorted rejected by SortedEpochs::validate
    assert!(SortedEpochs::validate(&epochs).is_err());

    let sorted = SortedEpochs::sort_in_place(&mut epochs).unwrap();
    assert_eq!(sorted.get(0).unwrap().key(), EpochKey::new(1, 10));
    assert_eq!(sorted.get(1).unwrap().key(), EpochKey::new(1, 999));
    assert_eq!(sorted.get(2).unwrap().key(), EpochKey::new(2, 1));
    assert_eq!(sorted.find(EpochKey::new(1, 999)).unwrap().ndead, 12);
    assert!(sorted.find(EpochKey::new(3, 1)).is_none());
    let d1 = sorted.digest();
    assert_ne!(d1, 0);

    // Duplicate EpochKey rejected
    let dup = [epochs[0], epochs[0]];
    assert!(SortedEpochs::validate(&dup).is_err());

    // V4 leaf header, slice record, compact part, EpochTreePageHdr round-trips
    let lh = DerivedV4LeafHeader {
        ncompact: 2,
        nfull: 1,
        nstamps: 1,
        flags: V4_LEAF_FLAG_LZ4,
    };
    let mut b8 = [0u8; 8];
    lh.encode(&mut b8).unwrap();
    assert_eq!(DerivedV4LeafHeader::decode(&b8).unwrap(), lh);
    assert_eq!(lh.raw_body_bytes(10), Some(10 * 48 + 2 * 16 + 312 + 32));

    let sr = SiftDerivedSliceRecord {
        src_gen: 10,
        derived_gen: 20,
        src_dv_gen: 3,
        src_ndead: 4,
        flags: SIFT_DERIVED_PAYLOAD_SLICE,
        granule: 5,
        payload_slice: (3 << 16) | 1,
        nrows_lo: 8192,
        part_slot: 0,
        slice_flags: DERIVED_SLICE_HAS_STAMPS,
    };
    let mut b48 = [0u8; 48];
    sr.encode(&mut b48).unwrap();
    assert_eq!(SiftDerivedSliceRecord::decode(&b48).unwrap(), sr);

    let cp = DerivedCompactPart {
        header_blk: 55,
        nbytes: 12345,
        ngranules: 4,
        section_flags: 0x001F,
        flags: 0x0001,
        level: 1,
        ext_flags: 0,
    };
    let mut b16 = [0u8; 16];
    cp.encode(&mut b16).unwrap();
    assert_eq!(DerivedCompactPart::decode(&b16).unwrap(), cp);

    let et = EpochTreePageHdr {
        magic: EPOCH_TREE_MAGIC,
        level: 0,
        n: 200,
        crc32c: 0x1122_3344,
        flags: EPOCH_TREE_FLAG_LZ4,
        reserved: 0,
    };
    et.encode(&mut b16).unwrap();
    assert_eq!(EpochTreePageHdr::decode(&b16).unwrap(), et);
}

#[test]
fn trme_base_and_v2_roundtrip_alignment_and_corruption() {
    // TRME v2 with odd ncodes (3 u32s = 12 bytes) exercises 8-byte alignment padding before col_digests[]
    let ev = TransformEventWire {
        hdr: SiftTransformEvent {
            magic: SIFT_TRANSFORM_EVENT_MAGIC,
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COL_LINEAGE,
            seq: 7,
            manifest_before: 10,
            manifest_after: 11,
            part_id: 1,
            ..SiftTransformEvent::default()
        },
        srcs: vec![SiftTransformPart {
            generation: 100,
            rows: 5000,
            ndead: 10,
            dv_gen: 101,
            delta_digest: 0xAA,
            ngranules: 2,
            flags: SIFT_XFORM_PART_HAS_DV,
        }],
        outs: vec![SiftTransformPart {
            generation: 102,
            rows: 4990,
            ndead: 0,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 2,
            flags: 0,
        }],
        runs: vec![SiftTransformRun {
            src_idx: 0,
            src_first: 0,
            dst_idx: 0,
            dst_first: 0,
            count: 2,
            flags: SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_COL_LINEAGE,
        }],
        states: vec![SiftTransformState {
            src_idx: 0,
            granule: 0,
            dv_gen: 101,
            delta_cut: 0,
            delta_hash_lo: 0x0003, // attnum_bloom
            delta_hash_hi: xform_state_pack_cols(0, 2),
            ndead: 10,
            flags: SIFT_XFORM_STATE_COL_LINEAGE,
        }],
        dicts: vec![SiftTransformDict {
            src_idx: 0,
            dst_idx: 0,
            leaf: 1,
            flags: SIFT_XFORM_DICT_REMAPPED,
            ncodes: 3,
            code_off: 0,
            reserved: 0,
        }],
        codes: vec![2, 0, 1],
        col_digests: vec![
            SiftTransformColDigest {
                attnum: 1,
                reserved: [0; 3],
                hash_lo: 0x1111,
                hash_hi: 0x2222,
            },
            SiftTransformColDigest {
                attnum: 2,
                reserved: [0; 3],
                hash_lo: 0x3333,
                hash_hi: 0x4444,
            },
        ],
    };

    let wire = ev.encode().unwrap();
    let dec = TransformEventWire::decode(&wire).unwrap();
    assert_eq!(dec.hdr.version, SIFT_TRANSFORM_VERSION_V2);
    assert_eq!(dec.codes, vec![2, 0, 1]);
    assert_eq!(dec.col_digests, ev.col_digests);
    assert_eq!(xform_state_unpack_cols(dec.states[0].delta_hash_hi), (0, 2));

    // v1 round-trip
    let ev_base = TransformEventWire {
        hdr: SiftTransformEvent {
            version: SIFT_TRANSFORM_VERSION,
            flags: SIFT_XFORM_F_EXACT_RUNS,
            seq: 1,
            ..SiftTransformEvent::default()
        },
        srcs: ev.srcs.clone(),
        outs: ev.outs.clone(),
        ..TransformEventWire::default()
    };
    let wire_base = ev_base.encode().unwrap();
    let dec_base = TransformEventWire::decode(&wire_base).unwrap();
    assert_eq!(dec_base.hdr.version, SIFT_TRANSFORM_VERSION);
    assert!(dec_base.col_digests.is_empty());

    // Corrupt CRC32C rejected
    let mut bad_crc = wire;
    bad_crc[40] ^= 0x01;
    assert!(TransformEventWire::decode(&bad_crc).is_err());

    // v1 with non-zero ncol_digests rejected
    let mut bad_base = wire_base;
    bad_base[76..80].copy_from_slice(&1u32.to_le_bytes());
    assert!(TransformEventWire::decode(&bad_base).is_err());

    // v2 out-of-range col_digests slice rejected
    let mut bad_slice_ev = ev;
    bad_slice_ev.states[0].delta_hash_hi = xform_state_pack_cols(1, 5);
    let bad_slice_wire = bad_slice_ev.encode().unwrap();
    assert!(TransformEventWire::decode(&bad_slice_wire).is_err());
}
