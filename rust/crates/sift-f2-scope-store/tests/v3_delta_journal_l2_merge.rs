//! End-to-end `ChunkTree` + `SDJ1` `DeltaJournal` + `ScopeBuilder::refresh_v3_with_overlay`
//! + `ScopeOverlay::from_chunk_tree_v3_dj` regression tests for Commit `fcd204eec3`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;

use sift_f2_cube::assemble::{
    EmitScopeOptions, EmitScopeV3Sections, ScopeKeyV3Meta, ScopeObject, emit_scope_object_v3,
};
use sift_f2_cube::builder::BuiltKeySummary;
use sift_f2_cube::dayblock::SiftScopeDayTable;
use sift_f2_cube::native_v3::{
    DeltaJournalEmitOptions, DirtyKeyUpdate, KEY_PART_ENTRY_SIZE, KEY_PART_ROUTE_HDR_SIZE,
};
use sift_f2_cube::shape::{
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, ScopeRowInput, SiftScopeCubeAcc,
    SiftScopeNeedMask, SiftScopeShape, USECS_PER_DAY,
};
use sift_f2_scope_store::{
    BridgePin, BuildRefreshMode, ChunkTree, ChunkTreePackOptions, DeltaJournal, OverlayQuery,
    PairProbe, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, ScopeAbsorbed, ScopeBuilder, ScopeMemberLookup,
    ScopeOverlay, ScopeRefreshPolicy,
};

fn build_cube(shape: SiftScopeShape, day0: i64, nrows: usize, bias: i64) -> SiftScopeCubeAcc {
    let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
    for g in 1..=nrows {
        let gi = g as i64;
        let ts = (day0 + (gi % 25)) * USECS_PER_DAY;
        let meas = [Some(Ok(bias + (gi % 9))), Some(Ok(bias * 2 + (gi % 5)))];
        let dims = [gi % 4];
        let row = ScopeRowInput {
            time: Some(ts),
            meas: &meas,
            dims: &dims,
            dsets: &[],
        };
        acc.add_row(&row, None);
    }
    acc
}

fn summary(scope_key: i64, all_cube: SiftScopeCubeAcc) -> BuiltKeySummary {
    BuiltKeySummary {
        scope_key,
        all_cube,
        months: BTreeMap::new(),
        days: SiftScopeDayTable::default(),
        l1_nodes: Vec::new(),
        topk_ring_bytes: Vec::new(),
        topk_count: 0,
        l2_from_l1: false,
    }
}

