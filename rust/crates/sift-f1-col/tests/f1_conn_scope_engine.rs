#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;

use sift_col_api::{
    ColDef, ColIndexStats, ColJournalOps, ColLeafStats, ColOp, ColPred, ColRow, ColSchema,
    ColStore, ColType, ColValue, ConnStamp, ConnTags, ConnWhy, JournalSnapshot,
};
use sift_f1_col::build::{F1BuildConfig, ambuild, ambuildempty};
use sift_f1_col::conn::{F1JournalOps, conn_fill_found, is_conn_segment_stale};
use sift_f1_col::engine::{CardStatsView, TidBridge, TidHit, UnnestPlan, execute_unnest};
use sift_f1_col::keycols::{
    ColStatsInput, format_choices_summary, plan_auto_choices, redecide_key_column,
};
use sift_f1_col::order::{ExternalRowSorter, SortKeySpec};
use sift_f1_col::scan::{F1ColSource, ScanSnapshot};
use sift_f1_col::scope::{
    ScopePaidTracker, ScopeStamps, scope_floor_get, scope_floor_lower, scope_floor_raise,
};
use sift_f1_store::store::read_meta;
use sift_f1_store::tomb::{
    SIFT_TOMB_HOT, SiftTomb, SiftTombChan, SiftTombKeys, SiftTombKind, TombLog,
};
use sift_f1_store::wire::{SiftPageType, SiftSegEntry, SiftSegKind, sift_key_make};
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};

fn alloc_block_on_shadow(disk: &ShadowDisk) -> BlockNo {
    let ext = disk.alloc_extent(1).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(2), 0);
    blk
}

