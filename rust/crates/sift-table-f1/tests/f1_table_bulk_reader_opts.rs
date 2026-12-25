#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_col_api::{
    AllVisible, ColDef, ColOp, ColPred, ColSchema, ColSource, ColStore, ColType, ColValue,
};
use sift_f1_col::engine::{F1AggKind, F1AggQuery, F1SegmentPreaggCache, TidBridge, TidHit};
use sift_f1_store::wire::SiftPageType;
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};
use sift_table_f1::options::{
    F1CostCol, F1CostModel, F1OptId, F1TableOptions, check_key_order, compute_key_state,
    inspect_layouts, inspect_segments, inspect_space,
};
use sift_table_f1::{
    BulkTableFlags, F1BulkLoader, F1BulkRewrite, F1Snapshot, F1TableReader, F1TableRel,
    SiftF1ReaderOps, TxLogOracle, auto_defrag_decide, check_bulk_refusal, verify_f1_table,
};

fn alloc_block_on_shadow(disk: &ShadowDisk) -> BlockNo {
    let ext = disk.alloc_extent(1).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(1), 0);
    blk
}

fn init_table_disk() -> (ShadowDisk, RelHandle) {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let ext01 = disk.alloc_extent(2).unwrap();
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let s0 = tx.register_full(BlockNo::new(0)).unwrap();
    init_sift_page(tx.page_mut(s0), SiftPageType::Free as u16, 0, 0, 0);
    let s1 = tx.register_full(BlockNo::new(1)).unwrap();
    init_sift_page(tx.page_mut(s1), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext01, &proof, BlockOwnerKind::Meta, 0);
    (disk, rel)
}

fn analytics_schema() -> ColSchema {
    ColSchema::create(vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "tenant_id"),
        ColDef::scalar(1, 2, ColStore::Int, ColType::Int8, "amount"),
        ColDef::scalar(2, 3, ColStore::Str, ColType::Text, "status"),
    ])
    .unwrap()
}

fn arow(tenant: i64, amount: i64, status: &str) -> Vec<ColValue> {
    vec![
        ColValue::int(tenant),
        ColValue::int(amount),
        ColValue::bytes(status.as_bytes()),
    ]
}