#[test]
fn scope_builder_v3_delta_journal_l0_inheritance_compaction_and_recompact_parity() {
    let host = common::TestCompHost;
    let shape = common::make_test_shape(2, 1, 0);

    // Initial base tree: 100 single-part keys in P1 plus a base L0 slice section.
    let mut truth: BTreeMap<i64, SiftScopeCubeAcc> = BTreeMap::new();
    let mut init_keys = Vec::with_capacity(100);
    let mut init_meta = Vec::with_capacity(100);
    for k in 1..=100i64 {
        let c = build_cube(shape, 10, 40, 1 + (k % 7));
        truth.insert(k, c.clone());
        init_keys.push(summary(k, c));
        init_meta.push(ScopeKeyV3Meta {
            l2_flags: 0,
            single_part_id: 1,
        });
    }
    // Valid 3-entry `SEC_SCOPE_L0_SLICE` section (3 * 32-byte slice entries + 16-byte footer).
    let mut base_l0 = vec![0u8; 3 * 32];
    for (i, chunk) in base_l0.chunks_exact_mut(32).enumerate() {
        chunk[0..8].copy_from_slice(&((i as u64 + 1) * 100).to_le_bytes());
    }
    base_l0.extend_from_slice(&3u32.to_le_bytes());
    base_l0.extend_from_slice(&0u32.to_le_bytes());
    base_l0.extend_from_slice(&0u64.to_le_bytes());
    let base_raw = emit_scope_object_v3(
        &init_keys,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        Some(&EmitScopeV3Sections {
            key_meta: &init_meta,
            key_part_route: None,
            part_cubes: None,
            meta_flags: SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3,
            l0_bytes: Some(&base_l0),
            nl0_slices: 3,
        }),
        None,
    )
    .unwrap();
    let base_tree = ChunkTree::pack(
        &base_raw,
        &ChunkTreePackOptions {
            version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
            target_chunks: 4,
            ..ChunkTreePackOptions::default()
        },
        None,
        Some(&host),
    )
    .unwrap();

    let builder = ScopeBuilder::new(ScopeRefreshPolicy::default());

    // Batch 2: key 50 promoted to multi-part inside SDJ1 delta journal.
    let b2_p2 = build_cube(shape, 50, 100, 10);
    truth.get_mut(&50).unwrap().merge_from(&b2_p2).unwrap();
    let r2 = builder
        .refresh_v3_with_overlay(
            &base_tree,
            4,
            None,
            &[DirtyKeyUpdate {
                scope_key: 50,
                rebuilt_parts: vec![2],
                fresh_part_cubes: BTreeMap::from([(2, b2_p2)]),
            }],
            shape,
            DeltaJournalEmitOptions::default(),
            Some(&host),
        )
        .unwrap();
    assert_eq!(r2.mode, BuildRefreshMode::DeltaJournal);
    let dj2 = r2.delta_journal_bytes.as_deref().unwrap();

    // Verify `DeltaJournal::open_v3_overlay` inherits base L0 slices onto the overlay!
    let base_obj = ScopeObject::open(base_tree.read_all(None, Some(&host)).unwrap(), None).unwrap();
    let (_hdr, ov2) = DeltaJournal::open_v3_overlay(dj2, &base_obj, Some(&host)).unwrap();
    assert_eq!(ov2.nl0_slices, 3);
    assert_eq!(ov2.l0_bytes, base_l0);
    assert_eq!(ov2.v3_info().part_local_keys, 1);

    // Batch 3: key 60 promoted in second SDJ1 delta journal; key 50 preserved.
    let b3_p2 = build_cube(shape, 60, 100, 20);
    truth.get_mut(&60).unwrap().merge_from(&b3_p2).unwrap();
    let r3 = builder
        .refresh_v3_with_overlay(
            &r2.chunk_tree,
            4,
            Some(dj2),
            &[DirtyKeyUpdate {
                scope_key: 60,
                rebuilt_parts: vec![2],
                fresh_part_cubes: BTreeMap::from([(2, b3_p2)]),
            }],
            shape,
            DeltaJournalEmitOptions::default(),
            Some(&host),
        )
        .unwrap();
    assert_eq!(r3.mode, BuildRefreshMode::DeltaJournal);
    let dj3 = r3.delta_journal_bytes.as_deref().unwrap();
    assert_eq!(r3.v3_info.part_local_keys, 2);

    // Live query via `ScopeOverlay::from_chunk_tree_v3_dj` sees both key 50 and key 60!
    let live3 = ScopeOverlay::from_chunk_tree_v3_dj(
        &r3.chunk_tree,
        shape,
        Some(dj3),
        ScopeAbsorbed::default(),
        BridgePin::default(),
        ScopeMemberLookup::new(PairProbe::default()),
        None,
        Some(&host),
    )
    .unwrap();
    for sk in [50i64, 60] {
        let q = live3
            .query_key(OverlayQuery {
                scope_key: sk,
                need: SiftScopeNeedMask::ALL,
                need_exact_minmax: false,
            })
            .unwrap();
        let got = q.cube.unwrap();
        assert_eq!(got.row_count, truth[&sk].row_count);
        assert_eq!(got.leaf[0].sum, truth[&sk].leaf[0].sum);
    }

    // Batch 4: 30% dirty keys (1..=30 in P3) -> compacts into SCT2 preserving key 50 & 60 v3 cubes!
    let mut b4_upds = Vec::with_capacity(30);
    for k in 1..=30i64 {
        let p3 = build_cube(shape, 90, 60, 30 + k);
        truth.get_mut(&k).unwrap().merge_from(&p3).unwrap();
        b4_upds.push(DirtyKeyUpdate {
            scope_key: k,
            rebuilt_parts: vec![3],
            fresh_part_cubes: BTreeMap::from([(3, p3)]),
        });
    }
    let r4 = builder
        .refresh_v3_with_overlay(
            &r3.chunk_tree,
            4,
            Some(dj3),
            &b4_upds,
            shape,
            DeltaJournalEmitOptions::default(),
            Some(&host),
        )
        .unwrap();
    assert_eq!(r4.mode, BuildRefreshMode::IncrementalChunkTree);
    assert!(r4.delta_journal_bytes.is_none());
    assert_eq!(r4.v3_info.part_local_keys, 32);
    assert_eq!(
        r4.v3_info.key_route_bytes,
        KEY_PART_ROUTE_HDR_SIZE + 32 * 2 * KEY_PART_ENTRY_SIZE
    );

    // Batch 5: touch key 50 in P3 -> SDJ1 L2 merge over native v3 partition cubes succeeds!
    let b5_p3 = build_cube(shape, 120, 100, 40);
    truth.get_mut(&50).unwrap().merge_from(&b5_p3).unwrap();
    let r5 = builder
        .refresh_v3_with_overlay(
            &r4.chunk_tree,
            4,
            None,
            &[DirtyKeyUpdate {
                scope_key: 50,
                rebuilt_parts: vec![3],
                fresh_part_cubes: BTreeMap::from([(3, b5_p3)]),
            }],
            shape,
            DeltaJournalEmitOptions::default(),
            Some(&host),
        )
        .unwrap();
    assert_eq!(r5.mode, BuildRefreshMode::DeltaJournal);
    let dj5 = r5.delta_journal_bytes.as_deref().unwrap();

    // Batch 6: touch key 50 AGAIN while already in `dj5` -> compacts using `dj5` (zero lost rows)!
    let b6_p4 = build_cube(shape, 150, 100, 50);
    truth.get_mut(&50).unwrap().merge_from(&b6_p4).unwrap();
    let r6 = builder
        .refresh_v3_with_overlay(
            &r5.chunk_tree,
            4,
            Some(dj5),
            &[DirtyKeyUpdate {
                scope_key: 50,
                rebuilt_parts: vec![4],
                fresh_part_cubes: BTreeMap::from([(4, b6_p4)]),
            }],
            shape,
            DeltaJournalEmitOptions::default(),
            Some(&host),
        )
        .unwrap();
    assert_eq!(r6.mode, BuildRefreshMode::IncrementalChunkTree);
    assert!(r6.delta_journal_bytes.is_none());

    // Final overlay read across all 100 keys matches ground truth identically!
    let live6 = ScopeOverlay::from_chunk_tree_v3_dj(
        &r6.chunk_tree,
        shape,
        None,
        ScopeAbsorbed::default(),
        BridgePin::default(),
        ScopeMemberLookup::new(PairProbe::default()),
        None,
        Some(&host),
    )
    .unwrap();
    for (&sk, exp) in &truth {
        let got = live6
            .query_key(OverlayQuery {
                scope_key: sk,
                need: SiftScopeNeedMask::ALL,
                need_exact_minmax: false,
            })
            .unwrap()
            .cube
            .unwrap();
        assert_eq!(got.row_count, exp.row_count, "key {sk} row_count");
        assert_eq!(got.leaf[0].sum, exp.leaf[0].sum, "key {sk} sum[0]");
        assert_eq!(got.leaf[1].sum, exp.leaf[1].sum, "key {sk} sum[1]");
    }
    assert_eq!(truth[&50].row_count, 340);
}
