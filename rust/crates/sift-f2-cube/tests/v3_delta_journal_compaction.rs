//! Behavioral regression tests for Commit `fcd204eec3`:
//! Format 2.5 native v3 partition cubes across `SEC_SCOPE_DELTA_JOURNAL` writes,
//! merges, compaction, L2 merge, and re-touching an overlay key (zero lost rows),
//! mirroring `test/sql/col/f2/scope_v3_delta_journal_l2_merge.sql`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use sift_f2_cube::assemble::{
    EmitScopeOptions, EmitScopeV3Sections, ScopeKeyV3Meta, ScopeObject, emit_scope_object_v3,
};
use sift_f2_cube::builder::BuiltKeySummary;
use sift_f2_cube::dayblock::SiftScopeDayTable;
use sift_f2_cube::native_v3::{
    DeltaJournalEmitOptions, DirtyKeyUpdate, KEY_PART_ENTRY_SIZE, KEY_PART_ROUTE_HDR_SIZE,
    compact_scope_with_overlay, load_cold_part_cubes, resolve_old_key,
    try_emit_delta_journal_object,
};
use sift_f2_cube::shape::{
    SIFT_L2_PART_LOCAL, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, ScopeRowInput,
    SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape, USECS_PER_DAY,
};
use sift_f2_wire::tags::SiftSectionTag;

fn make_shape(nmeas: u16, ndims: u16, ndsets: u8) -> SiftScopeShape {
    SiftScopeShape {
        nmeas,
        ndims,
        ndsets,
        minmax: true,
        ..SiftScopeShape::default()
    }
}

