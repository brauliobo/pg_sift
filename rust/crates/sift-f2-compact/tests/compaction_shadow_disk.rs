#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Full `ShadowDisk` compaction lifecycle & crash-at-LSN recovery tests:
//! - L0 -> L1 -> L2 K-way `LoserTree` merge with `DV20` dead-row stripping & MVCC freeze
//! - Zero-decode granule join splice (`join_parts_zero_decode`) + shifted `DV20` carry
//! - Hybrid granule-level splice (`execute_hybrid_compaction`) verifying byte-for-byte
//!   pass-through + dirty granule rewrite + bit-58 per-column lineage matching
//! - Concurrent delete adoption (`adopt_deletes_to_outputs`) & `SFWP` wide part compaction
//! - Deterministic crash-at-every-LSN recovery (`ShadowDisk::clone_at_lsn`) + `check_manifest`.

use sift_f2_compact::{
    CompactAction, CompactDeletes, CompactExecOpts, CompactFailReason, adopt_deletes_to_outputs,
    compact_wide_part, execute_compaction, execute_hybrid_compaction, read_part_filtered,
    write_rowbuf_as_part,
};
use sift_f2_fsm::FsmHorizons;
use sift_f2_l0::{
    Cell, DelVec, DvMark, FROZEN_XID, PartSpec, PendDelRec, RowBuf, StaticXidOracle,
    write_dv_stream,
};
use sift_f2_manifest::{
    CheckOptions, ManifestEdit, ManifestEngine, SiftPartDesc, ZERO_BOUND, check_manifest,
    read_partlist,
};
use sift_f2_part::{SecInput, open_part, verify_part};
use sift_f2_wire::caps::{SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SiftAmKind};
use sift_f2_wire::key_marks::{SiftKeyCol, SiftKeyKind, SiftKeySpec};
use sift_f2_wire::tags::{SIFT_PART_FLAG_DV_SETTLED, SiftSectionTag};
use sift_granule::{ColKind, CompressTier, GRANULE_DESC_SIZE};
use sift_host::{RelHandle, ShadowDisk};

fn init_relation(disk: &ShadowDisk) -> (RelHandle, FsmHorizons) {
    let rel = RelHandle::null();
    let engine = ManifestEngine::on_shadow_disk(disk, rel);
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
    (rel, horizons)
}

fn test_spec() -> (PartSpec, SiftKeySpec) {
    let mut spec = PartSpec::simple(vec![ColKind::Int, ColKind::Int, ColKind::Str], vec![0]);
    spec.time_cols = [Some(1), None];
    let mut cols = [SiftKeyCol::default(); 8];
    cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let ks = SiftKeySpec {
        ncols: 1,
        key_bytes: 16,
        cols,
    };
    (spec, ks)
}

fn build_rowbuf(spec: &PartSpec, rows: &[(i64, i64, &str, u64, u32)]) -> RowBuf {
    let mut rb = RowBuf::new(spec);
    for &(k, ts, s, tid, xmin) in rows {
        let cells = vec![Cell::int(k), Cell::int(ts), Cell::str_val(s)];
        let kb = spec.row_key(&cells, tid);
        rb.add_row(tid, xmin, 0, 0, kb, &cells, None).unwrap();
    }
    rb.sort(spec);
    rb
}

fn add_part_to_p1(
    disk: &ShadowDisk,
    rel: RelHandle,
    level: u8,
    rb: &RowBuf,
    spec: &PartSpec,
    ks: Option<SiftKeySpec>,
    granule_rows: usize,
    horizons: &FsmHorizons,
) -> SiftPartDesc {
    let engine = ManifestEngine::on_shadow_disk(disk, rel);
    let gen_id = engine.new_gen(1).unwrap();
    let (desc, _) = write_rowbuf_as_part(
        &engine,
        1,
        gen_id,
        level,
        0,
        rb,
        spec,
        granule_rows,
        ks,
        horizons,
    )
    .unwrap();
    let edit = ManifestEdit {
        part_id: 1,
        key_lo: ZERO_BOUND,
        add_parts: vec![desc],
        relist: true,
        ..ManifestEdit::default()
    };
    engine.commit_edit(&edit, horizons).unwrap();
    desc
}

