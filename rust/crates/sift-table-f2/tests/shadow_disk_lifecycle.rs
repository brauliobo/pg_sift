#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Full `ShadowDisk` Format 2 `sift_table` lifecycle, `RPK2` v2 point fetch,
//! vectorized MVCC, `col_delta` watch/mapcache/EPQ, online schema evolution
//! (`F2ColMap`), wide blobs, scans/GCache/lazy slot, VM/leases/recycle,
//! `VACUUM` + `FREEZE`, crash-at-LSN recovery, and F1→F2 `upgrade_table`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sift_f2_fsm::FsmHorizons;
use sift_f2_l0::{
    Cell, FROZEN_XID, MvccSnapshot, PendDelIndex, PendDelRec, StaticXidOracle, pack_tid, tid_block,
};
use sift_f2_manifest::ColDeltaPrune;
use sift_granule::ColKind;
use sift_host::{RelHandle, ShadowDisk, SiftError};
use sift_table_f2::{
    ChainCache, ColDeltaLog, ColDeltaVerdict, ColDeltaWatch, ColMapMode, DeclaredPathSet,
    F2_HIDDEN_OPTION_NAMES, F2_OPTION_NAMES, F2ColMap, F2TableOptions, F2TableRel, GranuleVisInput,
    OrphanPrep, ParallelScanCoord, PendDelLog, RecordingSsiHook, SIFT_COLTAG_WIDE_RAW,
    SIFT_VM_ALL_FROZEN, SIFT_VM_ALL_VISIBLE, ScanMode, SiftTblVis, SnapshotKind,
    SourceFormatStatus, SourceTableScan, SpecProbe, TableColSpec, TmResult, UpdateOutcome,
    UpgradeState, VacuumParams, VmBitmap, VmVacuumInput, VmVacuumPass, VmWalKind, VmWalRecord,
    build_row_pack_with_share, check_set_option, epq_modify_verdict, estimate_table_cost,
    fk_recheck_row, guard_publication, option_default, option_known, read_row_pack_block,
    row_dead_to_all, row_state_result, row_version_with_deltas, upgrade_table, vacuum_table,
    verify_row_pack,
};

fn base_schema() -> Vec<TableColSpec> {
    vec![
        TableColSpec::new(1, "id", ColKind::Int),
        TableColSpec::new(2, "score", ColKind::Int).with_scale(2),
        TableColSpec::new(3, "note", ColKind::Str),
    ]
}

