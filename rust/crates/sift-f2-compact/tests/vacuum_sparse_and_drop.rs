#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Vacuum, L0 -> L1 sealing, VM all-visible capture, sparse VACUUM
//! (`SEC_TID_HASH` probing + rewrite), retention `drop_parts_before`, and
//! safe `drop_partition` lifecycle tests on `ShadowDisk` verifying zero leaked
//! or overlapping blocks via `check_manifest`.

use sift_f2_compact::{
    CompactCut, SIFT_VM_ALL_VISIBLE_BITS, VacuumMode, VmDirtySet, drop_cutoff_units,
    drop_partition, drop_partition_skippable, drop_time_dirty, execute_drop_parts_before,
    plan_drop, plan_partition_vacuum, run_vacuum, seal_l0_to_l1, settle_or_seal_parts,
    sparse_collect, sparse_granule_hits, sparse_probe_tid_hash, sparse_range, sparse_too_dense,
    sparse_vacuum_rewrite, vm_blk_bit, write_rowbuf_as_part,
};
use sift_f2_fsm::FsmHorizons;
use sift_f2_l0::{
    Cell, DelVec, DvMark, FROZEN_XID, FsmL0Store, L0GcReq, L0GroupCommit, L0ShardShm, PartSpec,
    RowBuf, StaticXidOracle, dir_create, dir_read, encode_batches, pack_tid, shard_apply_batch,
    tid_block_bit, write_dv_stream,
};
use sift_f2_manifest::{
    CheckOptions, ManifestEdit, ManifestEngine, SIFT_CDLA_DIRTY_TIME0, SIFT_PART_EXT_EXPIRED,
    SIFT_PART_FLAG_ALL_VISIBLE, SiftColDeltaAnchor, SiftPartDesc, ZERO_BOUND, check_manifest,
    read_partlist,
};
use sift_f2_part::open_part;
use sift_f2_wire::caps::{SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SiftAmKind};
use sift_f2_wire::tags::SIFT_PART_FLAG_DV_SETTLED;
use sift_granule::ColKind;
use sift_host::{RelHandle, ShadowDisk};

fn init_disk() -> (ShadowDisk, RelHandle, FsmHorizons) {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let _ = engine
        .init_relation(
            SiftAmKind::Col,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_PART_TAIL,
            0,
            1,
            0,
        )
        .unwrap();
    let horizons = FsmHorizons {
        horizon_xid: 10_000,
        next_xid: 20_000,
        ..FsmHorizons::default()
    };
    (disk, rel, horizons)
}

fn time_spec() -> PartSpec {
    let mut spec = PartSpec::simple(vec![ColKind::Int, ColKind::Int], vec![0]);
    spec.time_cols = [Some(1), None];
    spec
}

fn add_part(
    disk: &ShadowDisk,
    rel: RelHandle,
    level: u8,
    rows: &[(i64, i64, u64, u32)],
    spec: &PartSpec,
    horizons: &FsmHorizons,
) -> SiftPartDesc {
    let engine = ManifestEngine::on_shadow_disk(disk, rel);
    let mut rb = RowBuf::new(spec);
    for &(k, ts, tid, xmin) in rows {
        let cells = vec![Cell::int(k), Cell::int(ts)];
        rb.add_row(tid, xmin, 0, 0, spec.row_key(&cells, tid), &cells, None)
            .unwrap();
    }
    rb.sort(spec);
    let gen_id = engine.new_gen(1).unwrap();
    let (desc, _) =
        write_rowbuf_as_part(&engine, 1, gen_id, level, 0, &rb, spec, 64, None, horizons).unwrap();
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                add_parts: vec![desc],
                relist: true,
                ..ManifestEdit::default()
            },
            horizons,
        )
        .unwrap();
    desc
}

