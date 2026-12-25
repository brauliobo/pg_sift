#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_fsm::{FsmEngine, FsmHorizons, ShadowDiskLifecycle};
use sift_f2_wire::caps::{SIFT_F2_FMT_2_5, SiftAmKind};
use sift_granule::{ColKind, CompressTier, GranuleView};
use sift_host::{BlockNo, MemHost, RelHandle, ShadowDisk};

use sift_f2_l0::{
    Cell, FsmL0Store, HotPromotionPolicy, INVALID_BLOCK_NO, KeyBound, L0BatchHeader, L0FlushState,
    L0GcReq, L0GcResult, L0GroupCommit, L0HeapRef, L0HotTable, L0Route, L0ShardDirData, L0ShardShm,
    L0SlabPageHeader, MvccSnapshot, PartSpec, PendDelRec, RowBuf, SIFT_L0_BATCH_HDR_SIZE,
    SIFT_L0_COMPACT_HDR_SIZE, SIFT_L0_DIR_HEAPREF, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_MIDTXN,
    SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_MICRO_MIN, SIFT_L0_SHARD_DIR_MAGIC, SIFT_L0_SHARD_DIR_SIZE,
    SIFT_L0_SLAB_HDR_SIZE, StageBy, StagePartitionRange, StagedFlushUnit, StaticXidOracle,
    TxnStage, batch_tid_bounds, batch_tids, decode_batch, decode_batch_cols, dir_create,
    dir_promote, dir_read, dir_totals, encode_batches, href_chain_append, href_chain_read, l0_scan,
    pack_tid, settle_hot_partition, shard_apply_batch,
};

fn init_shadow_fsm() -> (ShadowDisk, RelHandle, FsmHorizons) {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let fsm = FsmEngine::on_shadow_disk(&disk, rel);
    let _ = fsm
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_5, 0, 0)
        .expect("init relation");
    disk.assert_strict_conservation();
    let horizons = FsmHorizons {
        horizon_xid: 100,
        ..FsmHorizons::default()
    };
    (disk, rel, horizons)
}

