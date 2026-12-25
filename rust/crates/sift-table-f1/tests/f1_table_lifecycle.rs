#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::HashSet;

use sift_col_api::{ColDef, ColRow, ColSchema, ColStore, ColType, ColValue};
use sift_f1_store::enc::SIFT_COL_FORMAT_WIDE_ROWS;
use sift_f1_store::store::verify_store;
use sift_f1_store::wire::{SiftPageType, sift_key_block, sift_key_offset};
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};
use sift_table_f1::mvcc::{F1Snapshot, TxLogOracle, chain_skip, inserted_visible, is_visible};
use sift_table_f1::options::F1TableOptions;
use sift_table_f1::wbuf::wbuf_verify;
use sift_table_f1::{
    BitmapBlockEntry, F1BitmapScan, F1GroupScan, F1IndexFetch, F1ParallelScanState, F1TableRel,
    F1TableScan, F1TupleSlot, LockWaitPolicy, SampleMethod, ScanDirection, TmResult,
    TuUpdateIndexes, analyze_sample, freeze_groups, index_build_range_scan, merge_step,
    promote_sealed, sample_scan, vacuum_table, verify_f1_table,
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
    // Pre-allocate Block 0 and Block 1 for init_store, promoted once init_store commits.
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

fn sample_schema() -> ColSchema {
    ColSchema::create(vec![
        ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "id"),
        ColDef::scalar(1, 2, ColStore::Int, ColType::Int8, "amount"),
        ColDef::scalar(2, 3, ColStore::Str, ColType::Text, "status"),
        ColDef::scalar(3, 4, ColStore::Var, ColType::Text, "payload"),
    ])
    .unwrap()
}

fn row_vals(id: i64, amount: i64, status: &str, payload: &[u8]) -> Vec<ColValue> {
    vec![
        ColValue::int(id),
        ColValue::int(amount),
        ColValue::bytes(status.as_bytes()),
        ColValue::bytes(payload),
    ]
}