#[test]
fn vm_dirty_set_and_sparse_vacuum_tid_hash_probe_and_rewrite() {
    // 1. VmDirtySet 2-bit PG visibility map scan: mark all 64 blocks all-visible EXCEPT blocks 5 & 40.
    let mut vm = VmDirtySet::new(64);
    let mut w0 = SIFT_VM_ALL_VISIBLE_BITS;
    let mut w1 = SIFT_VM_ALL_VISIBLE_BITS;
    w0 &= !(1u64 << (5 * 2)); // block 5 not all-visible
    w1 &= !(1u64 << ((40 - 32) * 2)); // block 40 not all-visible
    vm.scan_words(0, &[w0, w1]);

    assert!(vm.contains(5));
    assert!(vm.contains(40));
    assert!(!vm.contains(0));
    assert!(!vm.contains(63));
    assert!(vm.overlaps(0, 10));
    assert!(!vm.overlaps(6, 39));
    assert!(vm.overlaps_bloom(0, 63, vm_blk_bit(40)));
    assert!(!vm.overlaps_bloom(6, 39, vm_blk_bit(40)));
    assert_eq!(vm.collect(0, 63, 16), Some(vec![5, 40]));

    // 2. Sparse TID collection + density early-abort.
    let tids = sparse_collect(&vm, 1024, |blk, off| {
        (blk == 5 && (off == 1 || off == 3)) || (blk == 40 && off == 2)
    })
    .unwrap();
    assert_eq!(tids, vec![pack_tid(5, 1), pack_tid(5, 3), pack_tid(40, 2)]);
    assert_eq!(sparse_range(&tids, pack_tid(5, 2), pack_tid(40, 1)), (1, 2));
    assert!(sparse_granule_hits(
        pack_tid(5, 1),
        pack_tid(40, 5),
        tid_block_bit(pack_tid(40, 2)),
        &tids
    ));
    assert!(sparse_too_dense(100, 32, 1000, 500));

    // 3. Batch-probe SEC_TID_HASH on ShadowDisk + sparse_vacuum_rewrite.
    let (disk, rel, horizons) = init_disk();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let spec = time_spec();
    let mut oracle = StaticXidOracle::new();
    oracle.commit(100);

    let mut p = add_part(
        &disk,
        rel,
        1,
        &[
            (1, 100, pack_tid(5, 1), FROZEN_XID),
            (2, 100, pack_tid(5, 2), FROZEN_XID),
            (3, 100, pack_tid(5, 3), FROZEN_XID),
            (4, 100, pack_tid(40, 2), FROZEN_XID),
        ],
        &spec,
        &horizons,
    );
    let opened = open_part(&disk, rel, p.header_blk, p.part_gen, 1).unwrap();
    let (matched, probes) = sparse_probe_tid_hash(&disk, rel, &opened, &tids).unwrap();
    assert_eq!(probes, 3);
    assert_eq!(matched.len(), 3);

    // Attach settled DV for the 2 dead rows in block 5 and rewrite via sparse_vacuum_rewrite!
    let dv_gen = engine.new_gen(1).unwrap();
    let dv = DelVec::new(p.part_gen, dv_gen, 1)
        .merge_marks(
            &[
                DvMark {
                    granule: 0,
                    row: 0,
                    xmax: 100,
                    cmax: 0,
                },
                DvMark {
                    granule: 0,
                    row: 2,
                    xmax: 100,
                    cmax: 0,
                },
            ],
            dv_gen,
            &[4],
            &oracle,
        )
        .unwrap();
    let dv_ref = write_dv_stream(
        engine.fsm(),
        &disk,
        rel,
        1,
        dv_gen,
        &dv.encode_v2(&oracle).unwrap(),
        &horizons,
        &engine.lifecycle(),
    )
    .unwrap();
    p.dv_blk = dv_ref.blk.as_u32();
    p.dv_nblocks = dv_ref.nblocks;
    p.dv_gen = dv_gen;
    p.ndead = 2;
    p.dv_max_xid = 100;
    p.flags |= SIFT_PART_FLAG_DV_SETTLED as u16;
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                update_parts: vec![p],
                relist: true,
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();

    let (outs, cres) = sparse_vacuum_rewrite(
        &engine, 1, ZERO_BOUND, p.part_gen, &spec, 500, &horizons, &oracle,
    )
    .unwrap();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].level, 1);
    assert_eq!(cres.dead_dropped, 2);
    assert_eq!(cres.rows_out, 2);

    engine.fsm().reclaim(&horizons).unwrap();
    check_manifest(
        &disk,
        rel,
        engine.fsm(),
        CheckOptions {
            check_fsm: true,
            check_orphans: true,
        },
    )
    .unwrap();
}

