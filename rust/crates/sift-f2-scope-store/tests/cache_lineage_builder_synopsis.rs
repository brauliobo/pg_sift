#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `HotCache` generation invalidation & MVCC visibility, `ScopeLineage` +
//! `TransformLog` handoff, `CompactionBridge`, `ScopeRouter`, `PairSpool` /
//! `TwoHopResolver` / `Lz4SpillFile`, `ScopeBuilder` incremental + fused merge,
//! `SiblingPreaggBridge`, and `SPSY` Block 0 plan synopsis maintenance.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sift_f2_cube::pool::MemSpillFile;
use sift_f2_cube::shape::{SiftScopeCubeAcc, SiftScopeNeedMask, USECS_PER_DAY};
use sift_f2_preagg::wire::{MeasKind, PreaggMeasure};
use sift_f2_wire::caps::{
    SIFT_F2_FMT_2_5, SIFT_F25_SCOPE_SYNOPSIS, SIFT_FORMAT2_MAJOR, SIFT_MAGIC,
    SiftDerivedLinkHeader, SiftMetaCommon,
};
use sift_f2_wire::meas_mask::SiftMeasMask;
use sift_f2_wire::page::{BLCKSZ, PageWriter, SiftPageType};
use sift_f2_wire::synopses::SiftScopeStampImage;
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_EVENT_MAGIC, SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_F_COL_LINEAGE,
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_EXACT_RUNS, SIFT_XFORM_STATE_PART_FOLD,
    SiftTransformEvent, SiftTransformPart, SiftTransformRun, SiftTransformState,
    TransformEventWire,
};

use sift_f2_scope_store::{
    BuildRefreshMode, CompactionBridge, DvDeltaEntry, DvDeltaKey, FusedWorkerOutput, HotCache,
    HotSubKey, LineageLog, LiveAddedRow, LiveCubeKey, Lz4SpillReader, Lz4SpillWriter, OverlayQuery,
    PairProbe, PairRow, PairSpool, PartMapEntry, PlanSynopsisInput, PlanSynopsisKeyStats,
    PlanSynopsisLayout, RelLocatorKey, ScopeAbsorbed, ScopeBuildInput, ScopeBuilder, ScopeLineage,
    ScopeMemberLookup, ScopeOverlay, ScopePartDiff, ScopeRefreshPolicy, ScopeRoutePart,
    ScopeRouter, SiblingPreaggBridge, TwoHopResolver, apply_synopsis_to_block0,
    build_plan_synopsis, read_synopsis_from_block0,
};

#[test]
fn hot_cache_bounded_lru_mvcc_and_generation_invalidation() {
    let hc = HotCache::new(8192);
    let loc1 = RelLocatorKey {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 100,
    };
    let loc2 = RelLocatorKey {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 200,
    };

    // Bounded LRU eviction: inserting 4 x 3 KiB blocks into an 8 KiB cache must evict older entries.
    for i in 0..4u32 {
        let key = HotSubKey {
            locator: loc1,
            chunk_gen: 10 + u64::from(i),
            stream_id: 0,
            sub_idx: i,
        };
        assert!(hc.put_sub(key, Arc::from(vec![i as u8; 3000])));
    }
    let st = hc.stats();
    assert!(st.live_bytes <= 8192);
    assert!(st.evictions >= 2);

    // Generation invalidation: entries below min_gen = 13 must vanish while >= 13 remain.
    hc.invalidate_below_gen(loc1, 13);
    assert!(
        hc.get_sub(
            HotSubKey {
                locator: loc1,
                chunk_gen: 12,
                stream_id: 0,
                sub_idx: 2,
            },
            Some(3000)
        )
        .is_none()
    );
    assert!(
        hc.get_sub(
            HotSubKey {
                locator: loc1,
                chunk_gen: 13,
                stream_id: 0,
                sub_idx: 3,
            },
            Some(3000)
        )
        .is_some()
    );

    // MVCC settled visibility + need_columns_cover check on DvDeltaEntry & LiveCube.
    let dv_key = DvDeltaKey {
        locator: loc2,
        summary: loc2,
        part_gen: 50,
        dv_gen: 5,
        meta_gen: 20,
        ..DvDeltaKey::default()
    };
    let mut wide_need = SiftScopeNeedMask::ALL;
    wide_need.meas_mask = SiftMeasMask::low_bits(4);
    let dv_val = Arc::new(DvDeltaEntry {
        nrows: 2,
        need: wide_need,
        settled: true,
        settled_after: 500,
        ..DvDeltaEntry::default()
    });
    assert!(hc.put_dv_delta(dv_key, dv_val));

    let narrow_want = SiftScopeNeedMask {
        meas_mask: SiftMeasMask::low_bits(2),
        ..SiftScopeNeedMask::default()
    };
    // snap_xmin <= settled_after => NOT visible!
    assert!(hc.get_dv_delta(dv_key, narrow_want, 1, 500).is_none());
    // snap_xmin > settled_after => visible!
    assert!(hc.get_dv_delta(dv_key, narrow_want, 1, 501).is_some());

    // LiveCube cache + epoch bump global invalidation.
    let shape = common::make_test_shape(2, 0, 0);
    let lc_key = LiveCubeKey {
        locator: loc2,
        summary: loc2,
        meta_gen: 20,
        scope_key: 7,
        ..LiveCubeKey::default()
    };
    assert!(hc.put_live_cube(
        lc_key,
        Some(Arc::new(SiftScopeCubeAcc::new(shape).unwrap())),
        SiftScopeNeedMask::ALL,
        true,
        400,
        0,
    ));
    assert!(hc.get_live_cube(lc_key, narrow_want, 1, 401).is_some());

    let new_epoch = hc.bump_epoch();
    assert_eq!(new_epoch, 2);
    assert!(hc.get_live_cube(lc_key, narrow_want, 1, 999).is_none());
    assert_eq!(hc.stats().live_bytes, 0);
}