#[test]
fn bulk_load_reader_feeding_f1_engine_and_key_order_drift_rewrite() {
    let (disk, rel) = init_table_disk();
    let schema = analytics_schema();
    let mut opts = F1TableOptions::default();
    opts.set_option("key_order", "tenant_id, amount", Some(&schema))
        .unwrap();

    // Verify bulk refusal checks.
    assert!(check_bulk_refusal(&BulkTableFlags::default()).is_none());
    assert!(
        check_bulk_refusal(&BulkTableFlags {
            has_unique_index: true,
            ..BulkTableFlags::default()
        })
        .is_some()
    );
    assert!(
        check_bulk_refusal(&BulkTableFlags {
            published_for_logical: true,
            ..BulkTableFlags::default()
        })
        .is_some()
    );
    assert!(F1BulkLoader::wanted(&opts, &BulkTableFlags::default()));

    let mut tbl = F1TableRel::new(rel, schema.clone(), opts.clone());
    let mut oracle = TxLogOracle::default();
    oracle.commit(10);
    oracle.commit(11);

    // 1. Direct-to-group bulk load: 2 frozen segments with intentionally SCATTERED tenant_ids (high drift!).
    let mut loader = F1BulkLoader::begin(&disk, &mut tbl, 10, 0, true, 4, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    let bulk_input = vec![
        // Segment 1: tenants 10..50
        arow(10, 100, "paid"),
        arow(50, 200, "paid"),
        arow(20, 50, "pending"),
        arow(30, 300, "paid"),
        // Segment 2: also spans tenants 10..50 -> 100% zone overlap!
        arow(10, 150, "paid"),
        arow(50, 250, "refunded"),
        arow(20, 75, "paid"),
        arow(30, 125, "pending"),
    ];
    let mut loaded_tids = Vec::new();
    for r in bulk_input {
        loaded_tids.push(
            loader
                .load_row(&disk, &mut tbl, r, || Ok(alloc_block_on_shadow(&disk)))
                .unwrap(),
        );
    }
    let built_segs = loader
        .finish(&disk, &mut tbl, || Ok(alloc_block_on_shadow(&disk)))
        .unwrap();
    assert_eq!(built_segs.len(), 2);

    // 2. Check key_order drift BEFORE rewrite: both segments cover [10, 50] -> units_per_key == 2.0, 100% drift!
    let ks_before = compute_key_state(&disk, rel, &schema, &opts, tbl.dir.as_ref()).unwrap();
    assert!(ks_before.known);
    assert_eq!(ks_before.units, 2);
    assert_eq!(ks_before.rows, 8);
    assert!(ks_before.has_drifted());
    assert!(ks_before.units_per_key > 1.5);
    assert!(ks_before.out_of_order_pct >= 50.0);

    // 3. Feed `F1TableReader` into `sift-f1-col::engine` (`F1UnitSinkChain`) on clean frozen segments!
    let mut cache = F1SegmentPreaggCache::default();
    for b in &built_segs {
        cache.exact_segments.insert(b.entry.generation);
        for (col, dim) in &b.ktabs {
            cache.ktabs.insert((b.entry.generation, *col), dim.clone());
        }
    }

    let snap = F1Snapshot::mvcc(1, 100, None, 0);
    let mut reader = F1TableReader::open(&disk, &mut tbl, snap.clone()).unwrap();

    // 3a. DictCountSink: COUNT(*) WHERE status = 'paid' -> 5 rows!
    let q_dict = F1AggQuery {
        group_col: None,
        agg: F1AggKind::CountStar,
        preds: vec![ColPred::eq_bytes(2, b"paid")],
    };
    let r_dict = reader.execute_engine_agg(&q_dict, &cache, &oracle).unwrap();
    assert_eq!(r_dict.groups.get(&None).unwrap().count, 5);
    assert_eq!(r_dict.stats.dict_count_hits, 2);
    assert_eq!(r_dict.stats.fallback_units, 0);

    // 3b. RangeCountSink: SUM(amount) WHERE tenant_id >= 10 -> 1250!
    let q_range = F1AggQuery {
        group_col: None,
        agg: F1AggKind::SumInt(1),
        preds: vec![ColPred::new(0, ColOp::Ge, vec![ColValue::int(10)])],
    };
    let r_range = reader
        .execute_engine_agg(&q_range, &cache, &oracle)
        .unwrap();
    assert_eq!(r_range.groups.get(&None).unwrap().sum_i, 1250);
    assert_eq!(r_range.stats.range_count_hits, 2);

    // 3c. KtabSink: GROUP BY tenant_id, SUM(amount).
    let q_grp = F1AggQuery {
        group_col: Some(0),
        agg: F1AggKind::SumInt(1),
        preds: Vec::new(),
    };
    let r_ktab = reader.execute_engine_agg(&q_grp, &cache, &oracle).unwrap();
    assert_eq!(r_ktab.groups.get(&Some(10)).unwrap().sum_i, 250);
    assert_eq!(r_ktab.groups.get(&Some(20)).unwrap().sum_i, 125);
    assert_eq!(r_ktab.groups.get(&Some(30)).unwrap().sum_i, 425);
    assert_eq!(r_ktab.groups.get(&Some(50)).unwrap().sum_i, 450);
    assert_eq!(r_ktab.stats.ktab_hits, 2);

    // 3d. CubeSink (without ktabs in cache).
    let cube_cache = F1SegmentPreaggCache {
        exact_segments: cache.exact_segments.clone(),
        ..F1SegmentPreaggCache::default()
    };
    let r_cube = reader
        .execute_engine_agg(&q_grp, &cube_cache, &oracle)
        .unwrap();
    assert_eq!(r_cube.groups.get(&Some(10)).unwrap().sum_i, 250);
    assert_eq!(r_cube.stats.cube_hits, 2);

    // 3e. SiftF1ReaderOps & ColSource methods + CardStatsView + TidBridge narrowing.
    let card = reader.card_stats_view();
    assert_eq!(card.total_rows, 8);
    assert_eq!(card.cols.len(), 3);
    reader
        .begin(&[ColPred::eq_bytes(2, b"paid")], 0, u32::MAX)
        .unwrap();
    let mut paid_count = 0usize;
    while let Some(u) = reader.next_unit().unwrap() {
        let mut sel = reader.sel_all(&u).unwrap();
        let lut = reader.dict_match(&u, 2, ColOp::Eq, &[ColValue::bytes(b"paid")]);
        assert!(!lut.is_empty());
        let _ = reader
            .filter_text(
                &u,
                2,
                ColOp::Eq,
                &[ColValue::bytes(b"paid")],
                false,
                &mut sel,
            )
            .unwrap();
        let _ = reader.vet(&u, &mut AllVisible, &mut sel).unwrap();
        paid_count += reader.tids(&u, &sel).unwrap().len();
    }
    assert_eq!(paid_count, 5);

    let bridge = TidBridge::from_hits(&[
        TidHit {
            tid: loaded_tids[0],
            score: 4.5,
        },
        TidHit {
            tid: loaded_tids[4],
            score: 2.0,
        },
    ]);
    let (kept, scores) = reader.narrow_with_bridge(&loaded_tids, &bridge);
    assert_eq!(kept, vec![0, 4]);
    assert_eq!(scores, vec![4.5, 2.0]);

    // 4. Insert one extra row into DLTA write buffer and confirm hybrid engine agg includes both!
    let _t_wb = tbl
        .insert(&disk, &arow(10, 500, "paid"), 11, 0, false, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    let mut reader_hybrid = F1TableReader::open(&disk, &mut tbl, snap).unwrap();
    let r_hybrid = reader_hybrid
        .execute_engine_agg(&q_grp, &cache, &oracle)
        .unwrap();
    assert_eq!(
        r_hybrid.groups.get(&Some(10)).unwrap().sum_i,
        750,
        "250 from frozen segments + 500 from DLTA wbuf"
    );

    // 5. Diagnostic views (`inspect_segments`, `inspect_space`, `inspect_layouts`).
    let seg_infos = inspect_segments(&disk, rel).unwrap();
    assert!(seg_infos.iter().any(|s| s.kind_label == "columns"));
    assert!(seg_infos.iter().any(|s| s.kind_label == "buffer"));
    assert!(seg_infos.iter().any(|s| s.kind_label == "tombstones"));
    let sp = inspect_space(&disk, rel, 100).unwrap();
    assert!(sp.high_water > 2);
    assert!(sp.next_vblock > 0);
    let lay = inspect_layouts(&disk, rel, &schema, &opts).unwrap();
    assert_eq!(lay.order, "tenant_id, amount");
    assert!(lay.needs_rewrite);

    // 6. VACUUM FULL / CLUSTER bulk rewrite (`F1BulkRewrite`) sorts by `key_order` -> 0% drift!
    let (disk_new, rel_new) = init_table_disk();
    let mut new_tbl = F1TableRel::new(rel_new, schema.clone(), opts.clone());
    let mut rewrite = F1BulkRewrite::begin(4);
    let copied = rewrite
        .copy_from_old(&disk, &mut tbl, &oracle, |_| true)
        .unwrap();
    assert_eq!(copied, 9);
    let new_segs = rewrite
        .finish(&disk_new, &mut new_tbl, || {
            Ok(alloc_block_on_shadow(&disk_new))
        })
        .unwrap();
    assert_eq!(new_segs.len(), 3);

    // Sorted order: seg1=[10,10,10,20], seg2=[20,30,30,50], seg3=[50] -> minimal overlap!
    let ks_after =
        compute_key_state(&disk_new, rel_new, &schema, &opts, new_tbl.dir.as_ref()).unwrap();
    assert!(ks_after.known);
    assert_eq!(ks_after.rows, 9);
    assert!(
        ks_after.out_of_order_pct < ks_before.out_of_order_pct,
        "key_order rewrite must sharply reduce drift ({} < {})",
        ks_after.out_of_order_pct,
        ks_before.out_of_order_pct
    );

    // Verify both original and rewritten tables structurally.
    let vr1 = verify_f1_table(&disk, rel, &schema).unwrap();
    assert_eq!(vr1.live_rows, 9);
    let vr2 = verify_f1_table(&disk_new, rel_new, &schema).unwrap();
    assert_eq!(vr2.live_rows, 9);
    assert_eq!(vr2.wbuf_segments, 0);
}

#[test]
fn all_17_f1_options_cost_model_and_auto_defrag_policy() {
    let schema = analytics_schema();
    let names = F1OptId::all_names();
    assert_eq!(names.len(), 17);

    let mut opts = F1TableOptions::default();
    // Validate default and round-trip setting/resetting of every single one of the 17 options!
    let cases: [(&str, &str, &str); 17] = [
        ("write_buffer_limit", "8MB", "8MB"),
        ("wide_rows", "off", "off"),
        ("inline_promote", "false", "off"),
        ("async_promote", "true", "on"),
        ("backpressure", "75", "75"),
        ("hot_update", "off", "off"),
        ("bulk_groups", "off", "off"),
        ("dict_lookup", "off", "off"),
        ("key_table", "off", "off"),
        ("compression", "zstd:5", "zstd:5"),
        ("dead_rewrite_pct", "40", "40"),
        ("auto_defrag", "off", "off"),
        ("auto_defrag_free_pct", "25", "25"),
        ("auto_defrag_budget", "1GB", "1GB"),
        ("auto_defrag_coalesce", "off", "off"),
        ("auto_defrag_indexes", "off", "off"),
        ("key_order", "tenant_id, amount", "tenant_id, amount"),
    ];
    for (name, val, expected_canon) in cases {
        let canon = opts.set_option(name, val, Some(&schema)).unwrap();
        assert_eq!(canon, expected_canon, "option {name}");
        assert_eq!(opts.get_option(name).unwrap(), expected_canon);
        opts.reset_option(name).unwrap();
        assert!(!opts.is_set(F1OptId::from_name(name).unwrap()));
    }

    // Validation error cases:
    assert!(opts.set_option("unknown_opt", "1", Some(&schema)).is_err());
    assert!(
        opts.set_option("write_buffer_limit", "512kB", Some(&schema))
            .is_err()
    );
    assert!(
        opts.set_option("backpressure", "30", Some(&schema))
            .is_err()
    );
    assert!(
        opts.set_option("backpressure", "100", Some(&schema))
            .is_err()
    );
    assert!(
        opts.set_option("compression", "brotli", Some(&schema))
            .is_err()
    );
    assert!(
        opts.set_option("compression", "zstd:99", Some(&schema))
            .is_err()
    );
    assert!(check_key_order(&schema, "missing_col").is_err());
    assert!(check_key_order(&schema, "tenant_id, tenant_id").is_err());

    // Planner cost model sanity: correlated index scan is cheaper than uncorrelated; bitmap scales with touched blocks.
    let cm = F1CostModel {
        total_tuples: 100_000.0,
        all_visible_frac: 0.9,
        cols: vec![
            F1CostCol {
                store: ColStore::Int,
                ndv: Some(1000.0),
            },
            F1CostCol {
                store: ColStore::Str,
                ndv: Some(10.0),
            },
            F1CostCol {
                store: ColStore::Var,
                ndv: None,
            },
        ],
    };
    let corr_hi = cm.index_scan_cost(500.0, 0.99, 3);
    let corr_lo = cm.index_scan_cost(500.0, 0.0, 3);
    assert!(corr_hi < corr_lo, "high correlation must beat random fetch");
    assert!(cm.bitmap_scan_cost(500.0, 3) < corr_lo);
    assert!(cm.index_only_scan_cost(500.0) > 0.0);
    assert!(cm.seq_scan_extra_cost(1.0) > 0.0);

    // Auto-defrag policy decisions (`PASS_READS = 38`).
    let d_dead = auto_defrag_decide(&opts, 512, 10, 0, 60, 0, 1000, 0, false, false, false);
    assert!(d_dead.run_dead_pass);
    let d_space = auto_defrag_decide(&opts, 512, 0, 0, 0, 300, 1000, 0, false, false, false);
    assert!(d_space.run_space_pass);
    let d_settle = auto_defrag_decide(&opts, 512, 0, 0, 0, 0, 1000, 0, true, true, true);
    assert!(d_settle.run_settle);
}