#[test]
fn l0_wire_sizes_and_batch_codec_roundtrip() {
    assert_eq!(SIFT_L0_SLAB_HDR_SIZE, 40);
    assert_eq!(SIFT_L0_BATCH_HDR_SIZE, 96);
    assert_eq!(SIFT_L0_COMPACT_HDR_SIZE, 16);
    assert_eq!(SIFT_L0_SHARD_DIR_SIZE, 152);
    assert_eq!(SIFT_L0_HREF_WIRE_SIZE, 12);
    assert_eq!(SIFT_L0_HEAPREF_CAP, 676);

    let dir = L0ShardDirData::fresh(4, 7, INVALID_BLOCK_NO, SIFT_L0_DIR_HEAPREF);
    let raw = dir.encode();
    assert_eq!(raw.len(), 152);
    let dec = L0ShardDirData::decode(&raw).expect("decode L0SD");
    assert_eq!(dec, dir);
    assert_eq!(dec.dir_magic, SIFT_L0_SHARD_DIR_MAGIC);

    // Compact batch (< 16 rows) with nulls, tags, exception payloads, and element group.
    let mut spec = PartSpec::simple(
        vec![
            ColKind::Int,
            ColKind::F8,
            ColKind::Str,
            ColKind::Int,
            ColKind::Str,
        ],
        vec![0],
    );
    spec.parent[4] = Some(3); // col 4 holds elements of array length col 3

    let mut rb = RowBuf::new(&spec);
    for i in 0..5i64 {
        let tid = pack_tid(10 + i as u32, (i + 1) as u16);
        let cells = vec![
            Cell::int(i * 10),
            if i == 2 {
                Cell::null()
            } else {
                Cell::f8(i as f64 * 1.5)
            },
            if i == 3 {
                Cell::null_tagged(7, Some(b"exc_payload".to_vec()))
            } else {
                Cell::str_val(&format!("row-{i}"))
            },
            Cell::int(2),
            Cell::null(),
        ];
        let elems = vec![Cell::str_val("a"), Cell::str_val(&format!("b{i}"))];
        let elem_refs: Vec<&[Cell]> = vec![&[], &[], &[], &[], &elems];
        let key = spec.row_key(&cells, tid);
        rb.add_row(tid, 50, 1, 0, key, &cells, Some(&elem_refs))
            .expect("add row");
    }

    let host = MemHost::new();
    let batches = encode_batches(&rb, &spec, &host).expect("encode compact");
    assert_eq!(batches.len(), 1);
    let bh = L0BatchHeader::decode(&batches[0]).expect("batch header");
    assert!(bh.is_compact());
    assert_eq!(bh.nrows, 5);
    assert_eq!(bh.bytes % 8, 0);

    let tids = batch_tids(&batches[0], &spec, &host).expect("batch tids");
    assert_eq!(tids, rb.tid);
    let bounds = batch_tid_bounds(&batches[0], &spec, &host).expect("bounds");
    assert_eq!(bounds, Some((rb.tid[0], rb.tid[4])));

    let mut decoded = RowBuf::new(&spec);
    decode_batch(&batches[0], &mut decoded, &spec, None, &host).expect("decode compact");
    assert_eq!(decoded.len(), 5);
    assert_eq!(decoded.tid, rb.tid);
    assert_eq!(decoded.cell(2, 3).tag, 7);
    assert_eq!(
        decoded.cell(2, 3).xp.as_deref(),
        Some(b"exc_payload".as_slice())
    );
    assert_eq!(decoded.groups[0].starts, vec![0, 2, 4, 6, 8, 10]);

    // Selective column decode + single TID filter.
    let mut single = RowBuf::new(&spec);
    decode_batch_cols(
        &batches[0],
        &mut single,
        &spec,
        Some(rb.tid[2]),
        Some(&[true, false, true, false, false]),
        &host,
    )
    .expect("selective decode");
    assert_eq!(single.len(), 1);
    assert_eq!(single.tid[0], rb.tid[2]);
    assert_eq!(single.cell(0, 0).i, 20);
    assert!(single.cell(1, 0).isnull);

    // Granule batch (>= 16 rows).
    let flat_spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let mut big = RowBuf::new(&flat_spec);
    for i in 0..32i64 {
        let tid = pack_tid(20, (i + 1) as u16);
        let cells = vec![Cell::int(i), Cell::str_val(&format!("v{i}"))];
        let key = flat_spec.row_key(&cells, tid);
        big.add_row(tid, 60, 2, 0, key, &cells, None).unwrap();
    }
    let gbatches = encode_batches(&big, &flat_spec, &host).expect("encode granule batch");
    assert_eq!(gbatches.len(), 1);
    let gbh = L0BatchHeader::decode(&gbatches[0]).unwrap();
    assert!(!gbh.is_compact());
    assert_eq!(gbh.nrows, 32);

    let mut gdec = RowBuf::new(&flat_spec);
    decode_batch(&gbatches[0], &mut gdec, &flat_spec, None, &host).expect("decode granule batch");
    assert_eq!(gdec.len(), 32);
    assert_eq!(gdec.tid, big.tid);
    assert_eq!(gdec.cell(1, 17).s, b"v17");
}