fn make_part_cube(
    shape: SiftScopeShape,
    day_base: i64,
    nrows: usize,
    v1_bias: i64,
    v2_bias: i64,
) -> SiftScopeCubeAcc {
    let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
    for g in 1..=nrows {
        let gi = g as i64;
        let ts = (day_base + (gi % 28)) * USECS_PER_DAY;
        let meas = [Some(Ok(v1_bias + (gi % 10))), Some(Ok(v2_bias + (gi % 7)))];
        let dims = [gi % 4, gi % 8];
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

fn make_summary(scope_key: i64, all_cube: SiftScopeCubeAcc) -> BuiltKeySummary {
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
fn v3_delta_journal_emits_compacts_and_preserves_overlay_keys_across_six_batches() {
    let shape = make_shape(2, 2, 0);

    // Batch 1: 100 single-part keys in P1 (part_id = 1).
    let mut truth_by_key: BTreeMap<i64, SiftScopeCubeAcc> = BTreeMap::new();
    let mut init_keys = Vec::with_capacity(100);
    let mut init_meta = Vec::with_capacity(100);
    for k in 1..=100i64 {
        let c = make_part_cube(shape, 100, 50, 1 + (k % 5), 1);
        truth_by_key.insert(k, c.clone());
        init_keys.push(make_summary(k, c));
        init_meta.push(ScopeKeyV3Meta {
            l2_flags: 0,
            single_part_id: 1,
        });
    }
    let base_l0_marker = b"BASE_L0_SLICE_DATA";
    let base_v3 = EmitScopeV3Sections {
        key_meta: &init_meta,
        key_part_route: None,
        part_cubes: None,
        meta_flags: SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3,
        l0_bytes: Some(base_l0_marker),
        nl0_slices: 2,
    };
    let base_raw = emit_scope_object_v3(
        &init_keys,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        Some(&base_v3),
        None,
    )
    .unwrap();
    let base_obj = ScopeObject::open(base_raw, None).unwrap();
    assert_eq!(base_obj.nkeys, 100);
    assert_eq!(base_obj.v3_info().part_local_keys, 0);

    // Batch 2: small delta (key 50 in P2, 1% < 15%) -> SEC_SCOPE_DELTA_JOURNAL promotes
    // key 50 to SIFT_L2_PART_LOCAL and emits SEC_SCOPE_KEY_PART_ROUTE + SEC_SCOPE_PART_CUBES!
    let b2_k50_p2 = make_part_cube(shape, 131, 200, 2, 1);
    truth_by_key
        .get_mut(&50)
        .unwrap()
        .merge_from(&b2_k50_p2)
        .unwrap();
    let dj1_bytes = try_emit_delta_journal_object(
        &base_obj,
        None,
        &[DirtyKeyUpdate {
            scope_key: 50,
            rebuilt_parts: vec![2],
            fresh_part_cubes: BTreeMap::from([(2, b2_k50_p2)]),
        }],
        shape,
        DeltaJournalEmitOptions::default(),
        None,
    )
    .unwrap()
    .expect("Batch 2 small delta must emit delta journal");

    let mut dj1_obj = ScopeObject::open(dj1_bytes, None).unwrap();
    assert_ne!(dj1_obj.meta_flags & SIFT_SMETA_NATIVE_V3, 0);
    assert!(
        dj1_obj
            .section_slice(SiftSectionTag::SecScopeKeyPartRoute as u16)
            .is_some()
    );
    assert!(
        dj1_obj
            .section_slice(SiftSectionTag::SecScopePartCubes as u16)
            .is_some()
    );
    let dj1_info = dj1_obj.v3_info();
    assert_eq!(dj1_info.part_local_keys, 1);
    assert_eq!(
        dj1_info.key_route_bytes,
        KEY_PART_ROUTE_HDR_SIZE + 2 * KEY_PART_ENTRY_SIZE
    );
    // Inheriting base L0 slices onto delta_overlay works when overlay has none:
    dj1_obj.inherit_l0_from_base(&base_obj);
    assert_eq!(dj1_obj.nl0_slices, 2);
    assert_eq!(dj1_obj.l0_bytes, base_l0_marker);

    // Batch 3: second small delta (key 60 in P2) -> merges into delta journal preserving
    // key 50's native v3 partition cubes!
    let b3_k60_p2 = make_part_cube(shape, 140, 200, 3, 2);
    truth_by_key
        .get_mut(&60)
        .unwrap()
        .merge_from(&b3_k60_p2)
        .unwrap();
    let dj2_bytes = try_emit_delta_journal_object(
        &base_obj,
        Some(&dj1_obj),
        &[DirtyKeyUpdate {
            scope_key: 60,
            rebuilt_parts: vec![2],
            fresh_part_cubes: BTreeMap::from([(2, b3_k60_p2)]),
        }],
        shape,
        DeltaJournalEmitOptions::default(),
        None,
    )
    .unwrap()
    .expect("Batch 3 second small delta must emit merged delta journal");

    let dj2_obj = ScopeObject::open(dj2_bytes, None).unwrap();
    let dj2_info = dj2_obj.v3_info();
    assert_eq!(dj2_info.part_local_keys, 2);
    assert_eq!(
        dj2_info.key_route_bytes,
        KEY_PART_ROUTE_HDR_SIZE + 4 * KEY_PART_ENTRY_SIZE
    );

    // Batch 4: 30% dirty keys (1..=30 in P3) -> exceeds 15% delta-journal cap, compacts
    // delta_overlay and MUST preserve native v3 partition cubes for untouched overlay keys 50 & 60!
    let mut b4_updates = Vec::with_capacity(30);
    for k in 1..=30i64 {
        let p3 = make_part_cube(shape, 160, 130, 1 + (k % 3), 1);
        truth_by_key.get_mut(&k).unwrap().merge_from(&p3).unwrap();
        b4_updates.push(DirtyKeyUpdate {
            scope_key: k,
            rebuilt_parts: vec![3],
            fresh_part_cubes: BTreeMap::from([(3, p3)]),
        });
    }
    assert!(
        try_emit_delta_journal_object(
            &base_obj,
            Some(&dj2_obj),
            &b4_updates,
            shape,
            DeltaJournalEmitOptions::default(),
            None,
        )
        .unwrap()
        .is_none(),
        "30% dirty keys must bypass delta journal and compact"
    );

    let b4_raw = compact_scope_with_overlay(
        &base_obj,
        Some(&dj2_obj),
        &b4_updates,
        shape,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
    )
    .unwrap();
    let b4_obj = ScopeObject::open(b4_raw, None).unwrap();
    let b4_info = b4_obj.v3_info();
    // Exact check from `scope_v3_delta_journal_l2_merge.sql`:
    // 32 part_local keys (1..=30, 50, 60), 2 partitions each => 32 + 32 * 2 * 24 bytes!
    assert_eq!(b4_info.part_local_keys, 32);
    assert_eq!(
        b4_info.key_route_bytes,
        KEY_PART_ROUTE_HDR_SIZE + 32 * 2 * KEY_PART_ENTRY_SIZE
    );
    assert_eq!(
        b4_obj.v3_key_part_span(b4_obj.find_key(50).unwrap()).len(),
        2
    );
    assert_eq!(
        b4_obj.v3_key_part_span(b4_obj.find_key(60).unwrap()).len(),
        2
    );

    // Batch 5: touch key 50 in P3 -> triggers L2 merge over native v3 partition cubes!
    // Must succeed (no "damaged native v3 partition cubes") and emit key 50 into delta journal
    // spanning 3 partitions (P1, P2, P3).
    let b5_k50_p3 = make_part_cube(shape, 191, 200, 4, 2);
    truth_by_key
        .get_mut(&50)
        .unwrap()
        .merge_from(&b5_k50_p3)
        .unwrap();
    let dj5_bytes = try_emit_delta_journal_object(
        &b4_obj,
        None,
        &[DirtyKeyUpdate {
            scope_key: 50,
            rebuilt_parts: vec![3],
            fresh_part_cubes: BTreeMap::from([(3, b5_k50_p3)]),
        }],
        shape,
        DeltaJournalEmitOptions::default(),
        None,
    )
    .unwrap()
    .expect("Batch 5 L2 merge over native v3 partition cubes must succeed");
    let dj5_obj = ScopeObject::open(dj5_bytes, None).unwrap();
    assert_eq!(dj5_obj.v3_key_part_span(0).len(), 3);

    // Batch 6 (sibling silent data-loss bug!): touch key 50 AGAIN in P3 (P3 now holds both
    // Batch 5 + Batch 6 rows, or new P4 rows) while key 50 is ALREADY in `dj5_obj`!
    // `resolve_old_key` MUST return `from_overlay = true`, delta-journal emission MUST reject,
    // and compaction MUST join against `dj5_obj` so Batch 5 rows are NOT silently lost!
    let resolved_k50 = resolve_old_key(&b4_obj, Some(&dj5_obj), 50).unwrap();
    assert!(resolved_k50.from_overlay);
    let b6_k50_p4 = make_part_cube(shape, 221, 200, 5, 3);
    truth_by_key
        .get_mut(&50)
        .unwrap()
        .merge_from(&b6_k50_p4)
        .unwrap();
    let b6_updates = [DirtyKeyUpdate {
        scope_key: 50,
        rebuilt_parts: vec![4],
        fresh_part_cubes: BTreeMap::from([(4, b6_k50_p4)]),
    }];
    assert!(
        try_emit_delta_journal_object(
            &b4_obj,
            Some(&dj5_obj),
            &b6_updates,
            shape,
            DeltaJournalEmitOptions::default(),
            None,
        )
        .unwrap()
        .is_none(),
        "dirty key already in delta_overlay must force compaction"
    );

    let b6_raw = compact_scope_with_overlay(
        &b4_obj,
        Some(&dj5_obj),
        &b6_updates,
        shape,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
    )
    .unwrap();
    let b6_obj = ScopeObject::open(b6_raw, None).unwrap();
    let k50_ord = b6_obj.find_key(50).unwrap();
    // Key 50 must now route across all 4 partitions (P1, P2, P3 from overlay, P4 from B6)!
    assert_eq!(b6_obj.v3_key_part_span(k50_ord).len(), 4);

    // Exact parity check against ground truth across ALL 100 keys (especially key 50: 50+200+200+200 = 650 rows!).
    for (&sk, expected) in &truth_by_key {
        let ord = b6_obj.find_key(sk).unwrap();
        let got = b6_obj
            .read_key_cube(ord, SiftScopeNeedMask::ALL, None)
            .unwrap();
        assert_eq!(
            got.row_count, expected.row_count,
            "row_count mismatch for key {sk}"
        );
        assert_eq!(
            got.leaf[0].sum, expected.leaf[0].sum,
            "val1 sum mismatch for key {sk}"
        );
        assert_eq!(
            got.leaf[1].sum, expected.leaf[1].sum,
            "val2 sum mismatch for key {sk}"
        );
        assert_eq!(got.dims[0].groups.len(), expected.dims[0].groups.len());
    }
    assert_eq!(truth_by_key[&50].row_count, 650);
}

#[test]
fn load_cold_rejects_damaged_part_local_and_dj_rejects_new_l0_slices() {
    let shape = make_shape(2, 1, 0);

    // Construct a damaged object where key 0 has `SIFT_L2_PART_LOCAL` set WITHOUT any
    // `SEC_SCOPE_KEY_PART_ROUTE` / `SEC_SCOPE_PART_CUBES` sections (the pre-fix bug!).
    let c = make_part_cube(shape, 100, 20, 1, 1);
    let keys: Vec<BuiltKeySummary> = (1..=40i64).map(|k| make_summary(k, c.clone())).collect();
    let mut meta = vec![
        ScopeKeyV3Meta {
            l2_flags: 0,
            single_part_id: 1,
        };
        40
    ];
    meta[0].l2_flags = SIFT_L2_PART_LOCAL;
    meta[0].single_part_id = 0;

    let damaged_v3 = EmitScopeV3Sections {
        key_meta: &meta,
        key_part_route: None,
        part_cubes: None,
        meta_flags: SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3,
        l0_bytes: None,
        nl0_slices: 0,
    };
    let raw = emit_scope_object_v3(
        &keys,
        EmitScopeOptions::default(),
        None,
        None,
        Some(&damaged_v3),
        None,
    )
    .unwrap();
    let obj = ScopeObject::open(raw, None).unwrap();

    // `load_cold_part_cubes` MUST reject `SIFT_L2_PART_LOCAL` with missing route span!
    let err = load_cold_part_cubes(&obj, 0, &[2], shape, None).unwrap_err();
    assert!(
        err.to_string()
            .contains("damaged native v3 partition cubes"),
        "unexpected error: {err}"
    );

    // `try_emit_delta_journal_object` MUST reject when `new_l0_slices != 0` or `fresh_l0_slices != 0`!
    let upd = [DirtyKeyUpdate {
        scope_key: 2,
        rebuilt_parts: vec![2],
        fresh_part_cubes: BTreeMap::from([(2, c)]),
    }];
    assert!(
        try_emit_delta_journal_object(
            &obj,
            None,
            &upd,
            shape,
            DeltaJournalEmitOptions {
                new_l0_slices: 1,
                ..DeltaJournalEmitOptions::default()
            },
            None,
        )
        .unwrap()
        .is_none()
    );
    assert!(
        try_emit_delta_journal_object(
            &obj,
            None,
            &upd,
            shape,
            DeltaJournalEmitOptions {
                fresh_l0_slices: 1,
                ..DeltaJournalEmitOptions::default()
            },
            None,
        )
        .unwrap()
        .is_none()
    );
}