#[test]
fn lineage_transform_log_handoff_and_compaction_bridge() {
    let mut lineage = ScopeLineage::new(vec![
        PartMapEntry {
            part_gen: 10,
            granule_base: 0,
            ngranules: 4,
        },
        PartMapEntry {
            part_gen: 11,
            granule_base: 4,
            ngranules: 3,
        },
        PartMapEntry {
            part_gen: 12,
            granule_base: 7,
            ngranules: 2,
        },
    ]);

    // Compaction event (TRME v2 with bit-58 col-lineage bloom): merges parts 10 + 11 -> part 20.
    // Folded column delta touched attnum bit (1 << 7), disjoint from scope read_bloom (1 << 1).
    let trme = TransformEventWire {
        hdr: SiftTransformEvent {
            magic: SIFT_TRANSFORM_EVENT_MAGIC,
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_COL_LINEAGE,
            seq: 1,
            manifest_before: 10,
            manifest_after: 11,
            part_id: 1,
            nsrc: 2,
            nout: 1,
            nruns: 2,
            nstates: 1,
            ..SiftTransformEvent::default()
        },
        srcs: vec![
            SiftTransformPart {
                generation: 10,
                ngranules: 4,
                rows: 400,
                ..SiftTransformPart::default()
            },
            SiftTransformPart {
                generation: 11,
                ngranules: 3,
                rows: 300,
                ..SiftTransformPart::default()
            },
        ],
        outs: vec![SiftTransformPart {
            generation: 20,
            ngranules: 7,
            rows: 700,
            ..SiftTransformPart::default()
        }],
        runs: vec![
            SiftTransformRun {
                src_idx: 0,
                src_first: 0,
                dst_idx: 0,
                dst_first: 0,
                count: 4,
                flags: 0,
            },
            SiftTransformRun {
                src_idx: 1,
                src_first: 0,
                dst_idx: 0,
                dst_first: 4,
                count: 3,
                flags: 0,
            },
        ],
        states: vec![SiftTransformState {
            src_idx: 0,
            granule: 0,
            delta_hash_lo: 1u64 << 7, // folded col bit 7
            flags: SIFT_XFORM_STATE_PART_FOLD,
            ..SiftTransformState::default()
        }],
        dicts: Vec::new(),
        codes: Vec::new(),
        col_digests: Vec::new(),
    };
    lineage.push_transform_event(&trme).unwrap();

    // SLNG wire round-trip check.
    let log = LineageLog {
        hdr: sift_f2_scope_store::LineageLogHdr {
            magic: sift_f2_scope_store::SIFT_LINEAGE_MAGIC,
            version: sift_f2_scope_store::SIFT_LINEAGE_VERSION,
            nevents: 1,
            next_seq: 2,
        },
        events: lineage.events.clone(),
    };
    let log_bytes = log.encode();
    let log_dec = LineageLog::decode(&log_bytes).unwrap();
    assert_eq!(log_dec.events.len(), 1);
    assert_eq!(log_dec.events[0].gran_map.len(), 2);

    let diff = ScopePartDiff {
        retired: vec![10, 11],
        added: vec![PartMapEntry {
            part_gen: 20,
            granule_base: 0,
            ngranules: 7,
        }],
    };
    let mut absorbed = ScopeAbsorbed::default();

    // If scope reads column bit 7 (overlapping folded delta) with no matching absorbed digest -> declined!
    let declined = lineage.plan_handoff(&diff, &absorbed, 1u64 << 7, false);
    assert!(!declined.metadata_only);

    // If scope reads column bit 1 (disjoint from bit 7) -> pure metadata-only handoff succeeds!
    let plan = lineage.plan_handoff(&diff, &absorbed, 1u64 << 1, false);
    assert!(plan.metadata_only);
    assert_eq!(plan.gen_swaps.len(), 2);
    assert!(plan.extra_added.is_empty());
    assert!(plan.remaining_retired.is_empty());
    lineage.apply_handoff(&plan, &mut absorbed);
    assert_eq!(lineage.parts.len(), 2);
    assert_eq!(lineage.parts[0].part_gen, 20);
    assert_eq!(lineage.parts[1].part_gen, 12);

    // CompactionBridge: replacement gen 20 must be skipped by queries still reading summary naming gen 10/11.
    let mut bridge = CompactionBridge::default();
    let slot = bridge.begin(1, vec![10, 11], vec![20]);
    bridge.finish(slot, true);
    let named: BTreeSet<u64> = [10, 11, 12].into_iter().collect();
    assert!(bridge.fence_needed(&named));
    let pin = bridge.pin_for_summary(&named);
    assert!(pin.is_replacement(20));
    assert!(!pin.is_replacement(21));

    // Verify ScopeOverlay skips added rows from bridged replacement part 20.
    let shape = common::make_test_shape(1, 0, 0);
    let probe = PairProbe::from_pairs(vec![PairRow {
        member: 1,
        scope_key: 1,
    }]);
    let mut overlay = ScopeOverlay::from_cubes(
        shape,
        BTreeMap::new(),
        None,
        ScopeAbsorbed::default(),
        pin,
        ScopeMemberLookup::new(probe),
    );
    overlay.push_added_row(LiveAddedRow {
        part_gen: 20, // bridged replacement -> MUST BE SKIPPED!
        member: 1,
        time: Some(USECS_PER_DAY),
        meas: vec![Some(Ok(500))],
        dims: vec![],
        dsets: vec![],
    });
    overlay.push_added_row(LiveAddedRow {
        part_gen: 21, // genuinely new part -> MUST BE INCLUDED!
        member: 1,
        time: Some(USECS_PER_DAY),
        meas: vec![Some(Ok(42))],
        dims: vec![],
        dsets: vec![],
    });
    let res = overlay
        .query_key(OverlayQuery {
            scope_key: 1,
            need: SiftScopeNeedMask::ALL,
            need_exact_minmax: true,
        })
        .unwrap();
    assert_eq!(res.cube.unwrap().leaf[0].sum, 42);

    // Once summary moves to [20, 12], bridge entry can be pruned.
    let active_after: BTreeSet<u64> = [20, 12].into_iter().collect();
    assert_eq!(bridge.prune(&active_after), 1);
    assert!(!bridge.fence_needed(&active_after));
}