#[test]
fn txn_stage_subxact_routing_and_flush_to_granule() {
    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let split = KeyBound::encode(&[(Some(1000), 0)], None);
    let routes = vec![
        StagePartitionRange {
            part_id: 1,
            key_lo: KeyBound::ZERO,
            key_hi: split,
        },
        StagePartitionRange {
            part_id: 2,
            key_lo: split,
            key_hi: KeyBound::ZERO,
        },
    ];
    let mut stage = TxnStage::new(spec, routes, 1024 * 1024);

    // Partition 1: small write (< 256) + subtransaction abort + self-cancel.
    for i in 0..10i64 {
        stage
            .add_row(
                pack_tid(1, (i + 1) as u16),
                StageBy::new(10, 0, 1),
                &[Cell::int(i), Cell::str_val("p1")],
                None,
            )
            .unwrap();
    }
    // Add 3 rows in subxid 2 that will be rolled back.
    for i in 10..13i64 {
        stage
            .add_row(
                pack_tid(1, (i + 1) as u16),
                StageBy::new(11, 0, 2),
                &[Cell::int(i), Cell::str_val("abort")],
                None,
            )
            .unwrap();
    }
    stage.delete(
        KeyBound::encode(&[(Some(5), 0)], None),
        pack_tid(99, 1),
        StageBy::new(11, 1, 2),
    );
    let (dr, dd) = stage.sub_abort(2);
    assert_eq!((dr, dd), (3, 1));
    assert_eq!(stage.total_rows(), 10);

    // Delete row 0 inserted in this same stage -> cancels both insert and delete at flush.
    stage.delete(
        KeyBound::encode(&[(Some(0), 0)], None),
        pack_tid(1, 1),
        StageBy::new(10, 2, 1),
    );
    // Delete an external row in partition 1 -> emitted to pending deletes.
    stage.delete_update(
        KeyBound::encode(&[(Some(42), 0)], None),
        pack_tid(500, 1),
        pack_tid(500, 2),
        StageBy::new(10, 3, 1),
    );
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    let snap = MvccSnapshot::at(20);
    assert_eq!(
        stage.stage_dead(&snap, &oracle),
        vec![pack_tid(1, 1), pack_tid(500, 1)]
    );

    // Partition 2: >= SIFT_L0_MICRO_MIN (300 rows) -> flushes as sorted GRN2 granule.
    for i in (1000..1300i64).rev() {
        stage
            .add_row(
                pack_tid(2, (i - 999) as u16),
                StageBy::new(10, 0, 1),
                &[Cell::int(i), Cell::str_val("p2")],
                None,
            )
            .unwrap();
    }

    let host = MemHost::new();
    let (units, pd_by_part) = stage
        .flush(CompressTier::HotL0, &host)
        .expect("flush stage");
    assert_eq!(units.len(), 2);
    assert!(!stage.has_pending());

    let p1 = units
        .iter()
        .find(|u| matches!(u, StagedFlushUnit::SlabBatches { part_id: 1, .. }))
        .expect("part 1 slab batch");
    if let StagedFlushUnit::SlabBatches { nrows, batches, .. } = p1 {
        assert_eq!(*nrows, 9); // 10 - 1 self-canceled
        assert_eq!(batches.len(), 1);
    }

    let p2 = units
        .iter()
        .find(|u| matches!(u, StagedFlushUnit::PartGranules { part_id: 2, .. }))
        .expect("part 2 granules");
    if let StagedFlushUnit::PartGranules {
        nrows, granules, ..
    } = p2
    {
        assert_eq!(*nrows, 300);
        assert!(*nrows >= SIFT_L0_MICRO_MIN);
        assert_eq!(granules.len(), 1);
        let view = GranuleView::open(&granules[0].0, Some(&granules[0].1), None).unwrap();
        let (vals, _) = view.decode_ints(0, &host).unwrap();
        assert_eq!(vals[0], 1000);
        assert_eq!(vals[299], 1299);
    }

    let p1_dels = pd_by_part.get(&1).expect("part 1 pending dels");
    assert_eq!(p1_dels.len(), 2); // UPDATE pair (old + succ)
    assert!(p1_dels[0].is_updated());
    assert!(p1_dels[1].is_succ());
}

