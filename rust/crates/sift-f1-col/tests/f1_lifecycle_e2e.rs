#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};

use sift_col_api::{
    AllVisible, ColDef, ColIndexStats, ColOp, ColPred, ColRow, ColSchema, ColStore, ColType,
    ColValue, HostAttrNum, SIFT_COL_FORMAT_WBUFKEY,
};
use sift_f1_col::amscan::{AmScanDesc, OrdBound, OrdMerge, OrdStream, amcostestimate};
use sift_f1_col::build::{F1BuildConfig, ambuildempty};
use sift_f1_col::engine::{
    F1AggKind, F1AggQuery, F1SegmentPreaggCache, F1UnitSinkChain, GOrderWalk, GOrderWalkSpec,
};
use sift_f1_col::maint::{MergePickPolicy, merge_segments, pick_merge_window, promote_wbuf};
use sift_f1_col::scan::{F1ColSource, ScanSnapshot};
use sift_f1_col::track::{TrackMode, TrackedOldRow, track_old_rows};
use sift_f1_col::verify::{VerifyOptions, verify_f1_index};
use sift_f1_col::wbuf::{wbuf_append, wbuf_create, wbuf_lookup, wbuf_read_records};
use sift_f1_col::wbuf_arena::WbufArena;
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::store::{publish_dir, read_dir, read_meta, reserve_gen};
use sift_f1_store::tomb::{SiftTombChan, SiftTombKeys, TombLog, XidState};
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
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(1), 0);
    blk
}

fn sample_schema() -> ColSchema {
    ColSchema::create(vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "tenant_id"),
        ColDef::scalar(1, 2, ColStore::Int, ColType::Int8, "amount"),
        ColDef::scalar(2, 3, ColStore::Str, ColType::Text, "status"),
    ])
    .unwrap()
}

fn make_row(blk: u32, off: u16, tenant: i64, amount: i64, status: &str) -> ColRow {
    ColRow::new(
        sift_key_make(blk, off),
        vec![
            ColValue::int(tenant),
            ColValue::int(amount),
            ColValue::bytes(status.as_bytes()),
        ],
    )
}