#[test]
fn router_spool_twohop_lz4file_builder_and_sibling_preagg() {
    let host = common::TestCompHost;

    // 1. ScopeRouter: <= 60% selectivity builds router; > 60% returns None.
    let rparts = vec![
        ScopeRoutePart {
            part_gen: 1,
            base: 0,
            phys_first: 0,
            ngranules: 5,
            wanted: false,
        },
        ScopeRoutePart {
            part_gen: 2,
            base: 5,
            phys_first: 0,
            ngranules: 5,
            wanted: false,
        },
    ];
    let wanted_hi: BTreeSet<u32> = (0..7).collect(); // 70% > 60%
    assert!(ScopeRouter::build(rparts.clone(), 10, wanted_hi).is_none());
    let router = ScopeRouter::build(rparts, 10, [1, 2, 4].into_iter().collect()).unwrap();
    assert!(router.wants_part(1));
    assert!(!router.wants_part(2));
    assert!(router.wants_part(99)); // post-watermark unmentioned part is ALWAYS wanted
    assert_eq!(router.filter_spans(1, &[(0, 5)]), vec![(1, 3), (4, 5)]);

    // 2. PairSpool external merge sort + TwoHopResolver.
    let mut spool = PairSpool::new(8, None, None);
    for i in (0..40i64).rev() {
        spool.put(i % 10, i % 5).unwrap();
    }
    assert!(spool.is_spilled());
    let deduped = spool.finish(false).unwrap();
    assert!(deduped.windows(2).all(|w| w[0] < w[1]));

    let probe = TwoHopResolver::resolve(
        &[PairRow {
            member: 10,
            scope_key: 1,
        }],
        &[(500, 2), (500, 3)],
        &[(500, 10), (500, 20)],
        8,
    )
    .unwrap();
    assert_eq!(probe.keys_for_member(10), vec![1, 2, 3]);
    assert_eq!(probe.keys_for_member(20), vec![2, 3]);

    // 3. Lz4SpillWriter / Lz4SpillReader (`SLZ4`).
    let payload: Vec<u8> = (0..150_000usize).map(|i| ((i / 16) & 0xFF) as u8).collect();
    let mut lw = Lz4SpillWriter::new(Box::new(MemSpillFile::new(None)));
    lw.write(&payload, Some(&host)).unwrap();
    let (file, disk_len, raw_len) = lw.finish(Some(&host)).unwrap();
    assert_eq!(raw_len as usize, payload.len());
    assert!(
        disk_len < raw_len,
        "LZ4 spill file should compress repetitive blocks"
    );
    let lr = Lz4SpillReader::open(file, disk_len).unwrap();
    assert_eq!(lr.read_all(Some(&host)).unwrap(), payload);

    // 4. ScopeBuilder fresh + fused parallel worker merge + incremental delta journal refresh.
    let shape = common::make_test_shape(2, 0, 0);
    let builder = ScopeBuilder::new(ScopeRefreshPolicy::default());
    let w0 = FusedWorkerOutput {
        worker_id: 0,
        keys: (0..20i64)
            .map(|k| common::make_key_summary(shape, k, &[(USECS_PER_DAY, 10, 20)]))
            .collect(),
    };
    let w1 = FusedWorkerOutput {
        worker_id: 1,
        keys: (0..20i64)
            .map(|k| common::make_key_summary(shape, k, &[(2 * USECS_PER_DAY, 5, 15)]))
            .collect(),
    };
    let merged = builder
        .merge_worker_outputs(shape, &[w0, w1], 256, Some(&host))
        .unwrap();
    assert_eq!(merged.len(), 20);
    assert_eq!(merged[0].all_cube.row_count, 2);
    assert_eq!(merged[0].all_cube.leaf[0].sum, 15);
    assert_eq!(merged[0].all_cube.leaf[1].sum, 35);

    let build_in = ScopeBuildInput {
        shape,
        keys: merged,
        parts: vec![PartMapEntry {
            part_gen: 1,
            granule_base: 0,
            ngranules: 4,
        }],
        absorbed: ScopeAbsorbed::default(),
        list_cube: None,
        entity_month: None,
        meta_epoch: 1,
        stamps: [SiftScopeStampImage::default(); 3],
        schema_hash: 0xDEAD_BEEF,
        summary_gen: 10,
        layout: PlanSynopsisLayout::default(),
    };
    let fresh = builder.build_fresh(&build_in, Some(&host)).unwrap();
    assert_eq!(fresh.mode, BuildRefreshMode::FullRebuild);
    fresh.chunk_tree.verify(Some(&host)).unwrap();

    // Update 1 key out of 20 (5% <= 15%) -> incremental refresh chooses DeltaJournal!
    let mut updated = BTreeMap::new();
    updated.insert(
        0,
        Some(common::make_key_summary(shape, 0, &[(USECS_PER_DAY, 999, 888)]).all_cube),
    );
    let refreshed = builder
        .refresh_incremental(&fresh.chunk_tree, 5, &build_in, &updated, None, Some(&host))
        .unwrap();
    assert_eq!(refreshed.mode, BuildRefreshMode::DeltaJournal);
    assert!(refreshed.delta_journal_bytes.is_some());

    // 5. SiblingPreaggBridge translation from PAG2 PreaggMeasure to SiftScopeLeafAgg.
    let mut pm = PreaggMeasure::default_for_kind(MeasKind::Int64);
    pm.count_nonnull = 5;
    pm.set_int_parts(150, 0, 10, 50);
    let leaves =
        SiblingPreaggBridge::measures_to_leaves(&[pm], 7, &[Some(0), None], &shape, 0).unwrap();
    assert_eq!(leaves[0].sum, 150);
    assert_eq!(leaves[0].min, 10);
    assert_eq!(leaves[0].max, 50);
    assert_eq!(leaves[0].nnull, 2);
    assert_eq!(leaves[1].nnull, 7);
}