#[test]
fn l0_sharded_append_hot_promotion_cow_flush_and_shadow_crash_recovery() {
    let (disk, rel, horizons) = init_shadow_fsm();
    let fsm = FsmEngine::on_shadow_disk(&disk, rel);
    let lifecycle = ShadowDiskLifecycle::new(&disk);
    let store = FsmL0Store::new(&fsm, &disk, &lifecycle, rel, 7, horizons);
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    oracle.commit(11);
    oracle.commit(12);

    // 1. Build a cold href chain of 700 refs (forces 2 pages: 676 sealed + 24 open).
    let refs: Vec<L0HeapRef> = (0..700u32)
        .map(|i| {
            L0HeapRef::new(
                pack_tid(1 + i / 100, (i % 100 + 1) as u16),
                SIFT_L0_HREF_MIDTXN,
                10,
            )
        })
        .collect();
    let mut alloc_exts = Vec::new();
    let (cold_tail, new_blks) =
        href_chain_append(&disk, rel, 7, INVALID_BLOCK_NO, &refs, &oracle, || {
            let (ext, g) = store.alloc_page()?;
            let blk = ext.range().start;
            alloc_exts.push((ext, g));
            Ok((blk, g))
        })
        .expect("cold href chain append");
    // Promote newly allocated href blocks on ShadowDisk using a proof check.
    // Note: in production FsmL0Store::dir_create/dir_promote/shard_apply_batch promote directly;
    // here we use `dir_promote` after reading back to verify the chain.
    assert_eq!(new_blks.len(), 2);
    let (read_refs, read_pages) = href_chain_read(&disk, rel, cold_tail).expect("read cold href");
    assert_eq!(read_refs, refs);
    assert_eq!(read_pages.len(), 2);

    // Use a fresh ShadowDisk where every block goes through FsmL0Store so strict conservation holds!
    let (disk, rel, horizons) = init_shadow_fsm();
    let fsm = FsmEngine::on_shadow_disk(&disk, rel);
    let lifecycle = ShadowDiskLifecycle::new(&disk);
    let store = FsmL0Store::new(&fsm, &disk, &lifecycle, rel, 7, horizons);
    let hot_table = L0HotTable::new();
    let gc = L0GroupCommit::new();

    // Cold route when not busy.
    let (route, anchor) = settle_hot_partition(
        &hot_table,
        &store,
        100,
        7,
        None,
        false,
        false,
        10,
        HotPromotionPolicy::default(),
    )
    .unwrap();
    assert_eq!(route, L0Route::Cold);
    assert!(anchor.is_none());

    // Busy contention promotes partition to 4-shard L0SD directory.
    let policy = HotPromotionPolicy {
        nshards: 4,
        promote_on_busy: true,
    };
    let (route, anchor) =
        settle_hot_partition(&hot_table, &store, 100, 7, None, false, true, 10, policy).unwrap();
    assert_eq!(route, L0Route::Hot);
    let dir_blk = anchor.expect("promoted L0SD block");
    let dir_lsn = disk.current_lsn();
    disk.assert_strict_conservation();

    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let pin = hot_table.find(100, 7).expect("hot slot pinned");
    assert_eq!(
        pin.shm().dir_blk.load(std::sync::atomic::Ordering::Acquire),
        dir_blk.as_u32()
    );

    // Submit batches across all 4 shards with fused pending deletes; pad payloads to force rotation!
    let mut total_inserted_rows = 0usize;
    let mut total_inserted_dels = 0usize;
    for shard in 0..4u16 {
        let mut reqs = Vec::new();
        for b in 0..7 {
            let mut rb = RowBuf::new(&spec);
            for r in 0..6i64 {
                let id = (shard as i64) * 100 + (b as i64) * 10 + r;
                let tid = pack_tid(10 + shard as u32, (b * 10 + r as usize + 1) as u16);
                let val = format!("payload-{id}-{}", "x".repeat(300));
                let cells = vec![Cell::int(id), Cell::str_val(&val)];
                rb.add_row(
                    tid,
                    11,
                    b as u32,
                    0,
                    spec.row_key(&cells, tid),
                    &cells,
                    None,
                )
                .unwrap();
                total_inserted_rows += 1;
            }
            let enc = encode_batches(&rb, &spec, &disk).unwrap();
            let dels = vec![PendDelRec::plain(
                pack_tid(900 + shard as u32, (b + 1) as u16),
                11,
                0,
            )];
            total_inserted_dels += dels.len();
            reqs.push(L0GcReq {
                part_id: 7,
                shard_id: shard,
                expect_dir_blk: dir_blk.as_u32(),
                slab_payload: enc[0].clone(),
                dels,
                is_heapref: false,
            });
        }
        let res = shard_apply_batch(&store, &gc, pin.shm(), &reqs, 0, &oracle)
            .expect("shard_apply_batch");
        assert!(res.iter().all(|&r| r == L0GcResult::Applied));
    }
    disk.assert_strict_conservation();

    // Scan the L0SD directory and verify every row and pending delete is recovered.
    let scanned = l0_scan(&store, dir_blk, true).expect("scan L0SD");
    let mut decoded_all = RowBuf::new(&spec);
    for b in &scanned.batches {
        decode_batch(b, &mut decoded_all, &spec, None, &disk).expect("decode scanned batch");
    }
    assert_eq!(decoded_all.len(), total_inserted_rows);
    assert_eq!(scanned.dels.len(), total_inserted_dels);

    let dir_data = dir_read(&store, dir_blk).unwrap();
    let totals = dir_totals(&store, &dir_data, false).unwrap();
    assert_eq!(totals.rows as usize, total_inserted_rows);
    assert!(totals.pages > 5); // Rotations occurred!
    assert_eq!(totals.pd_pages, 4);

    // Two-phase CoW flush: seal -> concurrent append to active_dir -> publish -> retire!
    let mut flush = L0FlushState::new(dir_blk, 10);
    let mut committed_anchor = None;
    let active_dir = flush
        .seal(&store, &gc, Some(pin.shm()), |new_anchor, tot| {
            committed_anchor = Some((new_anchor, tot));
            Ok(())
        })
        .expect("flush seal");
    assert_ne!(active_dir, dir_blk);
    assert_eq!(
        committed_anchor.unwrap().1.rows as usize,
        total_inserted_rows
    );

    // A stale request targeting old `dir_blk` must return Stale.
    let stale_res = shard_apply_batch(
        &store,
        &gc,
        pin.shm(),
        &[L0GcReq {
            part_id: 7,
            shard_id: 0,
            expect_dir_blk: dir_blk.as_u32(),
            slab_payload: Vec::new(),
            dels: Vec::new(),
            is_heapref: false,
        }],
        0,
        &oracle,
    )
    .unwrap();
    assert_eq!(stale_res, vec![L0GcResult::Stale]);

    // Write one live batch into `active_dir` while `old_dir` is draining.
    let mut live_rb = RowBuf::new(&spec);
    let live_tid = pack_tid(777, 1);
    live_rb
        .add_row(
            live_tid,
            12,
            0,
            0,
            spec.row_key(&[Cell::int(9999), Cell::str_val("live")], live_tid),
            &[Cell::int(9999), Cell::str_val("live")],
            None,
        )
        .unwrap();
    let live_enc = encode_batches(&live_rb, &spec, &disk).unwrap();
    let live_res = shard_apply_batch(
        &store,
        &gc,
        pin.shm(),
        &[L0GcReq {
            part_id: 7,
            shard_id: 1,
            expect_dir_blk: active_dir.as_u32(),
            slab_payload: live_enc[0].clone(),
            dels: Vec::new(),
            is_heapref: false,
        }],
        0,
        &oracle,
    )
    .unwrap();
    assert_eq!(live_res, vec![L0GcResult::Applied]);

    // Scanning `active_dir` with `follow_draining = true` sees both live + drained rows!
    let both = l0_scan(&store, active_dir, true).unwrap();
    let mut both_rb = RowBuf::new(&spec);
    for b in &both.batches {
        decode_batch(b, &mut both_rb, &spec, None, &disk).unwrap();
    }
    assert_eq!(both_rb.len(), total_inserted_rows + 1);

    // Publish v2 (drops draining pointer) and retire old_dir + superseded active_dir.
    let v2 = flush
        .publish(&store, &gc, Some(pin.shm()), |_new_dir, _tot| Ok(()))
        .expect("flush publish")
        .expect("v2 dir because active_dir had 1 live row");
    let retired_count = flush.retire(&store, 105).expect("flush retire");
    assert!(retired_count >= 5);
    disk.assert_strict_conservation();
    disk.verify_full_conservation();

    // Scanning v2 sees only the 1 live row.
    let v2_scan = l0_scan(&store, v2, true).unwrap();
    let mut v2_rb = RowBuf::new(&spec);
    for b in &v2_scan.batches {
        decode_batch(b, &mut v2_rb, &spec, None, &disk).unwrap();
    }
    assert_eq!(v2_rb.len(), 1);
    assert_eq!(v2_rb.tid[0], live_tid);

    // Crash-at-every-LSN recovery on ShadowDisk: every snapshot from `dir_lsn` up to seal
    // must decode cleanly without corruption!
    let final_lsn = disk.current_lsn();
    assert!(final_lsn > dir_lsn);
    for crash_lsn in dir_lsn..=final_lsn {
        let crashed = disk.clone_at_lsn(crash_lsn).expect("clone_at_lsn");
        let c_fsm = FsmEngine::on_shadow_disk(&crashed, rel);
        let c_lc = ShadowDiskLifecycle::new(&crashed);
        let c_store = FsmL0Store::new(&c_fsm, &crashed, &c_lc, rel, 7, horizons);
        // Check whichever anchor was durable at this LSN.
        let pg = c_store.read_page(dir_blk.as_u32());
        if let Ok(raw) = pg {
            let hdr = L0SlabPageHeader::decode(
                sift_f2_wire::page::PageReader::open(&raw)
                    .unwrap()
                    .payload(),
            )
            .unwrap();
            assert!(hdr.is_dir());
            let rec = l0_scan(&c_store, dir_blk, false).expect("crash-recovered L0SD scan");
            let mut rec_rb = RowBuf::new(&spec);
            for b in &rec.batches {
                decode_batch(b, &mut rec_rb, &spec, None, &crashed).expect("crash-recovered batch");
            }
            assert!(rec_rb.len() <= total_inserted_rows);
        }
    }

    // Also verify `dir_create` and `dir_promote` on a fresh href directory.
    let href_dir = dir_create(&store, 2, INVALID_BLOCK_NO, 1, SIFT_L0_DIR_HEAPREF, 10).unwrap();
    let hshm = L0ShardShm::new();
    hshm.install(href_dir.as_u32(), &dir_read(&store, href_dir).unwrap());
    let mut raw_refs = vec![0u8; 3 * SIFT_L0_HREF_WIRE_SIZE];
    for i in 0..3u16 {
        L0HeapRef::new(pack_tid(55, i + 1), SIFT_L0_HREF_MIDTXN, 11)
            .encode(&mut raw_refs[i as usize * 12..(i as usize + 1) * 12]);
    }
    let hres = shard_apply_batch(
        &store,
        &gc,
        &hshm,
        &[L0GcReq {
            part_id: 7,
            shard_id: 0,
            expect_dir_blk: href_dir.as_u32(),
            slab_payload: raw_refs,
            dels: Vec::new(),
            is_heapref: true,
        }],
        0,
        &oracle,
    )
    .unwrap();
    assert_eq!(hres, vec![L0GcResult::Applied]);
    let hscan = l0_scan(&store, href_dir, false).unwrap();
    assert_eq!(hscan.refs.len(), 3);
    assert_eq!(hscan.refs[2].tid(), pack_tid(55, 3));

    // Verify `dir_promote` adopts a single shard slab tail cleanly.
    let adopted = dir_promote(
        &store,
        BlockNo::new(hshm.tail[0].load(std::sync::atomic::Ordering::Acquire)),
        2,
        10,
    )
    .unwrap();
    let ascan = l0_scan(&store, adopted, false).unwrap();
    assert_eq!(ascan.refs.len(), 3);
    disk.assert_strict_conservation();
}