#[test]
fn full_shadow_disk_f1_table_lifecycle_and_crash_recovery() {
    let (disk, rel) = init_table_disk();
    let schema = sample_schema();
    let mut opts = F1TableOptions::default();
    opts.wbuf_min_kb_override = Some(24); // 3 pages vcap to test TAIL wide rows deterministically
    opts.set_option("write_buffer_limit", "24kB", Some(&schema))
        .unwrap();

    let mut tbl = F1TableRel::new(rel, schema.clone(), opts);
    let mut oracle = TxLogOracle::default();

    // 1. Lazy init on ShadowDisk.
    tbl.ensure_init(&disk, || Ok(alloc_block_on_shadow(&disk)))
        .unwrap();
    let lsn_post_init = disk.current_lsn();
    assert!(tbl.initialized);
    assert!(tbl.tomb.is_some());

    // 2. Insert + multi_insert + speculative insert (confirm + kill) across multiple xids.
    oracle.begin(10);
    let t1 = tbl
        .insert(
            &disk,
            &row_vals(1, 100, "paid", b"small-1"),
            10,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    let multi = tbl
        .multi_insert(
            &disk,
            &[
                row_vals(2, 200, "paid", b"small-2"),
                row_vals(3, 300, "pending", b"small-3"),
                row_vals(4, 400, "refunded", b"small-4"),
            ],
            10,
            1,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    let (t2, t3, t4) = (multi[0], multi[1], multi[2]);

    // Speculative insert confirmed + speculative insert killed.
    let t_spec_ok = tbl
        .speculative_insert(
            &disk,
            &row_vals(5, 500, "paid", b"spec-ok"),
            10,
            2,
            777,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    // Before completion, Dirty snapshot observes speculative token = 777!
    {
        let rv = tbl.fetch_row(&disk, t_spec_ok, true).unwrap().unwrap();
        let (vis, dead, dirty) =
            inserted_visible(&F1Snapshot::Dirty { cur_xid: Some(99) }, &oracle, &rv);
        assert!(vis && !dead);
        assert_eq!(dirty.xmin, 10);
        assert_eq!(dirty.speculative_token, 777);
    }
    assert!(tbl.complete_speculative(&disk, t_spec_ok, true).unwrap());

    let t_spec_kill = tbl
        .speculative_insert(
            &disk,
            &row_vals(6, 600, "dead", b"spec-kill"),
            10,
            2,
            888,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert!(tbl.complete_speculative(&disk, t_spec_kill, false).unwrap());
    oracle.commit(10);

    // 3. Wide OVFDATA row (> 4096 B, fits within vcap) + extra-wide TAIL row (>= vcap pages -> minor 11!).
    oracle.begin(12);
    let ovf_bytes = vec![b'A'; 10_000];
    let t_ovf = tbl
        .insert(
            &disk,
            &row_vals(7, 700, "wide", &ovf_bytes),
            12,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    // Extra-wide row requiring 4 overflow pages (>= vcap 3) -> uses TAIL pages & minor 11 + auto-closes wbuf!
    let tail_bytes = vec![b'Z'; 28_000];
    let t_tail = tbl
        .insert(
            &disk,
            &row_vals(8, 800, "tail", &tail_bytes),
            12,
            1,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    oracle.commit(12);

    // Verify TAIL wbuf carries format == WIDE_ROWS (11) and passes wbuf_verify.
    let dir_after_tail = tbl.dir.as_ref().unwrap();
    let tail_wbuf = dir_after_tail
        .segs
        .iter()
        .find(|s| s.format == SIFT_COL_FORMAT_WIDE_ROWS)
        .expect("TAIL wide row must mark DLTA segment format = WIDE_ROWS (11)");
    let ws = wbuf_verify(&disk, rel, tail_wbuf).unwrap();
    assert!(ws.tail_pages >= 4);

    // Verify wide row bytes read back identically.
    let mut fetch = F1IndexFetch::new();
    let mut slot = F1TupleSlot::new(schema.ncols());
    let snap_all = F1Snapshot::mvcc(1, 100, None, 0);
    assert!(
        fetch
            .fetch_by_tid(&disk, &mut tbl, t_ovf, &snap_all, &oracle, 100, &mut slot)
            .unwrap()
            .found
    );
    assert_eq!(slot.values[3].as_bytes().unwrap(), ovf_bytes.as_slice());
    assert!(
        fetch
            .fetch_by_tid(&disk, &mut tbl, t_tail, &snap_all, &oracle, 100, &mut slot)
            .unwrap()
            .found
    );
    assert_eq!(slot.values[3].as_bytes().unwrap(), tail_bytes.as_slice());

    // 4. HOT update chain (indexed col 0 = id unchanged) + non-HOT update + delete + lock_tuple.
    oracle.begin(15);
    let (ur1, _, t1_v2_opt, idx1) = tbl
        .update(
            &disk,
            t1,
            &row_vals(1, 111, "paid", b"hot-v2"),
            15,
            0,
            None,
            &[0],
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(ur1, TmResult::Ok);
    assert_eq!(idx1, TuUpdateIndexes::None, "HOT update skips index insert");
    let t1_v2 = t1_v2_opt.unwrap();
    oracle.commit(15);

    oracle.begin(16);
    let (ur2, _, t1_v3_opt, idx2) = tbl
        .update(
            &disk,
            t1_v2,
            &row_vals(1, 122, "paid", b"hot-v3"),
            16,
            0,
            None,
            &[0],
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(ur2, TmResult::Ok);
    assert_eq!(idx2, TuUpdateIndexes::None);
    let t1_v3 = t1_v3_opt.unwrap();

    // Non-HOT update on t2 (indexed col 0 changes 2 -> 20).
    let (ur3, _, t2_new_opt, idx3) = tbl
        .update(
            &disk,
            t2,
            &row_vals(20, 220, "paid", b"nonhot"),
            16,
            1,
            None,
            &[0],
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(ur3, TmResult::Ok);
    assert_eq!(idx3, TuUpdateIndexes::All);
    let _t2_new = t2_new_opt.unwrap();

    // Delete t4.
    let (dr, _) = tbl
        .delete(&disk, t4, 16, 2, None, false, &oracle, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    assert_eq!(dr, TmResult::Ok);
    oracle.commit(16);

    // Concurrent uncommitted xid 20 locks t3 and inserts a new row (invisible to xid 18!).
    oracle.begin(20);
    let (lr_ok, _, locked_row) = tbl
        .lock_tuple(
            &disk,
            t3,
            20,
            0,
            LockWaitPolicy::Block,
            false,
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(lr_ok, TmResult::Ok);
    assert_eq!(locked_row.unwrap().vals[0].as_i64(), Some(3));

    // Another xid 21 trying LockWaitSkip gets WouldBlock, LockWaitError gets Serialization error.
    oracle.begin(21);
    let (lr_skip, _, _) = tbl
        .lock_tuple(
            &disk,
            t3,
            21,
            0,
            LockWaitPolicy::Skip,
            false,
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(lr_skip, TmResult::WouldBlock);
    assert!(
        tbl.lock_tuple(
            &disk,
            t3,
            21,
            0,
            LockWaitPolicy::Error,
            false,
            &oracle,
            || Ok(alloc_block_on_shadow(&disk))
        )
        .is_err()
    );

    // Lock with find_last_version traverses HOT chain t1 -> t1_v3!
    let (lr_trav, tmfd_trav, _) = tbl
        .lock_tuple(
            &disk,
            t1,
            21,
            0,
            LockWaitPolicy::Block,
            true,
            &oracle,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    assert_eq!(lr_trav, TmResult::Ok);
    assert!(tmfd_trav.traversed);
    assert_eq!(tmfd_trav.ctid, t1_v3);

    // Aborted xid 22 inserts a row that must never be visible and gets cleaned up on vacuum.
    oracle.begin(22);
    let t_abort = tbl
        .insert(
            &disk,
            &row_vals(999, 999, "aborted", b"ghost"),
            22,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    oracle.abort(22);

    // Uncommitted xid 20 inserts a row invisible to MVCC(xmax=25, running=[20]) but visible to xid 20 itself!
    let t_inprog = tbl
        .insert(
            &disk,
            &row_vals(50, 5000, "open", b"inprog"),
            20,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    let lsn_post_dml = disk.current_lsn();

    // 5. MVCC snapshot visibility checks across concurrent xids!
    let snap_at_15 = F1Snapshot::mvcc(10, 16, None, 0);
    let snap_at_25_run20 = F1Snapshot::mvcc(10, 25, None, 0).with_running(vec![20]);
    let snap_self_20 = F1Snapshot::mvcc(10, 25, Some(20), 1);

    // From root t1: at snap_at_15 sees t1_v2 (amount=111); at snap_at_25_run20 sees t1_v3 (amount=122)!
    assert!(
        fetch
            .fetch_by_tid(&disk, &mut tbl, t1, &snap_at_15, &oracle, 15, &mut slot)
            .unwrap()
            .found
    );
    assert_eq!(slot.tid, t1_v2);
    assert_eq!(slot.values[1].as_i64(), Some(111));

    assert!(
        fetch
            .fetch_by_tid(
                &disk,
                &mut tbl,
                t1,
                &snap_at_25_run20,
                &oracle,
                18,
                &mut slot
            )
            .unwrap()
            .found
    );
    assert_eq!(slot.tid, t1_v3);
    assert_eq!(slot.values[1].as_i64(), Some(122));
    // HotHopsCache recorded the settled hop from t1 -> t1_v3!
    assert_eq!(tbl.hops.get(t1), Some(t1_v3));

    // In-progress row t_inprog: hidden from snap_at_25_run20, visible to snap_self_20!
    let rv_ip = tbl.fetch_row(&disk, t_inprog, true).unwrap().unwrap();
    assert!(!is_visible(
        &snap_at_25_run20,
        &oracle,
        tbl.tomb.as_ref(),
        &rv_ip
    ));
    assert!(is_visible(
        &snap_self_20,
        &oracle,
        tbl.tomb.as_ref(),
        &rv_ip
    ));
    let rv_ab = tbl.fetch_row(&disk, t_abort, true).unwrap().unwrap();
    assert!(!is_visible(
        &snap_self_20,
        &oracle,
        tbl.tomb.as_ref(),
        &rv_ab
    ));

    // 6. Close open wbuf & promote: first under pressure (unfrozen COLV group for xid 20!), then commit xid 20.
    let _ = tbl
        .close_wbuf(&disk, 1, || Ok(alloc_block_on_shadow(&disk)))
        .unwrap();
    let (promoted_cnt, _) = promote_sealed(
        &disk,
        &mut tbl,
        18, // oldest_xid = 18 -> xid 20 is NOT final, so pressure promotes into COLV unfrozen group!
        true, // drop DEAD speculative row
        true, // force_pressure
        &oracle,
        || Ok(alloc_block_on_shadow(&disk)),
    )
    .unwrap();
    assert!(promoted_cnt >= 2);
    let lsn_post_promote = disk.current_lsn();

    // Verify unfrozen COLV group visibility BEFORE committing xid 20:
    // t_inprog is now inside a column group with COLV, STILL invisible to snap_at_25_run20 and visible to snap_self_20!
    let scan_ids = |tbl: &mut F1TableRel, snap: &F1Snapshot| -> Vec<i64> {
        let mut sc = F1TableScan::begin(&disk, tbl, snap.clone(), 0, u32::MAX).unwrap();
        let mut sl = F1TupleSlot::new(schema.ncols());
        let mut ids = Vec::new();
        while sc
            .next_slot(ScanDirection::Forward, &oracle, &mut sl)
            .unwrap()
        {
            // Only decode col 0 lazily!
            let v = sl.get_attr(0, sc.gscan_mut()).unwrap().as_i64().unwrap();
            assert_eq!(sl.nvalid, 1, "lazy slot must decode only requested column");
            ids.push(v);
        }
        ids.sort_unstable();
        ids
    };
    let ids_run20 = scan_ids(&mut tbl, &snap_at_25_run20);
    assert!(
        !ids_run20.contains(&50),
        "uncommitted xid 20 hidden in COLV group"
    );
    assert!(
        !ids_run20.contains(&999),
        "aborted xid 22 hidden in COLV group"
    );
    assert!(!ids_run20.contains(&4), "deleted row 4 hidden");
    assert_eq!(ids_run20, vec![1, 3, 5, 7, 8, 20]);

    let ids_self20 = scan_ids(&mut tbl, &snap_self_20);
    assert!(
        ids_self20.contains(&50),
        "xid 20 sees its own row in COLV group"
    );

    // 7. GroupScan backward, Parallel scan, TID-range scan, Bitmap scan, TABLESAMPLE, ANALYZE, Index build!
    oracle.commit(20);
    oracle.commit(21);
    let snap_final = F1Snapshot::mvcc(30, 50, None, 0);

    // Forward & backward GroupScan parity.
    {
        let dir_snap = tbl.dir.clone().unwrap();
        let mut gs = F1GroupScan::begin(
            &disk,
            rel,
            schema.clone(),
            &dir_snap,
            tbl.tomb.clone(),
            0,
            u32::MAX,
        )
        .unwrap();
        let mut fwd = Vec::new();
        while let Some(r) = gs.next_row(&snap_final, &oracle).unwrap() {
            fwd.push(r.tid);
        }
        gs.seek_end();
        let mut bwd = Vec::new();
        while let Some(r) = gs.prev_row(&snap_final, &oracle).unwrap() {
            bwd.push(r.tid);
        }
        bwd.reverse();
        assert_eq!(fwd, bwd, "backward GroupScan must mirror forward order");
    }

    // Parallel scan across all superblocks.
    let nv = tbl.nvblocks(&disk).unwrap();
    let pstate = F1ParallelScanState::new(nv);
    let par_rows =
        F1TableScan::collect_parallel(&disk, &mut tbl, &snap_final, &oracle, &pstate).unwrap();
    assert_eq!(par_rows.len(), 7); // ids: 1, 3, 5, 7, 8, 20, 50

    // TID-range scan.
    {
        let mut tr = F1TableScan::begin(&disk, &mut tbl, snap_final.clone(), 0, u32::MAX).unwrap();
        tr.set_tid_range(t3, t3);
        let mut sl = F1TupleSlot::new(schema.ncols());
        assert!(
            tr.next_slot(ScanDirection::Forward, &oracle, &mut sl)
                .unwrap()
        );
        assert_eq!(sl.tid, t3);
        assert!(
            !tr.next_slot(ScanDirection::Forward, &oracle, &mut sl)
                .unwrap()
        );
    }

    // Bitmap scan for t3's vblock.
    {
        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
        let b = usize::from(sift_key_offset(t3) - 1);
        mask[b / 64] |= 1u64 << (b % 64);
        let mut bm = F1BitmapScan::default();
        let bm_rows = bm
            .execute(
                &disk,
                &mut tbl,
                &[BitmapBlockEntry {
                    vblock: sift_key_block(t3),
                    offmask: mask,
                    lossy: false,
                }],
                &snap_final,
                &oracle,
            )
            .unwrap();
        assert_eq!(bm_rows.len(), 1);
        assert_eq!(bm_rows[0].tid, t3);
        assert_eq!(bm.exact_pages, 1);
    }

    // TABLESAMPLE (100% Bernoulli returns all 7 live rows) & ANALYZE sampling & Index build range scan.
    let sampled = sample_scan(
        &disk,
        &mut tbl,
        &snap_final,
        &oracle,
        SampleMethod::Bernoulli,
        100.0,
        42,
    )
    .unwrap();
    assert_eq!(sampled.len(), 7);

    let ana = analyze_sample(&disk, &mut tbl, 30, 5, 99, &oracle).unwrap();
    assert_eq!(ana.live_rows, 7);
    assert_eq!(ana.sampled_rows.len(), 5);
    assert!(ana.dead_rows >= 4);

    let mut indexed_tids = Vec::new();
    let idx_cnt = index_build_range_scan(&disk, &mut tbl, 0, u32::MAX, 30, &oracle, |tid, _r| {
        indexed_tids.push(tid);
        Ok(())
    })
    .unwrap();
    assert_eq!(idx_cnt, 7);
    // Index entry for HOT-updated row t1_v3 points to HOT root t1!
    assert!(indexed_tids.contains(&t1));

    // 8. Safety invariant: freeze_groups MUST NOT freeze an unfrozen group while an aborted
    //    row (`t_abort`, xid 22) still has its Live1 bit set!
    let frozen_before_vac = freeze_groups(&disk, &mut tbl, 30, &oracle, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    assert_eq!(
        frozen_before_vac, 0,
        "must not freeze unfrozen group with live aborted row before VACUUM clears its Live1 bit"
    );

    // VACUUM clears dead & aborted Live1 bits, then freezes the unfrozen group!
    let vrep = vacuum_table(&disk, &mut tbl, 30, &oracle, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    assert!(vrep.dead_group_rows >= 4);
    assert!(
        vrep.frozen_groups >= 1,
        "VACUUM must freeze group after clearing aborted row"
    );
    assert!(vrep.tombs_after < vrep.tombs_before);

    // Also test standalone freeze_groups on a clean unfrozen group (committed xid, no aborted rows).
    oracle.begin(35);
    let t_clean = tbl
        .insert(
            &disk,
            &row_vals(60, 600, "paid", b"clean-unfrozen"),
            35,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk)),
        )
        .unwrap();
    let _ = tbl
        .close_wbuf(&disk, 1, || Ok(alloc_block_on_shadow(&disk)))
        .unwrap();
    let (p_unfrozen, _) = promote_sealed(&disk, &mut tbl, 30, false, true, &oracle, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    assert_eq!(p_unfrozen, 1);
    oracle.commit(35);
    let frozen_standalone = freeze_groups(&disk, &mut tbl, 40, &oracle, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();
    assert_eq!(frozen_standalone, 1);
    assert!(F1IndexFetch::tid_valid(&disk, &mut tbl, t_clean).unwrap());

    // Merge remaining immutable segments if > 1.
    let _ = merge_step(&disk, &mut tbl, 40, &oracle, || {
        Ok(alloc_block_on_shadow(&disk))
    })
    .unwrap();

    // After vacuum + tombstone compaction, HOT lookup from root t1 still finds t1_v3 via frozen hop!
    let (reached, _) = chain_skip(
        &snap_final,
        &oracle,
        tbl.tomb.as_ref(),
        Some(&mut tbl.hops),
        t1,
        40,
    );
    assert_eq!(reached, t1_v3);

    // Full verify_f1_table passes!
    let verify_rep = verify_f1_table(&disk, rel, &schema).unwrap();
    assert!(verify_rep.immutable_segments >= 1);
    assert_eq!(verify_rep.unfrozen_segments, 0);
    assert_eq!(verify_rep.tomb_segments, 1);
    assert_eq!(verify_rep.live_rows, 8);

    // 9. Crash-at-LSN recovery across EVERY milestone LSN on ShadowDisk!
    let lsn_final = disk.current_lsn();
    let check_lsns: HashSet<u64> = [lsn_post_init, lsn_post_dml, lsn_post_promote, lsn_final]
        .into_iter()
        .collect();
    for lsn in check_lsns {
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        let _refs = verify_store(&crashed, rel).unwrap();
        let _vr = verify_f1_table(&crashed, rel, &schema).unwrap();
        let mut rec_tbl = F1TableRel::new(rel, schema.clone(), F1TableOptions::default());
        rec_tbl.refresh_full(&crashed).unwrap();
        assert!(rec_tbl.initialized);
    }

    // Also verify `wide_rows = off` rejects tail rows cleanly!
    let mut no_wide_opts = F1TableOptions::default();
    no_wide_opts.wbuf_min_kb_override = Some(24);
    no_wide_opts
        .set_option("write_buffer_limit", "24kB", Some(&schema))
        .unwrap();
    no_wide_opts
        .set_option("wide_rows", "off", Some(&schema))
        .unwrap();
    let (disk2, rel2) = init_table_disk();
    let mut tbl2 = F1TableRel::new(rel2, schema, no_wide_opts);
    let err = tbl2
        .insert(
            &disk2,
            &row_vals(1, 1, "x", &vec![b'Q'; 28_000]),
            1,
            0,
            false,
            || Ok(alloc_block_on_shadow(&disk2)),
        )
        .unwrap_err();
    assert!(matches!(err, sift_host::SiftError::Limit { .. }));
    let _ = ColRow::new(0, Vec::new());
}