#[test]
fn shadow_disk_vacuum_seal_l0_settle_dv_and_tail_shrink() {
    let (disk, rel, horizons) = init_disk();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let spec = time_spec();
    let mut oracle = StaticXidOracle::new();
    oracle.commit(100);
    oracle.commit(120);

    // 1. Write an L0 shard directory + batch on ShadowDisk and attach it to partition 1's PartTail.
    let mut l0_rb = RowBuf::new(&spec);
    for i in 1..=5 {
        let cells = vec![Cell::int(i * 10), Cell::int(1000 + i)];
        l0_rb
            .add_row(
                pack_tid(1, i as u16),
                100,
                0,
                0,
                spec.row_key(&cells, i as u64),
                &cells,
                None,
            )
            .unwrap();
    }
    let batches = encode_batches(&l0_rb, &spec, &disk).unwrap();
    let lc = engine.lifecycle();
    let l0_store = FsmL0Store::new(engine.fsm(), &disk, &lc, rel, 1, horizons);
    let dir_gen = engine.new_gen(1).unwrap();
    let dir_blk = dir_create(&l0_store, 2, u32::MAX, dir_gen, 0, 100).unwrap();
    let dir_data = dir_read(&l0_store, dir_blk).unwrap();
    let gc = L0GroupCommit::new();
    let shm = L0ShardShm::new();
    shm.dir_blk
        .store(dir_blk.as_u32(), std::sync::atomic::Ordering::Release);
    shm.nshards.store(2, std::sync::atomic::Ordering::Release);
    for s in 0..2usize {
        shm.tail[s].store(dir_data.slab_tail[s], std::sync::atomic::Ordering::Release);
        shm.pd_tail[s].store(dir_data.pd_tail[s], std::sync::atomic::Ordering::Release);
    }
    let reqs: Vec<L0GcReq> = batches
        .into_iter()
        .map(|payload| L0GcReq {
            part_id: 1,
            shard_id: 0,
            expect_dir_blk: dir_blk.as_u32(),
            slab_payload: payload,
            dels: Vec::new(),
            is_heapref: false,
        })
        .collect();
    let _ = shard_apply_batch(&l0_store, &gc, &shm, &reqs, 0, &oracle).unwrap();
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                set_l0_slab: Some((dir_blk, 2, 5)),
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();

    // 2. Seal L0 slab chain into an L1 part via `seal_l0_to_l1`!
    let sealed_part = seal_l0_to_l1(&engine, 1, ZERO_BOUND, &spec, 500, 64, &horizons, &oracle)
        .unwrap()
        .unwrap();
    assert_eq!(sealed_part.level, 1);
    assert_eq!(sealed_part.nrows, 5);

    // 3. Add an unsettled part + unsettled DV, then settle & seal via `settle_or_seal_parts`.
    let mut p_unsettled = add_part(
        &disk,
        rel,
        1,
        &[
            (200, 2000, pack_tid(2, 1), 100),
            (210, 2001, pack_tid(2, 2), 100),
        ],
        &spec,
        &horizons,
    );
    let dv_gen = engine.new_gen(1).unwrap();
    let dv = DelVec::new(p_unsettled.part_gen, dv_gen, 1)
        .merge_marks(
            &[DvMark {
                granule: 0,
                row: 0,
                xmax: 120,
                cmax: 0,
            }],
            dv_gen,
            &[2],
            &oracle,
        )
        .unwrap();
    let dv_ref = write_dv_stream(
        engine.fsm(),
        &disk,
        rel,
        1,
        dv_gen,
        &dv.encode_v2(&oracle).unwrap(),
        &horizons,
        &engine.lifecycle(),
    )
    .unwrap();
    p_unsettled.dv_blk = dv_ref.blk.as_u32();
    p_unsettled.dv_nblocks = dv_ref.nblocks;
    p_unsettled.dv_gen = dv_gen;
    p_unsettled.ndead = 1;
    p_unsettled.dv_max_xid = 120;
    p_unsettled.flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                update_parts: vec![p_unsettled],
                relist: true,
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();

    let (n_sealed, n_dvs) =
        settle_or_seal_parts(&engine, 1, ZERO_BOUND, None, true, 500, &horizons, &oracle).unwrap();
    assert_eq!(n_sealed, 1);
    assert_eq!(n_dvs, 1);

    // Verify VacuumPlan + full `run_vacuum(MergeAll)` merges all parts and runs tail_shrink.
    let (meta, mr) = engine.read_directory().unwrap();
    let pl = read_partlist(
        &disk,
        rel,
        &mr.entries[0],
        meta.data.high_water.max(64) as usize,
    )
    .unwrap();
    let vp = plan_partition_vacuum(
        &mr.entries[0],
        &pl.parts,
        500,
        &CompactCut::none(),
        sift_f2_compact::CompactMode::Foreground,
        VacuumMode::MergeAll,
        0,
        u64::MAX,
        false,
        false,
        0,
    );
    assert_eq!(vp.groups.len(), 1);

    let vrep = run_vacuum(
        &engine,
        &spec,
        VacuumMode::MergeAll,
        &CompactCut::none(),
        500,
        u64::MAX,
        true,
        &horizons,
        &oracle,
    )
    .unwrap();
    assert_eq!(vrep.groups_compacted, 1);
    assert_eq!(vrep.dead_dropped, 1);
    assert_eq!(vrep.rows_compacted, 6);
    assert!(vrep.tail_shrink.is_some());

    let rep = check_manifest(
        &disk,
        rel,
        engine.fsm(),
        CheckOptions {
            check_fsm: true,
            check_orphans: true,
        },
    )
    .unwrap();
    assert_eq!(rep.total_parts, 1);
    assert_eq!(rep.total_rows, 6);
    assert!(rep.orphan_blocks.is_empty());
}