#[test]
fn full_shadow_disk_f2_table_lifecycle_and_crash_recovery() {
    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    let mut horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    oracle.commit(11);
    oracle.commit(12);
    oracle.abort(13);

    let mut tbl = F2TableRel::create_on_shadow_disk(&disk, 42, "orders", base_schema()).unwrap();
    disk.assert_strict_conservation();

    // 1. Bulk insert 100 rows (cold-tier PHD2 + GRN2 + SEC_TID_HASH + RPK2 v2).
    let bulk_rows: Vec<Vec<Cell>> = (0..100)
        .map(|i| {
            vec![
                Cell::int(i),
                Cell::int(i * 100), // scale=2 -> i.00
                Cell::str_val(&format!("row-{i}")),
            ]
        })
        .collect();
    let (bulk_gen, tids) = tbl.bulk_insert(bulk_rows, 10, 0, false, &horizons).unwrap();
    assert!(bulk_gen > 0);
    assert_eq!(tids.len(), 100);
    assert!(tbl.parts[&bulk_gen].has_row_pack);
    disk.assert_strict_conservation();

    // 2. Point fetch via SEC_TID_HASH + RPK2 v2 + GCache verification.
    let snap_after_10 = MvccSnapshot::at(20);
    let row7 = tbl
        .point_fetch(tids[7], SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(row7[0], Cell::int(7));
    assert_eq!(row7[1], Cell::int(700));
    assert_eq!(row7[2], Cell::str_val("row-7"));
    assert_eq!(tbl.gcache.rpack_misses, 1);

    // Second fetch in the same 64-row block must hit GCache RPK2 block!
    let row8 = tbl
        .point_fetch(tids[8], SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(row8[0], Cell::int(8));
    assert_eq!(tbl.gcache.rpack_hits, 1);

    // 3. In-place col_delta UPDATE on non-protected column, flush to CDLT/CDDR, verify watch + EPQ + FK.
    tbl.protected_attrs.insert(1); // id is sort key / protected
    let upd_out = tbl
        .update(
            tids[7],
            vec![Cell::int(7), Cell::int(9999), Cell::str_val("updated-7")],
            11,
            0,
            1,
            &snap_after_10,
            &oracle,
        )
        .unwrap();
    assert_eq!(upd_out, UpdateOutcome::ColDelta { tid: tids[7] });
    tbl.locks.end_xact(11, true);
    let _ = tbl.flush_stage(&horizons).unwrap();
    disk.assert_strict_conservation();

    // Verify MVCC snapshot isolation: snapshot before xid 11 sees old value; snapshot after 11 sees new value!
    let snap_before_11 = MvccSnapshot::at(11);
    let old_view = tbl
        .point_fetch(tids[7], SnapshotKind::Mvcc, &snap_before_11, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(old_view[1], Cell::int(700));
    assert_eq!(old_view[2], Cell::str_val("row-7"));

    let new_view = tbl
        .point_fetch(tids[7], SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(new_view[1], Cell::int(9999));
    assert_eq!(new_view[2], Cell::str_val("updated-7"));

    // Verify incremental ColDeltaWatch, EPQ verdict, and FK recheck on the persisted chain.
    let pid = tbl.default_part_id();
    let anchor = tbl.col_delta_anchors[&pid];
    let watch0 = ColDeltaWatch::default();
    let r1 = watch0
        .read_incremental(
            &disk,
            RelHandle::null(),
            pid,
            1,
            &anchor,
            &ColDeltaPrune::default(),
        )
        .unwrap();
    assert!(!r1.incremental);
    assert!(!r1.new_pages.is_empty());
    let r2 = r1
        .new_watch
        .read_incremental(
            &disk,
            RelHandle::null(),
            pid,
            1,
            &anchor,
            &ColDeltaPrune::default(),
        )
        .unwrap();
    assert!(r2.incremental);
    assert!(r2.new_pages.is_empty());

    let chain = tbl.read_col_delta_chain(pid).unwrap().unwrap();
    assert_eq!(
        epq_modify_verdict(&chain, tids[7], 15, 0, &snap_before_11, &oracle),
        ColDeltaVerdict::Updated { xmax: 11, cmax: 1 }
    );
    assert_eq!(
        fk_recheck_row(&chain, tids[7], &[2], &oracle),
        sift_table_f2::FkRecheckOutcome::KeyModified { writer_xid: 11 }
    );
    assert_eq!(
        fk_recheck_row(&chain, tids[7], &[1], &oracle),
        sift_table_f2::FkRecheckOutcome::KeyUnchanged
    );

    // 4. Protected-attr UPDATE routes to RowMove (delete old + insert new).
    let move_out = tbl
        .update(
            tids[9],
            vec![Cell::int(900), Cell::int(900), Cell::str_val("moved-9")],
            12,
            0,
            1,
            &snap_after_10,
            &oracle,
        )
        .unwrap();
    let moved_new_tid = match move_out {
        UpdateOutcome::RowMove { old_tid, new_tid } => {
            assert_eq!(old_tid, tids[9]);
            assert_ne!(new_tid, tids[9]);
            new_tid
        }
        other => panic!("expected RowMove, got {other:?}"),
    };
    tbl.locks.end_xact(12, true);
    let _ = tbl.flush_stage(&horizons).unwrap();
    assert!(
        tbl.point_fetch(tids[9], SnapshotKind::Mvcc, &snap_after_10, &oracle)
            .unwrap()
            .is_none()
    );
    let moved_row = tbl
        .point_fetch(moved_new_tid, SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(moved_row[0], Cell::int(900));

    // 5. Capture LSN before DELETE & online schema evolution for crash-at-LSN recovery test.
    let safe_lsn = disk.current_lsn();

    // 6. DELETE rows 0..5, then run online schema evolution (`F2ColMap`):
    //    - ADD COLUMN region DEFAULT 'us-east' (Missing)
    //    - ALTER COLUMN score scale 2 -> 4 (WidenN64: 9999 -> 999900)
    //    - DROP COLUMN note
    for &t in &tids[0..5] {
        let (res, _) = tbl.delete(t, 12, 0, 2, &oracle).unwrap();
        assert_eq!(res, TmResult::Ok);
    }
    tbl.locks.end_xact(12, true);

    tbl.add_column(
        TableColSpec::new(4, "region", ColKind::Str).with_default(Cell::str_val("us-east")),
    )
    .unwrap();
    tbl.alter_column_type(2, ColKind::Int, 4).unwrap();
    tbl.drop_column(3).unwrap();

    // Read row 8 through F2ColMap without rewriting old parts!
    let evolved8 = tbl
        .point_fetch(tids[8], SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(evolved8[0], Cell::int(8));
    assert_eq!(evolved8[1], Cell::int(800 * 100)); // WidenN64 10^(4-2)
    assert!(evolved8[2].isnull); // dropped column
    assert_eq!(evolved8[3], Cell::str_val("us-east")); // Missing fast default

    // 7. Release writer lease so vblocks are closed (V1), then VACUUM FREEZE!
    if let Some(slot) = tbl.tid_pool.lease_slot {
        tbl.leases.release(Some(slot), tbl.tid_pool.backend_id);
        tbl.tid_pool.lease_slot = None;
    }
    horizons.horizon_xid = 50;
    horizons.next_xid = 50;
    let vac_rep = vacuum_table(
        &mut tbl,
        &VacuumParams {
            oldest_fxid: 50,
            freeze_fxid: 50,
            freeze: true,
            fold_col_deltas: true,
            skip_indexes: false,
        },
        &horizons,
        &oracle,
    )
    .unwrap();
    assert!(vac_rep.dead_tids_reaped >= 6); // 5 deletes + 1 moved old row
    assert!(vac_rep.parts_rewritten >= 1);
    assert!(vac_rep.deltas_folded >= 1);
    assert!(vac_rep.frozen_parts >= 1);
    assert!(vac_rep.vm_report.marked_visible >= 1);
    assert!(vac_rep.vm_report.marked_frozen >= 1);
    disk.assert_strict_conservation();

    // After folding deltas + rewriting, scanning returns 95 surviving rows (100 - 5 deleted).
    let scanned = tbl
        .scan(
            &ScanMode::Sequential,
            &[],
            SnapshotKind::Mvcc,
            &MvccSnapshot::at(60),
            &oracle,
        )
        .unwrap();
    assert_eq!(scanned.len(), 95);

    // 8. Crash-at-LSN recovery: clone ShadowDisk at `safe_lsn` and reopen cleanly!
    let crashed = disk.clone_at_lsn(safe_lsn).unwrap();
    crashed.assert_strict_conservation();
    let mut reopened =
        F2TableRel::reopen_on_shadow_disk(&crashed, 42, "orders", base_schema()).unwrap();
    let rec_row7 = reopened
        .point_fetch(tids[7], SnapshotKind::Mvcc, &snap_after_10, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(rec_row7[0], Cell::int(7));
    assert_eq!(rec_row7[1], Cell::int(9999));
    assert_eq!(rec_row7[2], Cell::str_val("updated-7"));
}

#[test]
fn wide_blobs_speculative_insert_scans_and_options() {
    let disk = ShadowDisk::new();
    let horizons = FsmHorizons {
        horizon_xid: 50,
        next_xid: 50,
        ..FsmHorizons::default()
    };
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);

    // Verify all 13 F2 + 13 F1-compat options & defaults.
    assert_eq!(F2_OPTION_NAMES.len(), 13);
    assert_eq!(F2_HIDDEN_OPTION_NAMES.len(), 13);
    let mut opts = F2TableOptions::default();
    for name in F2_OPTION_NAMES {
        assert!(option_known(name));
    }
    for name in F2_HIDDEN_OPTION_NAMES {
        assert!(option_known(name));
        let out = check_set_option("t", name, "on", false)
            .or_else(|_| check_set_option("t", name, "16", false));
        assert!(out.unwrap().is_f1_compat);
    }
    let _ = opts.set_option("t", "compression", "lz4", false).unwrap();
    let _ = opts
        .set_option("t", "dead_rewrite_pct", "35", false)
        .unwrap();
    assert_eq!(opts.dead_rewrite_pct, 35);
    opts.reset_option("dead_rewrite_pct").unwrap();
    assert_eq!(opts.dead_rewrite_pct, 20);
    assert_eq!(
        option_default("dead_rewrite_pct", 25, true).cluster_setting,
        Some("sift.dead_rewrite_pct")
    );
    assert!(guard_publication(true, false).is_err());
    assert!(guard_publication(true, true).is_ok());

    // Declared JSONB paths + F2ColMap Recast check.
    let mut col_lookup = HashMap::new();
    col_lookup.insert("payload".to_owned(), 2i16);
    let mut path_set =
        DeclaredPathSet::parse("payload.user.id:int, payload.tags[]:text", &col_lookup).unwrap();
    assert_eq!(path_set.paths.len(), 2);
    path_set.mark_part_ready(7);
    assert!(path_set.all_parts_ready(&[7]));
    assert!(!path_set.all_parts_ready(&[7, 8]));

    let old_ids = vec![
        sift_table_f2::F2ColIdentity::base(1, ColKind::Int),
        sift_table_f2::F2ColIdentity::base(2, ColKind::Str),
    ];
    let cur_specs = vec![
        TableColSpec::new(1, "id", ColKind::F8),
        TableColSpec::new(2, "n", ColKind::Int),
    ];
    let cmap = F2ColMap::build(&cur_specs, &old_ids, None).unwrap();
    assert_eq!(cmap.mode, vec![ColMapMode::Recast, ColMapMode::Recast]);
    assert_eq!(
        cmap.map_cell(0, Some(&Cell::int(42))).unwrap(),
        Cell::f8(42.0)
    );
    assert_eq!(
        cmap.map_cell(1, Some(&Cell::str_val("123"))).unwrap(),
        Cell::int(123)
    );

    // Wide blob spill (> 16 KiB incompressible random-ish data -> FSM extents) + inline LZ4 blob.
    let schema = vec![
        TableColSpec::new(1, "id", ColKind::Int),
        TableColSpec::new(2, "blob", ColKind::Str),
    ];
    let mut tbl = F2TableRel::create_on_shadow_disk(&disk, 99, "blobs", schema).unwrap();
    let compressible_wide = vec![b'A'; 32 * 1024];
    // Deterministic high-entropy payload so LZ4 does not compress it below 16 KiB -> forces extent spill!
    let mut ext_wide = Vec::with_capacity(28 * 1024);
    let mut rng = 0x1234_5678_9ABC_DEF0_u64;
    for _ in 0..(28 * 1024) {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ext_wide.push((rng >> 56) as u8);
    }

    let mut c1 = Cell::bytes(compressible_wide.clone());
    c1.tag = SIFT_COLTAG_WIDE_RAW;
    let mut c2 = Cell::bytes(ext_wide.clone());
    c2.tag = SIFT_COLTAG_WIDE_RAW;
    let (_, tids) = tbl
        .bulk_insert(
            vec![
                vec![Cell::int(1), c1],
                vec![Cell::int(2), c2],
                vec![Cell::int(3), Cell::str_val("short")],
            ],
            10,
            0,
            true,
            &horizons,
        )
        .unwrap();
    disk.assert_strict_conservation();

    let snap = MvccSnapshot::at(20);
    let r1 = tbl
        .point_fetch(tids[0], SnapshotKind::Mvcc, &snap, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(r1[1].s, compressible_wide);
    let r2 = tbl
        .point_fetch(tids[1], SnapshotKind::Mvcc, &snap, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(r2[1].s, ext_wide);

    // Speculative insert handshake: in-flight -> dirty probe sets NEED_FLUSH -> finish returns true!
    let spec_tid = tbl
        .speculative_insert_begin(vec![Cell::int(4), Cell::str_val("spec")], 15, 0, 777)
        .unwrap();
    assert_eq!(
        tbl.probe_staged(spec_tid, &oracle),
        SpecProbe::Active {
            xmin: 15,
            token: 777
        }
    );
    assert!(tbl.speculative_insert_finish(spec_tid, true));
    let _ = tbl.flush_stage(&horizons).unwrap();
    assert_eq!(tbl.probe_staged(spec_tid, &oracle), SpecProbe::None);

    // Scan modes: TidRange, Bitmap, TableSample, ParallelScanCoord, CostHook.
    let tid_range_rows = tbl
        .scan(
            &ScanMode::TidRange {
                min_tid: tids[0],
                max_tid: tids[1],
            },
            &[],
            SnapshotKind::Any,
            &snap,
            &oracle,
        )
        .unwrap();
    assert_eq!(tid_range_rows.len(), 2);

    let bitmap_rows = tbl
        .scan(
            &ScanMode::Bitmap {
                vblocks: vec![tid_block(tids[0])],
            },
            &[],
            SnapshotKind::Any,
            &snap,
            &oracle,
        )
        .unwrap();
    assert!(bitmap_rows.len() >= 3);

    let coord = ParallelScanCoord::new(3);
    assert_eq!(coord.claim_next(), Some(0));
    assert_eq!(coord.claim_next(), Some(1));
    assert_eq!(coord.claim_next(), Some(2));
    assert_eq!(coord.claim_next(), None);
    coord.reinitialize();
    assert_eq!(coord.claim_next(), Some(0));

    let rp_cost = estimate_table_cost(100, 10_000.0, 2, 10, 0.9, true, true);
    let col_cost = estimate_table_cost(100, 10_000.0, 2, 10, 0.9, false, true);
    assert!(rp_cost.total_cost < col_cost.total_cost);
}

#[test]
fn mvcc_bm25_filter_page_vm_recycle_rpk2_tamper_and_f1_upgrade() {
    let disk = ShadowDisk::new();
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    oracle.abort(11);
    oracle.commit(12);

    // Vectorized MVCC + SSI + BM25 filter_page + ChainCache + RowState.
    let tids = vec![
        pack_tid(5, 1),
        pack_tid(5, 2),
        pack_tid(5, 3),
        pack_tid(5, 4),
    ];
    let xmins = vec![10, 11, 12, 15]; // committed, aborted, committed, in-progress
    let cmins = vec![0, 0, 0, 0];
    let pdel = PendDelIndex::build(&[tids[2]]);
    let g_in = GranuleVisInput {
        granule_id: 0,
        nrows: 4,
        all_frozen: false,
        single_xact: None,
        tids: &tids,
        xmins: &xmins,
        cmins: &cmins,
        delvec: None,
    };
    let snap = MvccSnapshot::at(20);
    let mut vis = SiftTblVis::new(1, SnapshotKind::Mvcc, snap.clone(), true);
    let mut ssi = RecordingSsiHook::default();
    vis.predicate_scan(&mut ssi);
    assert_eq!(ssi.rel_locks, vec![1]);

    let mut sel = Vec::new();
    let n_ins = vis.vis_inserts(&g_in, &oracle, &mut sel);
    assert_eq!(n_ins, 2); // rows 0 and 2
    assert_eq!(vis.vis_failed_inserts(&g_in, &sel, &oracle), 1); // row 1 aborted
    let n_live = vis.vis_deletes(&g_in, Some(&pdel), &oracle, &mut sel);
    assert_eq!(n_live, 1); // only row 0 survives pdel on row 2
    assert!(vis.vis_point(&g_in, 0, Some(&pdel), &oracle, &mut ssi, None));
    assert!(!ssi.tuple_locks.is_empty());

    // BM25 filter_page over vblock 5 offsets 1..=4.
    let mut offmask = [0u64; 1];
    for off in 1..=4u64 {
        offmask[0] |= 1u64 << off;
    }
    let kept = vis.filter_page(5, &mut offmask, Some(&pdel), &oracle, |tid| {
        tids.iter()
            .position(|&t| t == tid)
            .map(|i| (xmins[i], cmins[i], None))
    });
    assert_eq!(kept, 1);
    assert_eq!(offmask[0], 1u64 << 1);

    // ChainCache & RowState helpers.
    let mut ccache = ChainCache::new(4);
    let plog = PendDelLog::build(1, 1, 10, 1, vec![PendDelRec::plain(tids[2], 12, 0)]);
    let cached = ccache.put_pdel(plog);
    assert!(cached.newest_of(tids[2]).is_some());
    assert!(ccache.get_pdel(1, 1, 10, 1).is_some());
    let clog = ColDeltaLog::from_chain(1, 3, &sift_f2_manifest::ColDeltaChain::default());
    let _ = ccache.put_col_delta(clog, 1);
    assert!(ccache.get_col_delta(1, 3).is_some());

    let rs = sift_table_f2::SiftRowState {
        found: true,
        xmin: 10,
        cmin: 0,
        xmax: 12,
        cmax: 0,
        has_succ: false,
        succ: 0,
        part_id: 0,
    };
    let (tm, _) = row_state_result(&rs, 20, 0, tids[0], &oracle);
    assert_eq!(tm, TmResult::Deleted);
    assert_eq!(row_dead_to_all(&rs, 50, &oracle), Some(12));
    let rs2 = row_version_with_deltas(rs, &[(12, 1)], &snap, &oracle);
    assert_eq!(rs2.xmin, 12);

    // VM WAL record round-trip + VblockRecycler empty-vblock reuse.
    let mut vm = VmBitmap::new();
    let wal = VmWalRecord {
        kind: VmWalKind::SetRange,
        bits: SIFT_VM_ALL_VISIBLE | SIFT_VM_ALL_FROZEN,
        lo: 0,
        hi: 3,
        horizon_xid: 10,
    };
    let dec = VmWalRecord::decode(&wal.encode()).unwrap();
    dec.replay(&mut vm);
    assert!(vm.is_all_frozen(2));
    assert_eq!(vm.all_visible_count, 4);

    let leases = sift_table_f2::VmLeaseTable::new(4);
    let orphans = sift_table_f2::OrphanTracker::new();
    let recycler = sift_table_f2::VblockRecycler::new();
    let mut vblock_max_xmin = BTreeMap::new();
    vblock_max_xmin.insert(2u32, 10u64); // vblocks 0, 1, 3 are completely empty!
    let vm_in = VmVacuumInput {
        rel_id: 7,
        reserved_vblocks: 4,
        oldest_fxid: 50,
        freeze_fxid: 50,
        slab_vblocks: BTreeSet::new(),
        dirty_del_vblocks: BTreeSet::new(),
        col_delta_vblocks: BTreeSet::new(),
        vblock_max_xmin,
    };
    let rep = VmVacuumPass::run(&vm_in, &leases, &orphans, &recycler, &mut vm, true);
    assert_eq!(rep.recycled_vblocks, 3);
    let popped = recycler.pop(2, 1).unwrap();
    assert_eq!(popped.start_vblock, 0);
    assert_eq!(popped.count, 2);
    recycler.confirm(popped.resv_token);

    let prep = OrphanPrep::build(4, &[pack_tid(2, 1)], &[pack_tid(2, 9)]);
    assert!(prep.should_reap(pack_tid(0, 1))); // empty gap vblock 0
    assert!(prep.should_reap(pack_tid(2, 9))); // explicit dead TID
    assert!(!prep.should_reap(pack_tid(2, 1))); // live TID

    // RPK2 v2 CRC32C tamper detection.
    let spec = sift_f2_l0::PartSpec::simple(vec![ColKind::Int, ColKind::Str], Vec::new());
    let mut rb = sift_f2_l0::RowBuf::new(&spec);
    for i in 0..80 {
        rb.add_row(
            pack_tid(0, (i + 1) as u16),
            FROZEN_XID,
            0,
            0,
            sift_f2_l0::KeyBound::ZERO,
            &[Cell::int(i), Cell::str_val(&format!("v-{i}"))],
            None,
        )
        .unwrap();
    }
    let mut rpack = build_row_pack_with_share(&disk, &rb, 0, 100)
        .unwrap()
        .unwrap();
    verify_row_pack(&disk, &rpack, 80).unwrap();
    let blk1 = read_row_pack_block(&disk, &rpack, 1).unwrap();
    assert_eq!(blk1.nrows, 16);
    // Corrupt a payload byte inside block 0 -> CRC32C must catch it!
    let hdr = sift_table_f2::SiftRowPackHdr::decode(&rpack).unwrap();
    let corrupt_at = hdr.data_off as usize;
    rpack[corrupt_at] ^= 0xFF;
    assert!(verify_row_pack(&disk, &rpack, 80).is_err());

    // F1 -> F2 neutral `upgrade_table` state machine (zero sift-f1-* imports!).
    struct MockF1Source {
        status: SourceFormatStatus,
        rows: Vec<(Vec<Cell>, u32, u32)>,
        pos: usize,
    }
    impl SourceTableScan for MockF1Source {
        fn format_status(&self) -> SourceFormatStatus {
            self.status
        }
        fn rel_name(&self) -> &str {
            "legacy_events"
        }
        fn schema(&self) -> Vec<TableColSpec> {
            base_schema()
        }
        fn next_live_row(&mut self) -> Result<Option<(Vec<Cell>, u32, u32)>, SiftError> {
            if self.pos >= self.rows.len() {
                return Ok(None);
            }
            let r = self.rows[self.pos].clone();
            self.pos += 1;
            Ok(Some(r))
        }
    }

    let upgrade_disk = ShadowDisk::new();
    let horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };
    let mut target =
        F2TableRel::create_on_shadow_disk(&upgrade_disk, 55, "legacy_events", base_schema())
            .unwrap();
    let mut f1_src = MockF1Source {
        status: SourceFormatStatus::Format1,
        rows: (0..25)
            .map(|i| {
                (
                    vec![Cell::int(i), Cell::int(i * 10), Cell::str_val("f1")],
                    10,
                    0,
                )
            })
            .collect(),
        pos: 0,
    };
    let up = upgrade_table(&mut f1_src, &mut target, 10, &horizons).unwrap();
    assert_eq!(up.state, UpgradeState::Swapped);
    assert!(up.upgraded);
    assert_eq!(up.rows_copied, 25);
    upgrade_disk.assert_strict_conservation();

    let mut already_f2 = MockF1Source {
        status: SourceFormatStatus::Format2,
        rows: Vec::new(),
        pos: 0,
    };
    let up2 = upgrade_table(&mut already_f2, &mut target, 10, &horizons).unwrap();
    assert_eq!(up2.state, UpgradeState::AlreadyFormat2);
    assert!(!up2.upgraded);
}