#[test]
fn end_to_end_f1_lifecycle_wbuf_promote_track_dvfold_merge_scan_sinks_gorder_verify() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let schema = sample_schema();

    // 1. Initialize empty F1 index on ShadowDisk.
    let ext01 = disk.alloc_extent(2).unwrap();
    let init_proof = ambuildempty(&disk, rel, &schema).unwrap();
    disk.promote_to_live(ext01, &init_proof, BlockOwnerKind::Meta, 0);

    // 2. Create WBUFKEY (minor 55) open write buffer and append rows across multiple lanes.
    let wb_gen1 = reserve_gen(&disk, rel).unwrap();
    let (wb_entry1, mut wb_hint1) = wbuf_create(
        &disk,
        rel,
        wb_gen1,
        SIFT_COL_FORMAT_WBUFKEY,
        Some(0),
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();

    let batch1 = vec![
        make_row(0, 1, 10, 100, "paid"),
        make_row(0, 2, 10, 250, "paid"),
        make_row(0, 3, 20, 50, "pending"),
        make_row(0, 4, 20, 300, "paid"),
        make_row(1, 1, 30, 400, "refunded"),
    ];
    for (i, r) in batch1.iter().enumerate() {
        let _ = wbuf_append(&disk, rel, &mut wb_hint1, &schema, i, r, 100, false, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    }

    // Publish open wbuf into Block 1 directory.
    {
        let mut meta = read_meta(&disk, rel).unwrap();
        meta.high_water = disk.nblocks();
        let _ = publish_dir(
            &disk,
            rel,
            &mut meta,
            &[wb_entry1],
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block_on_shadow(&disk))),
        )
        .unwrap();
    }

    // Verify direct wbuf_lookup before promote.
    let found_t20 = wbuf_lookup(&disk, rel, &wb_entry1, &schema, &ColPred::eq_int(0, 20)).unwrap();
    assert_eq!(found_t20, vec![sift_key_make(0, 3), sift_key_make(0, 4)]);

    // 3. Streaming promote wbuf 1 -> immutable segment 1 (with mini-cubes, ktabs, gorder on amount).
    let build_cfg = F1BuildConfig {
        cube_dims: vec![0],
        cube_measures: vec![1],
        gorder_cols: vec![1],
        ..F1BuildConfig::default()
    };
    let (built1_opt, retired_wb1) =
        promote_wbuf(&disk, rel, &schema, wb_entry1, &build_cfg, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    assert!(!retired_wb1.is_empty());
    let built1 = built1_opt.unwrap();
    assert_eq!(built1.entry.ndocs, 5);

    // 4. Create a second wbuf + promote into immutable segment 2 so we have 2 immutable segments.
    let wb_gen2 = reserve_gen(&disk, rel).unwrap();
    let (wb_entry2, mut wb_hint2) = wbuf_create(
        &disk,
        rel,
        wb_gen2,
        SIFT_COL_FORMAT_WBUFKEY,
        Some(0),
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();
    let batch2 = vec![
        make_row(2, 1, 10, 150, "paid"),
        make_row(2, 2, 20, 500, "paid"),
        make_row(2, 3, 30, 75, "pending"),
    ];
    for (i, r) in batch2.iter().enumerate() {
        let _ = wbuf_append(&disk, rel, &mut wb_hint2, &schema, i, r, 105, false, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    }
    {
        let cur = read_dir(&disk, rel, None).unwrap();
        let mut segs = cur.segs;
        segs.push(wb_entry2);
        let mut meta = read_meta(&disk, rel).unwrap();
        meta.high_water = disk.nblocks();
        let _ = publish_dir(
            &disk,
            rel,
            &mut meta,
            &segs,
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block_on_shadow(&disk))),
        )
        .unwrap();
    }
    let (built2_opt, _) = promote_wbuf(&disk, rel, &schema, wb_entry2, &build_cfg, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    let built2 = built2_opt.unwrap();
    assert_eq!(built2.entry.ndocs, 3);

    // 5. Query F1UnitSinkChain BEFORE any deletions (all units exact -> fast paths hit!).
    let mut cache = F1SegmentPreaggCache::default();
    cache.exact_segments.insert(built1.entry.generation);
    cache.exact_segments.insert(built2.entry.generation);
    for (col, dim) in &built1.ktabs {
        cache
            .ktabs
            .insert((built1.entry.generation, *col), dim.clone());
    }
    for (col, dim) in &built2.ktabs {
        cache
            .ktabs
            .insert((built2.entry.generation, *col), dim.clone());
    }

    let snap_clean = ScanSnapshot {
        xmin: 200,
        xmax: 300,
        ..ScanSnapshot::default()
    };
    let mut src_clean = F1ColSource::open(
        &disk,
        rel,
        schema.clone(),
        0,
        snap_clean.clone(),
        None,
        None,
    )
    .unwrap();

    // 5a. DictCountSink: COUNT(*) WHERE status = 'paid' -> 3 in seg1 + 2 in seg2 = 5!
    let mut chain = F1UnitSinkChain::new();
    let q_dict = F1AggQuery {
        group_col: None,
        agg: F1AggKind::CountStar,
        preds: vec![ColPred::eq_bytes(2, b"paid")],
    };
    let res_dict = chain.execute(&mut src_clean, &q_dict, &cache).unwrap();
    assert_eq!(res_dict.groups.get(&None).unwrap().count, 5);
    assert_eq!(res_dict.stats.dict_count_hits, 2);
    assert_eq!(res_dict.stats.fallback_units, 0);

    // 5b. RangeCountSink: global SUM(amount) WHERE tenant_id >= 10 -> 100+250+50+300+400+150+500+75 = 1825!
    let mut chain_r = F1UnitSinkChain::new();
    let q_range = F1AggQuery {
        group_col: None,
        agg: F1AggKind::SumInt(1),
        preds: vec![ColPred::new(0, ColOp::Ge, vec![ColValue::int(10)])],
    };
    let res_range = chain_r.execute(&mut src_clean, &q_range, &cache).unwrap();
    assert_eq!(res_range.groups.get(&None).unwrap().sum_i, 1825);
    assert_eq!(res_range.stats.range_count_hits, 2);

    // 5c. KtabSink: GROUP BY tenant_id, SUM(amount).
    let mut chain_k = F1UnitSinkChain::new();
    let q_ktab = F1AggQuery {
        group_col: Some(0),
        agg: F1AggKind::SumInt(1),
        preds: Vec::new(),
    };
    let res_ktab = chain_k.execute(&mut src_clean, &q_ktab, &cache).unwrap();
    assert_eq!(res_ktab.groups.get(&Some(10)).unwrap().sum_i, 500);
    assert_eq!(res_ktab.groups.get(&Some(20)).unwrap().sum_i, 850);
    assert_eq!(res_ktab.groups.get(&Some(30)).unwrap().sum_i, 475);
    assert_eq!(res_ktab.stats.ktab_hits, 2);

    // 5d. CubeSink (disable ktab cache so CubeSink answers directly from unit COLP mini-cubes!).
    let empty_cache = F1SegmentPreaggCache::default();
    let mut chain_c = F1UnitSinkChain::new();
    let res_cube = chain_c
        .execute(&mut src_clean, &q_ktab, &empty_cache)
        .unwrap();
    assert_eq!(res_cube.groups.get(&Some(10)).unwrap().sum_i, 500);
    assert_eq!(res_cube.stats.cube_hits, 2);

    // 6. K-way OrdMerge & GOrderWalk Top-3 by amount DESC across both segments!
    let s1 = OrdStream::from_cogd(
        &disk,
        built1.entry.generation,
        built1.gorders.get(&1).unwrap(),
        true,
        &HashSet::new(),
    )
    .unwrap();
    let s2 = OrdStream::from_cogd(
        &disk,
        built2.entry.generation,
        built2.gorders.get(&1).unwrap(),
        true,
        &HashSet::new(),
    )
    .unwrap();
    let mut ord_m = OrdMerge::open(
        vec![s1.clone(), s2.clone()],
        true,
        false,
        OrdBound::default(),
    );
    let mut top_amounts = Vec::new();
    while let Some(e) = ord_m.next_entry() {
        top_amounts.push(e.key);
    }
    assert_eq!(top_amounts, vec![500, 400, 300, 250, 150, 100, 75, 50]);

    let walk = GOrderWalk::run(
        vec![s1, s2],
        &GOrderWalkSpec {
            desc: true,
            limit: 3,
            offset: 1,
            ..GOrderWalkSpec::default()
        },
        |_| true,
    );
    assert_eq!(walk.skipped, 1);
    let walk_keys: Vec<i64> = walk.rows.iter().map(|r| r.key).collect();
    assert_eq!(walk_keys, vec![400, 300, 250]);

    // 7. Attach TombLog and execute track_old_rows deleting row (0, 3) (amount=50, seg1 ord 2) via DVEC!
    let tomb_gen = reserve_gen(&disk, rel).unwrap();
    let tomb_hdr = alloc_block_on_shadow(&disk);
    let tomb_data = alloc_block_on_shadow(&disk);
    let mut tlog = TombLog::create(
        &disk,
        rel,
        tomb_gen,
        tomb_hdr,
        tomb_data,
        SiftTombChan {
            flags: sift_f1_store::tomb::SIFT_TOMB_CURRENT,
            base_xid: 1,
            witness: [0, 0],
        },
        SiftTombKeys {
            lineage: 77,
            trim: 1,
            flags: 0,
        },
    )
    .unwrap();

    // Publish tombstone segment in directory.
    {
        let cur = read_dir(&disk, rel, None).unwrap();
        let mut segs = cur.segs;
        segs.push(SiftSegEntry {
            generation: tomb_gen,
            kind: SiftSegKind::Tomb as u8,
            format: sift_col_api::SIFT_COL_FORMAT_TOMBDV,
            header_blk: tomb_hdr.as_u32(),
            ..SiftSegEntry::default()
        });
        let mut meta = read_meta(&disk, rel).unwrap();
        meta.high_water = disk.nblocks();
        let _ = publish_dir(
            &disk,
            rel,
            &mut meta,
            &segs,
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block_on_shadow(&disk))),
        )
        .unwrap();
    }

    // Track deletion of (0, 3) at xid 150 (committed < horizon 200) and (2, 3) at xid 250 (open/future).
    let tw = track_old_rows(
        &disk,
        rel,
        &mut tlog,
        TrackMode::RowKey(HostAttrNum(1)),
        150,
        1,
        &[TrackedOldRow {
            tid: sift_key_make(0, 3),
            key_val: Some(20),
            new_tid: None,
            new_key_val: None,
            hot_update: false,
            unit_loc: Some((built1.entry.generation, 0, 2)),
        }],
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();
    assert_eq!(tw.dvec_rows, 1);
    assert_eq!(tw.keychg_entries, 1);

    // Also add an uncommitted/newer DVEC at xid 250 on seg2 ord 2 (tid (2, 3)) so dv_rekey carries it!
    let _ = track_old_rows(
        &disk,
        rel,
        &mut tlog,
        TrackMode::Ctid,
        250,
        1,
        &[TrackedOldRow {
            tid: sift_key_make(2, 3),
            key_val: None,
            new_tid: None,
            new_key_val: None,
            hot_update: false,
            unit_loc: Some((built2.entry.generation, 0, 2)),
        }],
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();

    // 8. Pick merge window -> merge_segments with dv_fold (horizon=200 folds xid=150) + dv_rekey (carries xid=250)!
    let dir_before_merge = read_dir(&disk, rel, None).unwrap();
    let picked = pick_merge_window(&dir_before_merge.segs, false, MergePickPolicy::default());
    assert_eq!(picked.len(), 2);

    let snap_merge = ScanSnapshot {
        xmin: 200,
        xmax: 200,
        ..ScanSnapshot::default()
    };
    let mres = merge_segments(
        &disk,
        rel,
        &schema,
        &picked,
        Some(&mut tlog),
        200,
        &snap_merge,
        &build_cfg,
        |xid| {
            if xid < 200 {
                XidState::Committed
            } else {
                XidState::Open
            }
        },
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();
    assert_eq!(mres.folded_rows, 1, "xid 150 DVEC must fold into Live1");
    assert_eq!(
        mres.dv_rekey_stats.carried_marks, 1,
        "xid 250 DVEC must carry over to Delete mark on re-cut merge"
    );
    let merged_seg = mres.built.unwrap();
    assert_eq!(
        merged_seg.entry.ndocs, 7,
        "8 rows - 1 folded dead row = 7 rows"
    );

    // 9. Scan merged index via AmScanDesc at snap xmax=300 (sees xid 250 committed too -> 6 live rows!).
    let mut amscan = AmScanDesc::beginscan();
    amscan.rescan(vec![ColPred::eq_bytes(2, b"paid")]);
    let mut src_post =
        F1ColSource::open(&disk, rel, schema.clone(), 0, snap_clean, None, None).unwrap();
    let mut vis = AllVisible;
    let paid_tids = amscan.getbitmap(&mut src_post, &mut vis).unwrap();
    assert_eq!(paid_tids.len(), 5);

    // Verify amcostestimate sanity.
    let est = amcostestimate(
        &ColIndexStats {
            nrows: 100_000,
            nsegments: 2,
            bytes: 4 * 1024 * 1024,
            ..ColIndexStats::default()
        },
        1,
        Some(10),
        false,
    );
    assert!(est.total_cost > est.startup_cost);

    // 10. Structural verification (`verify_f1_index`) checks Block 0/1, segments, tombstones, DVECs, and heap parity!
    let mut expected_heap: HashMap<u64, ColRow> = HashMap::new();
    for r in batch1.into_iter().chain(batch2) {
        if r.tid != sift_key_make(0, 3) {
            expected_heap.insert(r.tid, r);
        }
    }
    let vrep = verify_f1_index(
        &disk,
        rel,
        &schema,
        VerifyOptions {
            check_schema_hash: true,
            check_tomb_dvecs: true,
        },
        Some(&expected_heap),
    )
    .unwrap();
    assert_eq!(vrep.immutable_segments, 1);
    assert_eq!(vrep.tomb_segments, 1);
    assert_eq!(vrep.live_rows, 7);
    assert!(vrep.dvec_records >= 2);
}

#[test]
fn wbuf_refbuf_arena_and_wbufkey_page_pruning() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let schema = sample_schema();

    let ext01 = disk.alloc_extent(2).unwrap();
    let proof = ambuildempty(&disk, rel, &schema).unwrap();
    disk.promote_to_live(ext01, &proof, BlockOwnerKind::Meta, 0);

    let wb_gen = reserve_gen(&disk, rel).unwrap();
    let (entry, mut hint) =
        wbuf_create(&disk, rel, wb_gen, SIFT_COL_FORMAT_WBUFKEY, Some(0), || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();

    // Append one REFBUF record resolved through WbufArena + heap callback.
    let heap_row = make_row(5, 1, 777, 999, "live");
    let _ = wbuf_append(
        &disk,
        rel,
        &mut hint,
        &schema,
        0,
        &heap_row,
        42,
        true,
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();

    let mut arena = WbufArena::new(8, 65_536);
    let mut heap_calls = 0usize;
    let (recs1, _) = wbuf_read_records(
        &disk,
        rel,
        &entry,
        &schema,
        None,
        1001,
        Some(&mut arena),
        |tid, xmin| {
            heap_calls += 1;
            assert_eq!(tid, heap_row.tid);
            assert_eq!(xmin, 42);
            Some(heap_row.clone())
        },
    )
    .unwrap();
    assert_eq!(heap_calls, 1);
    assert_eq!(recs1.len(), 1);
    assert_eq!(recs1[0].row, heap_row);

    // Second read hits WbufArena cache -> zero heap callback invocations!
    let (recs2, _) = wbuf_read_records(
        &disk,
        rel,
        &entry,
        &schema,
        None,
        1001,
        Some(&mut arena),
        |_, _| {
            heap_calls += 1;
            None
        },
    )
    .unwrap();
    assert_eq!(heap_calls, 1);
    assert_eq!(recs2.len(), 1);
    assert_eq!(arena.slot_count(), 1);
    arena.drop_gen(1001, wb_gen);
    assert_eq!(arena.slot_count(), 0);
}