#[test]
fn shadow_disk_drop_parts_before_and_drop_partition_zero_leaks() {
    let (disk, rel, horizons) = init_disk();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let spec = time_spec();

    assert_eq!(drop_cutoff_units(101, 10), 11);
    assert_eq!(drop_cutoff_units(100, 10), 10);
    assert!(drop_time_dirty(
        &SiftColDeltaAnchor {
            flags: SIFT_CDLA_DIRTY_TIME0,
            ..SiftColDeltaAnchor::default()
        },
        0
    ));

    // Three parts on time_cols[0]:
    // - p_old: [10..20] frozen (wholly expired for cutoff=50 -> dropped)
    // - p_partial: [30..80] frozen (straddles cutoff=50 -> kept whole)
    // - p_unsettled: [5..15] max_xid=900 >= horizon=500 (wholly expired but unsettled -> marked EXPIRED)
    let p_old = add_part(
        &disk,
        rel,
        2,
        &[
            (1, 10, pack_tid(10, 1), FROZEN_XID),
            (2, 20, pack_tid(12, 1), FROZEN_XID),
        ],
        &spec,
        &horizons,
    );
    let p_partial = add_part(
        &disk,
        rel,
        2,
        &[
            (3, 30, pack_tid(20, 1), FROZEN_XID),
            (4, 80, pack_tid(21, 1), FROZEN_XID),
        ],
        &spec,
        &horizons,
    );
    let p_unsettled = add_part(
        &disk,
        rel,
        2,
        &[(5, 5, pack_tid(30, 1), 900), (6, 15, pack_tid(31, 1), 900)],
        &spec,
        &horizons,
    );

    let (_, preview_tally) = plan_drop(&[p_old, p_partial, p_unsettled], 0, 50, 500, false);
    assert_eq!(preview_tally.parts_dropped, 1);
    assert_eq!(preview_tally.parts_partial, 1);
    assert_eq!(preview_tally.parts_unsettled, 1);

    let mut cleared_vm = Vec::new();
    let res = execute_drop_parts_before(&engine, 0, 50, 500, true, &horizons, |lo, hi| {
        cleared_vm.push((lo, hi));
    })
    .unwrap();
    assert_eq!(res.parts_dropped, 1);
    assert_eq!(res.rows_dropped, 2);
    assert_eq!(res.parts_partial, 1);
    assert_eq!(res.parts_unsettled, 1);
    assert_eq!(cleared_vm, vec![(10, 12)]);

    // Confirm p_unsettled was flagged with SIFT_PART_EXT_EXPIRED and p_old is gone.
    let (meta, mr) = engine.read_directory().unwrap();
    assert!(!drop_partition_skippable(&mr.entries[0], false, 0, 50));
    let pl = read_partlist(
        &disk,
        rel,
        &mr.entries[0],
        meta.data.high_water.max(64) as usize,
    )
    .unwrap();
    assert_eq!(pl.parts.len(), 2);
    let marked = pl
        .parts
        .iter()
        .find(|p| p.part_gen == p_unsettled.part_gen)
        .unwrap();
    assert_ne!(marked.ext_flags & SIFT_PART_EXT_EXPIRED, 0);

    // Verify zero leaks after retention drop.
    let rep1 = check_manifest(
        &disk,
        rel,
        engine.fsm(),
        CheckOptions {
            check_fsm: true,
            check_orphans: true,
        },
    )
    .unwrap();
    assert_eq!(rep1.total_parts, 2);
    assert!(rep1.orphan_blocks.is_empty());

    // Safe full partition drop retires all remaining parts cleanly!
    let drop_all = drop_partition(&engine, 1, ZERO_BOUND, 1000, &horizons).unwrap();
    assert_eq!(drop_all.parts_dropped, 2);
    assert_eq!(drop_all.rows_dropped, 4);
    let rep2 = check_manifest(
        &disk,
        rel,
        engine.fsm(),
        CheckOptions {
            check_fsm: true,
            check_orphans: true,
        },
    )
    .unwrap();
    assert_eq!(rep2.total_parts, 0);
    assert_eq!(rep2.total_rows, 0);
    assert!(rep2.orphan_blocks.is_empty());
    assert_eq!(
        p_partial.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16),
        SIFT_PART_FLAG_ALL_VISIBLE as u16
    );
}