#[test]
fn conn_journal_ops_stamps_tags_and_staleness() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let ext01 = disk.alloc_extent(2).unwrap();
    let schema = ColSchema::create(vec![ColDef::scalar(
        0,
        1,
        ColStore::Int,
        ColType::Int8,
        "id",
    )])
    .unwrap();
    let proof = ambuildempty(&disk, rel, &schema).unwrap();
    disk.promote_to_live(ext01, &proof, BlockOwnerKind::Meta, 0);

    let hdr_blk = alloc_block_on_shadow(&disk);
    let data_blk = alloc_block_on_shadow(&disk);
    let tlog = TombLog::create(
        &disk,
        rel,
        1,
        hdr_blk,
        data_blk,
        SiftTombChan::default(),
        SiftTombKeys::default(),
    )
    .unwrap();

    let mut jops = F1JournalOps::new(tlog, 100);
    jops.enable_journal(&disk, rel, 9001, 1).unwrap();

    let snap_r = JournalSnapshot {
        xmin: 50,
        xmax: 60,
        mvcc: true,
        serializable: false,
        ..JournalSnapshot::default()
    };
    let (stamp, cgen) = jops.take_stamp(snap_r).unwrap();
    assert_eq!(cgen.lineage, 9001);
    assert_eq!(stamp.xmin, 50);

    // Record key events: key 10 kept-only update, key 20 deleted (moved), key 30 added with scope tag.
    let tag30 = ConnTags::tag_of(30);
    let _ = jops
        .record_key_event(&disk, rel, 10, 55, 1, false, true, 0, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    let _ = jops
        .record_key_event(&disk, rel, 20, 56, 1, false, false, 0, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    let _ = jops
        .record_key_event(&disk, rel, 30, 57, 1, true, false, tag30, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();

    let snap_s = JournalSnapshot {
        xmin: 60,
        xmax: 70,
        mvcc: true,
        serializable: false,
        ..JournalSnapshot::default()
    };
    let all = jops.changed(stamp, snap_s, 100, true, None).unwrap();
    assert_eq!(all.keys, vec![10, 20, 30]);
    assert!(all.kept[0]);
    assert!(!all.kept[1]);
    assert!(all.added[2]);

    // moved() omits kept-only key 10!
    let moved = jops.moved(stamp, snap_s, 100).unwrap();
    assert_eq!(moved.keys, vec![20]);
    assert_eq!(moved.nkept, 1);

    // Tag filtering keeps untagged + tag30.
    let mut tags = ConnTags::new(1);
    tags.add_key(30);
    let tagged = jops
        .changed(stamp, snap_s, 100, true, Some(&mut tags))
        .unwrap();
    assert!(tagged.has(30));
    assert!(tags.saw_untagged);

    // Snapshot older than stamp.xmin -> ConnWhy::Older.
    let snap_old = JournalSnapshot {
        xmin: 40,
        xmax: 50,
        mvcc: true,
        serializable: false,
        ..JournalSnapshot::default()
    };
    assert_eq!(jops.vouches(stamp, snap_old), ConnWhy::Older);

    // Staleness check & found-flag fill.
    assert!(is_conn_segment_stale(&jops, stamp, snap_s, 10, 5));
    let parents: HashSet<i64> = [10, 20].into_iter().collect();
    let (found, clean) = conn_fill_found(&[Some(10), None, Some(99)], &parents);
    assert_eq!(found, vec![true, false, false]);
    assert!(!clean);
}

#[test]
fn scope_floor_advancement_and_paid_accounting_on_shadow_disk() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let schema = ColSchema::create(vec![ColDef::scalar(
        0,
        1,
        ColStore::Int,
        ColType::Int8,
        "id",
    )])
    .unwrap();
    let ext01 = disk.alloc_extent(2).unwrap();
    let proof = ambuildempty(&disk, rel, &schema).unwrap();
    disk.promote_to_live(ext01, &proof, BlockOwnerKind::Meta, 0);

    let mut meta = read_meta(&disk, rel).unwrap();
    let mut s_init = ScopeStamps {
        nscopes: 1,
        njournals: [1, 0, 0, 0],
        ..ScopeStamps::default()
    };
    s_init.stamps[0][0] = ConnStamp {
        lineage: 42,
        xmin: 100,
        reserved: 0,
    };

    // No entity segments yet -> lower sets floor to s_init.
    assert!(scope_floor_lower(&mut meta, &[], &s_init));
    assert_eq!(scope_floor_get(&meta, 0)[0].xmin, 100);

    // Promotion with older stamp (xmin=80) lowers floor.
    let ent_seg = SiftSegEntry {
        generation: 10,
        kind: SiftSegKind::Immutable as u8,
        ..SiftSegEntry::default()
    };
    let mut s_older = s_init.clone();
    s_older.stamps[0][0].xmin = 80;
    assert!(scope_floor_lower(&mut meta, &[ent_seg], &s_older));
    assert_eq!(scope_floor_get(&meta, 0)[0].xmin, 80);

    // Concurrent promotion arrives (gen 11 not in read_entity_gens) -> raise refuses!
    let ent_seg2 = SiftSegEntry {
        generation: 11,
        kind: SiftSegKind::Immutable as u8,
        ..SiftSegEntry::default()
    };
    let mut s_new = s_init;
    s_new.stamps[0][0].xmin = 150;
    assert!(!scope_floor_raise(
        &mut meta,
        &[ent_seg, ent_seg2],
        &s_new,
        &[10]
    ));
    assert_eq!(scope_floor_get(&meta, 0)[0].xmin, 80);

    // Refill covering both entity segments raises floor cleanly.
    assert!(scope_floor_raise(
        &mut meta,
        &[ent_seg, ent_seg2],
        &s_new,
        &[10, 11]
    ));
    assert_eq!(scope_floor_get(&meta, 0)[0].xmin, 150);

    // Read-cost accounting flush into Block 0 metapage.
    let mut tracker = ScopePaidTracker::default();
    tracker.record_paid(0, 600);
    assert!(tracker.flush(&disk, rel, 1000).unwrap());
    let persisted = read_meta(&disk, rel).unwrap();
    assert_eq!(
        persisted.scope_paid[0], 500,
        "capped at half of rewrite cost"
    );
    assert!(ScopePaidTracker::rewrite_due(&persisted, 0, 1000));
}

#[test]
fn shredded_unnest_hybrid_tidbridge_card_stats_and_keycols() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();

    // Schema with scalar id + Group items[] + children sku (Str), qty (Int).
    let id_col = ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "id");
    let grp = ColDef::group(1, 2, "items[]", "doc");
    let mut sku = ColDef::scalar(2, 2, ColStore::Str, ColType::Text, "doc");
    sku.parent = 1;
    sku.path = "items[].sku".to_owned();
    let mut qty = ColDef::scalar(3, 2, ColStore::Int, ColType::Int8, "doc");
    qty.parent = 1;
    qty.path = "items[].qty".to_owned();
    let schema = ColSchema::create(vec![id_col, grp, sku, qty]).unwrap();

    let mut r1 = ColRow::new(
        sift_key_make(0, 1),
        vec![
            ColValue::int(1),
            ColValue::int(2),
            ColValue::null(),
            ColValue::null(),
        ],
    );
    r1.elems[2] = vec![ColValue::bytes(b"A"), ColValue::bytes(b"B")];
    r1.elems[3] = vec![ColValue::int(5), ColValue::int(15)];

    let mut r2 = ColRow::new(
        sift_key_make(0, 2),
        vec![
            ColValue::int(2),
            ColValue::int(0),
            ColValue::null(),
            ColValue::null(),
        ],
    );
    r2.elems[2] = Vec::new();
    r2.elems[3] = Vec::new();

    let ext01 = disk.alloc_extent(2).unwrap();
    let (init_proof, _) = ambuild(
        &disk,
        rel,
        &schema,
        vec![r1, r2],
        &F1BuildConfig::default(),
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();
    disk.promote_to_live(ext01, &init_proof, BlockOwnerKind::Meta, 0);

    let mut src =
        F1ColSource::open(&disk, rel, schema, 0, ScanSnapshot::default(), None, None).unwrap();

    // Unnest with element filter qty >= 10 + LEFT JOIN so r2 emits a NULL element row.
    let plan = UnnestPlan {
        group_leaf: 1,
        elem_leaves: vec![2, 3],
        parent_preds: Vec::new(),
        elem_preds: vec![ColPred::new(3, ColOp::Ge, vec![ColValue::int(10)])],
        left_join: true,
    };
    let uout = execute_unnest(&mut src, &plan, |_| Vec::new()).unwrap();
    assert_eq!(uout.pairs.len(), 2);
    assert_eq!(uout.pairs[0].parent_tid, sift_key_make(0, 1));
    assert_eq!(uout.pairs[0].elem_vals[0], ColValue::bytes(b"B"));
    assert_eq!(uout.pairs[0].elem_vals[1], ColValue::int(15));
    assert_eq!(uout.pairs[1].parent_tid, sift_key_make(0, 2));
    assert_eq!(uout.pairs[1].elem_idx, None);

    // BM25 TidBridge hybrid narrowing with HOT chain resolution via TombLog.
    let root_tid = sift_key_make(1, 1);
    let hot_tid = sift_key_make(1, 2);
    let thdr = alloc_block_on_shadow(&disk);
    let tdat = alloc_block_on_shadow(&disk);
    let mut hot_log = TombLog::create(
        &disk,
        rel,
        99,
        thdr,
        tdat,
        SiftTombChan::default(),
        SiftTombKeys::default(),
    )
    .unwrap();
    let _ = hot_log
        .append(
            &disk,
            rel,
            &[SiftTomb {
                key: root_tid,
                xid: 10,
                cid: 0,
                succ: hot_tid,
                kind: SiftTombKind::Update as u16,
                flags: SIFT_TOMB_HOT,
                seq: 0,
            }],
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();

    let bridge = TidBridge::from_hits(&[TidHit {
        tid: root_tid,
        score: 4.25,
    }]);
    let (kept, scores) = bridge.narrow_batch(&[sift_key_make(9, 1), hot_tid], Some(&hot_log));
    assert_eq!(kept, vec![1]);
    assert_eq!(scores, vec![4.25]);

    // Cardinality stats view & keycols auto-selection advisor.
    let flat_schema = ColSchema::create(vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "tenant_id"),
        ColDef::scalar(1, 2, ColStore::Int, ColType::Timestamp, "created_at"),
        ColDef::scalar(2, 3, ColStore::Int, ColType::Int8, "amount"),
        ColDef::scalar(3, 4, ColStore::Int, ColType::Int8, "order_id"),
    ])
    .unwrap();
    let stats_in = vec![
        ColStatsInput {
            leaf: 0,
            ndistinct: 50.0,
            correlation: 0.2,
            is_fk: true,
            nrows: 100_000.0,
            ..ColStatsInput::default()
        },
        ColStatsInput {
            leaf: 1,
            ndistinct: 90_000.0,
            correlation: 0.9,
            nrows: 100_000.0,
            ..ColStatsInput::default()
        },
        ColStatsInput {
            leaf: 2,
            ndistinct: 500.0,
            correlation: 0.1,
            nrows: 100_000.0,
            ..ColStatsInput::default()
        },
        ColStatsInput {
            leaf: 3,
            ndistinct: 100_000.0,
            is_unique: true,
            nrows: 100_000.0,
            ..ColStatsInput::default()
        },
    ];
    let auto = plan_auto_choices(&flat_schema, &stats_in);
    assert_eq!(auto.key_cut_leaf, Some(0));
    assert!(auto.key_columns.contains(&0) && auto.key_columns.contains(&3));
    assert!(auto.gorder_columns.contains(&1));
    assert_eq!(auto.gorder_group_col, Some(0));
    assert!(auto.point_tid_columns.contains(&3));
    assert!(!format_choices_summary(&flat_schema, &auto).is_empty());
    assert!(redecide_key_column(60, 20, true));
    assert!(!redecide_key_column(40, 20, true));
    assert!(redecide_key_column(0, 30, false));

    let card = CardStatsView::from_f1_stats(
        &flat_schema,
        &ColIndexStats {
            nrows: 100_000,
            bytes: 1_600_000,
            ..ColIndexStats::default()
        },
        &[
            ColLeafStats {
                nvals: 100_000.0,
                min: 1,
                max: 50,
                span: 250.0,
                nzone: 25.0,
                has_range: true,
                ..ColLeafStats::default()
            },
            ColLeafStats::default(),
            ColLeafStats::default(),
            ColLeafStats::default(),
        ],
    );
    assert_eq!(card.cols.len(), 4);
    assert!(card.cols[0].zone_overlap_ratio < 0.3);

    // ExternalRowSorter spill + k-way merge verification.
    let mut sorter = ExternalRowSorter::new(flat_schema, vec![SortKeySpec::asc(0)], 16);
    for i in (0..40i64).rev() {
        sorter.push(ColRow::new(
            sift_key_make(0, (i + 1) as u16),
            vec![
                ColValue::int(i % 7),
                ColValue::int(i),
                ColValue::int(i * 10),
                ColValue::int(i),
            ],
        ));
    }
    assert!(sorter.spill_count() >= 2);
    let sorted = sorter.finish();
    assert_eq!(sorted.len(), 40);
    for w in sorted.windows(2) {
        assert!(w[0].vals[0].as_i64() <= w[1].vals[0].as_i64());
    }
}