#[test]
fn spsy_plan_synopsis_maintenance_block0_apply_and_corruption() {
    let mut keys = Vec::new();
    for k in 0..100i64 {
        keys.push(PlanSynopsisKeyStats {
            scope_key: k * 3,
            row_count: (k as u64 + 1) * 10,
            granule_count: 2,
            member_count: 4,
            has_time: true,
            time_min: USECS_PER_DAY,
            time_max: 10 * USECS_PER_DAY,
        });
    }
    let input = PlanSynopsisInput {
        derived_link_gen: 77,
        derived_link_blk: 4,
        nderived_links: 3,
        link_hdr: SiftDerivedLinkHeader::default(),
        summary_gen: 90,
        covered_base_rows: 50_500,
        schema_hash: 0x1234_5678,
        total_granules: 200,
        njournals: 1,
        stamps: [SiftScopeStampImage::default(); 3],
        layout: PlanSynopsisLayout {
            has_entity_month: true,
            has_em_day_masks: true,
            has_dsets: true,
            topk: 32,
            time_leaf: 1,
            dim_leaves: vec![(2, 0), (3, 1)],
            ..PlanSynopsisLayout::default()
        },
        keys,
    };
    let syn = build_plan_synopsis(&input);
    assert_eq!(syn.hdr.total_keys, 100);
    assert_eq!(syn.hdr.ntop_keys, 64);
    assert_eq!(syn.hdr.key_min, 0);
    assert_eq!(syn.hdr.key_max, 297);
    assert!(syn.hdr.p90_key_rows >= syn.hdr.median_key_rows);
    // Heaviest key (297, 1000 rows) must be in top_keys; lightest key (0) is outside top-64 but in Bloom!
    assert_eq!(syn.find_key(297).unwrap().row_count, 1000);
    assert!(syn.find_key(0).is_none());
    assert!(syn.may_have_key(0));
    assert!(!syn.may_have_key(999_999));

    // Apply SPSY to a real Block 0 metapage and read it back.
    let meta_base_size = 432usize;
    let mut page = [0u8; BLCKSZ];
    {
        let mut pw = PageWriter::init(&mut page, SiftPageType::Meta, 1, 0);
        let common = SiftMetaCommon {
            magic: SIFT_MAGIC,
            format_major: SIFT_FORMAT2_MAJOR,
            format_minor: SIFT_F2_FMT_2_5,
            am_kind: 7,
            struct_size: meta_base_size as u16,
            crc32c: 0,
            compat_flags: 0,
            ro_compat_flags: 0,
        };
        let mut cm_bytes = [0u8; 32];
        common.encode(&mut cm_bytes).unwrap();
        pw.write_payload_at(0, &cm_bytes).unwrap();
        pw.seal_meta(meta_base_size).unwrap();
    }

    apply_synopsis_to_block0(&mut page, meta_base_size, Some(&syn)).unwrap();
    let decoded = read_synopsis_from_block0(&page, meta_base_size, 77, 4, 3)
        .unwrap()
        .expect("SPSY must be present on Block 0");
    assert_eq!(decoded.hdr.summary_gen, 90);
    assert_eq!(decoded.top_keys.len(), 64);

    // Mismatched derived link anchor must be rejected!
    assert!(read_synopsis_from_block0(&page, meta_base_size, 78, 4, 3).is_err());

    // Flip a byte inside SPSY tail -> must fail CRC32C check!
    let mut corrupt_page = page;
    corrupt_page[24 + meta_base_size + 40] ^= 0xFF;
    assert!(read_synopsis_from_block0(&corrupt_page, meta_base_size, 77, 4, 3).is_err());

    // Stripping synopsis clears bit 61 and returns None.
    apply_synopsis_to_block0(&mut page, meta_base_size, None).unwrap();
    let after_strip = read_synopsis_from_block0(&page, meta_base_size, 77, 4, 3).unwrap();
    assert!(after_strip.is_none());
    let cm_after = SiftMetaCommon::decode(&page[24..56]).unwrap();
    assert_eq!(cm_after.compat_flags & SIFT_F25_SCOPE_SYNOPSIS, 0);
}