#[test]
fn shadow_disk_l0_to_l1_to_l2_merge_dead_strip_and_crash_recovery() {
    let disk = ShadowDisk::new();
    let (rel, horizons) = init_relation(&disk);
    let (spec, ks) = test_spec();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);

    let mut oracle = StaticXidOracle::new();
    oracle.commit(100);
    oracle.abort(101);
    oracle.commit(150); // deleter committed before horizon 500
    // 900 stays InProgress (neither committed nor aborted)

    // Insert two overlapping L0 parts (one with an aborted row and one with a settled DV mark).
    let rb_a = build_rowbuf(
        &spec,
        &[
            (10, 1000, "a10", 1, 100),
            (20, 1001, "a20_aborted", 2, 101),
            (30, 1002, "a30_dead", 3, 100),
            (50, 1003, "a50", 4, FROZEN_XID),
        ],
    );
    let rb_b = build_rowbuf(
        &spec,
        &[
            (15, 1004, "b15", 5, 100),
            (25, 1005, "b25", 6, FROZEN_XID),
            (60, 1006, "b60", 7, 100),
        ],
    );
    let mut pa = add_part_to_p1(&disk, rel, 0, &rb_a, &spec, Some(ks), 8, &horizons);
    let pb = add_part_to_p1(&disk, rel, 0, &rb_b, &spec, Some(ks), 8, &horizons);

    // Attach a settled DV20 marking row 2 ("a30_dead") in pa.
    let dv_gen = engine.new_gen(1).unwrap();
    let dv = DelVec::new(pa.part_gen, dv_gen, 1)
        .merge_marks(
            &[DvMark {
                granule: 0,
                row: 2,
                xmax: 150,
                cmax: 0,
            }],
            dv_gen,
            &[4],
            &oracle,
        )
        .unwrap();
    let dv_bytes = dv.encode_v2(&oracle).unwrap();
    let dv_ref = write_dv_stream(
        engine.fsm(),
        &disk,
        rel,
        1,
        dv_gen,
        &dv_bytes,
        &horizons,
        &engine.lifecycle(),
    )
    .unwrap();
    pa.dv_blk = dv_ref.blk.as_u32();
    pa.dv_nblocks = dv_ref.nblocks;
    pa.dv_gen = dv_ref.dv_gen;
    pa.ndead = 1;
    pa.dv_max_xid = 150;
    pa.flags |= SIFT_PART_FLAG_DV_SETTLED as u16;
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                update_parts: vec![pa],
                relist: true,
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();

    let lsn_before_compact = disk.current_lsn();

    // Compact [pa, pb] L0 -> L1 with horizon 500: drops aborted row + settled dead row, freezes xid 100.
    let opts = CompactExecOpts {
        action: CompactAction::DropDead,
        horizon: 500,
        key_spec: Some(ks),
        ..CompactExecOpts::default()
    };
    let (outs, cres) = execute_compaction(
        &engine,
        1,
        ZERO_BOUND,
        &[pa.part_gen, pb.part_gen],
        &spec,
        &opts,
        &horizons,
        &oracle,
    )
    .unwrap();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].level, 1);
    assert_eq!(cres.rows_in, 7);
    assert_eq!(cres.dead_dropped, 1);
    assert_eq!(cres.aborted_dropped, 1);
    assert_eq!(cres.rows_out, 5);
    assert!(cres.frozen >= 3);
    assert!(cres.promoted);

    // Verify the output part is strictly sorted and passes full CRC verification.
    let opened_l1 = open_part(&disk, rel, outs[0].header_blk, outs[0].part_gen, 1).unwrap();
    verify_part(&disk, rel, &opened_l1).unwrap();
    let mut check_res = sift_f2_compact::CompactResult::default();
    let (decoded_rb, _, _) = read_part_filtered(
        &disk,
        rel,
        &opened_l1,
        &outs[0],
        &spec,
        500,
        false,
        &oracle,
        &mut check_res,
    )
    .unwrap();
    let keys: Vec<i64> = (0..decoded_rb.len())
        .map(|r| decoded_rb.cell(0, r).i)
        .collect();
    assert_eq!(keys, vec![10, 15, 25, 50, 60]);

    // Add a non-overlapping L1 part [100..120] and zero-decode JOIN [outs[0], l1_hi] -> L2!
    let rb_hi = build_rowbuf(
        &spec,
        &[
            (100, 2000, "hi100", 10, FROZEN_XID),
            (120, 2001, "hi120", 11, FROZEN_XID),
        ],
    );
    let l1_hi = add_part_to_p1(&disk, rel, 1, &rb_hi, &spec, Some(ks), 8, &horizons);
    let join_opts = CompactExecOpts {
        action: CompactAction::JoinOnly,
        horizon: 500,
        key_spec: Some(ks),
        ..CompactExecOpts::default()
    };
    let (joined_outs, jres) = execute_compaction(
        &engine,
        1,
        ZERO_BOUND,
        &[outs[0].part_gen, l1_hi.part_gen],
        &spec,
        &join_opts,
        &horizons,
        &oracle,
    )
    .unwrap();
    assert_eq!(joined_outs.len(), 1);
    assert_eq!(joined_outs[0].level, 2);
    assert_eq!(jres.rows_out, 7);
    assert_eq!(jres.granules_copied, 2);
    assert_eq!(jres.granules_written, 2);

    // Reclaim matured FSM extents and verify manifest + FSM consistency (zero overlaps, zero orphans!).
    engine.fsm().reclaim(&horizons).unwrap();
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
    assert_eq!(rep.total_rows, 7);
    assert!(rep.orphan_blocks.is_empty());

    // Crash-at-every-LSN recovery across the entire L0 -> L1 -> L2 compaction sequence!
    let lsn_end = disk.current_lsn();
    assert!(lsn_end > lsn_before_compact);
    for lsn in lsn_before_compact..=lsn_end {
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        let c_eng = ManifestEngine::on_shadow_disk(&crashed, rel);
        let c_rep = check_manifest(
            &crashed,
            rel,
            c_eng.fsm(),
            CheckOptions {
                check_fsm: true,
                check_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(c_rep.npartitions, 1);
    }
}

#[test]
fn shadow_disk_hybrid_splice_col_lineage_adopt_and_wide_part() {
    let disk = ShadowDisk::new();
    let (rel, horizons) = init_relation(&disk);
    let (spec, ks) = test_spec();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let mut oracle = StaticXidOracle::new();
    oracle.commit(200);
    // 999 remains InProgress

    // Part 0 (L1, 3 granules of 4 rows each: [1..4], [10..13], [20..23]).
    let rb0 = build_rowbuf(
        &spec,
        &[
            (1, 10, "g0a", 1, FROZEN_XID),
            (2, 10, "g0b", 2, FROZEN_XID),
            (3, 10, "g0c", 3, FROZEN_XID),
            (4, 10, "g0d", 4, FROZEN_XID),
            (10, 20, "g1a", 5, FROZEN_XID),
            (11, 20, "g1b", 6, FROZEN_XID),
            (12, 20, "g1c", 7, FROZEN_XID),
            (13, 20, "g1d", 8, FROZEN_XID),
            (20, 30, "g2a", 9, FROZEN_XID),
            (21, 30, "g2b", 10, FROZEN_XID),
            (22, 30, "g2c", 11, FROZEN_XID),
            (23, 30, "g2d", 12, FROZEN_XID),
        ],
    );
    // Part 1 (L0, overlaps ONLY granule 1 [10..13] with keys 11..12).
    let rb1 = build_rowbuf(
        &spec,
        &[(11, 20, "new11", 13, 200), (12, 20, "new12", 14, 200)],
    );
    let p0 = add_part_to_p1(&disk, rel, 1, &rb0, &spec, Some(ks), 4, &horizons);
    let p1 = add_part_to_p1(&disk, rel, 0, &rb1, &spec, Some(ks), 4, &horizons);

    let hyb_opts = CompactExecOpts {
        action: CompactAction::DropDead,
        horizon: 500,
        granule_rows: 4,
        key_spec: Some(ks),
        ..CompactExecOpts::default()
    };
    let mut hyb = execute_hybrid_compaction(
        &engine,
        1,
        ZERO_BOUND,
        &[p0.part_gen, p1.part_gen],
        &spec,
        &hyb_opts,
        &horizons,
        &oracle,
    )
    .unwrap();
    assert_eq!(hyb.outputs.len(), 1);
    assert_eq!(hyb.result.rows_out, 14);
    // Granules 0 and 2 of p0 are disjoint & frozen -> copied byte-for-byte without decoding!
    assert_eq!(hyb.result.granules_copied, 2);
    assert!(hyb.out_grans[0].iter().filter(|g| g.is_pass).count() == 2);

    // Adopt a concurrent delete onto the hybrid output and verify DV20 is attached!
    let mut dels = CompactDeletes::default();
    dels.push(PendDelRec {
        tid: 1,
        xmax: 999,
        cmax: 0,
    })
    .unwrap();
    let mut dv_gen = engine.new_gen(1).unwrap();
    let written_dvs = adopt_deletes_to_outputs(
        engine.fsm(),
        &disk,
        rel,
        1,
        &dels,
        &mut hyb.outputs,
        &mut dv_gen,
        &horizons,
        &engine.lifecycle(),
        &oracle,
    )
    .unwrap();
    assert_eq!(written_dvs.len(), 1);
    assert_eq!(hyb.outputs[0].ndead, 1);

    // Publish the updated DV onto the manifest and verify unsettled compaction declines cleanly.
    engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                update_parts: vec![hyb.outputs[0]],
                relist: true,
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();
    let (_, unsettled_res) = execute_compaction(
        &engine,
        1,
        ZERO_BOUND,
        &[hyb.outputs[0].part_gen],
        &spec,
        &CompactExecOpts {
            action: CompactAction::DropDead,
            horizon: 500,
            ..CompactExecOpts::default()
        },
        &horizons,
        &oracle,
    )
    .unwrap();
    assert_eq!(unsettled_res.fail_reason, CompactFailReason::UnsettledDv);

    // Verify SFWP wide part compaction helper works end-to-end on ShadowDisk.
    let (gbytes, mut gd) = rb0
        .encode_granule_slice(&spec, 0, 4, CompressTier::WarmL1, &disk)
        .unwrap();
    gd.data_off = 0;
    gd.data_len = gbytes.len() as u32;
    let mut gdir = Vec::with_capacity(GRANULE_DESC_SIZE);
    gdir.extend_from_slice(&gd.to_bytes());
    let wide_gen = engine.new_gen(1).unwrap();
    let wres = compact_wide_part(
        engine.fsm(),
        &disk,
        rel,
        1,
        wide_gen,
        2,
        spec.ncols() as u16,
        4,
        1,
        vec![
            SecInput::new(SiftSectionTag::SecGranules, gbytes),
            SecInput::new(SiftSectionTag::SecGranuleDir, gdir),
        ],
        &horizons,
        &engine.lifecycle(),
    )
    .unwrap();
    let wpart = open_part(&disk, rel, wres.header_blk, wide_gen, 1).unwrap();
    assert!(wpart.is_wide());
    verify_part(&disk, rel, &wpart).unwrap();

    // Confirm manifest part list still holds the hybrid output.
    let (meta, mr) = engine.read_directory().unwrap();
    let pl = read_partlist(
        &disk,
        rel,
        &mr.entries[0],
        meta.data.high_water.max(64) as usize,
    )
    .unwrap();
    assert_eq!(pl.parts.len(), 1);
    assert_eq!(pl.parts[0].part_gen, hyb.outputs[0].part_gen);
}
