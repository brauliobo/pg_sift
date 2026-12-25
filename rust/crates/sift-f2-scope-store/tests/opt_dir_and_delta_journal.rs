#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `SEC_SCOPE_OPT_DIR` 8 KiB LZ4-9 blocks + 64 KiB ZSTD opt sub-chunks,
//! `SDJ1` delta journal append/absorb/replay, `SEC_SCOPE_ABSORBED` (`SABS`/`SABD`),
//! and full recomputation parity of `ScopeOverlay`.

mod common;

use std::collections::BTreeMap;

use sift_f2_cube::assemble::{EmitScopeOptions, emit_scope_object};
use sift_f2_cube::opt_stream::{
    OptWriters, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP,
};
use sift_f2_cube::shape::{ScopeRowInput, SiftScopeCubeAcc, SiftScopeNeedMask, USECS_PER_DAY};
use sift_f2_wire::synopses::SiftScopeStampImage;

use sift_f2_scope_store::{
    AbsorbedCell, BridgePin, ChunkTree, ChunkTreePackOptions, DeltaJournal, DeltaJournalPayload,
    LiveAddedRow, LiveDeletedRow, LiveMeasurePatch, OptDirBlob, OptDirReader, OptSubChunkBlob,
    OptSubChunkReader, OverlayQuery, PairProbe, PairRow, PartMapEntry, SIFT_SCOPE_BULK_LEVEL,
    SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_DELTA_MAGIC, ScopeAbsorbed, ScopeMemberLookup,
    ScopeOverlay, SettledDeleteInput, SettledDeltaInput,
};

#[test]
fn opt_dir_8k_lz4_and_64k_subchunk_round_trip_reuse_and_corruption() {
    let host = common::TestCompHost;
    let mut ow = OptWriters::new(4 * 1024 * 1024, None, true);

    // Emit > 8 KiB of opt_dir metadata (> 2048 frames) and > 64 KiB of opt payloads.
    let mut expected_dsets = Vec::new();
    let mut expected_groups = Vec::new();
    for i in 0..2400u32 {
        let df: Vec<u8> = (0..40u8).map(|b| b.wrapping_add(i as u8)).collect();
        let gf: Vec<u8> = (0..32u8)
            .map(|b| b.wrapping_mul(3).wrapping_add(i as u8))
            .collect();
        ow.dset.append(&df, None).unwrap();
        ow.group.append(&gf, None).unwrap();
        expected_dsets.push(df);
        expected_groups.push(gf);
    }
    let v2 = ow.emit_v2(None).unwrap();
    assert!(
        v2.opt_dir.len() > 16 * 1024,
        "opt_dir must span multiple 8 KiB blocks"
    );
    assert!(
        v2.dset_payload.len() > 64 * 1024,
        "dset payload must span multiple 64 KiB sub-chunks"
    );

    // Pack into 8 KiB LZ4-9 blocks + 64 KiB ZSTD sub-chunks.
    let od_blob = OptDirBlob::pack(&v2.opt_dir, None, Some(&host));
    assert!(od_blob.entries.len() >= 3);
    let dset_blob = OptSubChunkBlob::pack(
        &v2.dset_payload,
        Some(&v2.opt_dir),
        SIFT_OPT_STREAM_MAGIC_DSET,
        SIFT_SCOPE_BULK_LEVEL,
        None,
        Some(&host),
    )
    .unwrap();
    let grp_blob = OptSubChunkBlob::pack(
        &v2.group_payload,
        Some(&v2.opt_dir),
        SIFT_OPT_STREAM_MAGIC_GROUP,
        SIFT_SCOPE_BULK_LEVEL,
        None,
        Some(&host),
    )
    .unwrap();
    assert!(dset_blob.entries.len() >= 2);

    // Verify random frame reads via OptSubChunkReader + OptDirReader bridging to OptStreamReader.
    let mut od_reader = OptDirReader::new(&od_blob);
    let mut dset_reader = OptSubChunkReader::new(&dset_blob);
    let mut grp_reader = OptSubChunkReader::new(&grp_blob);
    for ord in [0u32, 17, 255, 256, 1024, 2399] {
        let df = dset_reader
            .read_v2_frame(&mut od_reader, SIFT_OPT_STREAM_MAGIC_DSET, ord, Some(&host))
            .unwrap();
        assert_eq!(df, expected_dsets[ord as usize]);
        let gf = grp_reader
            .read_v2_frame(
                &mut od_reader,
                SIFT_OPT_STREAM_MAGIC_GROUP,
                ord,
                Some(&host),
            )
            .unwrap();
        assert_eq!(gf, expected_groups[ord as usize]);
    }
    assert!(od_reader.cache_hits > 0);
    assert!(dset_reader.cache_hits > 0);
    od_reader.verify_all(Some(&host)).unwrap();
    dset_reader.verify_all(Some(&host)).unwrap();

    // Re-pack with one modified trailing byte: earlier 8 KiB opt_dir blocks and 64 KiB sub-chunks are reused!
    let mut v2_mod_dir = v2.opt_dir.clone();
    *v2_mod_dir.last_mut().unwrap() ^= 0x01;
    let od_blob2 = OptDirBlob::pack(&v2_mod_dir, Some(&od_blob), Some(&host));
    assert_eq!(od_blob2.blocks_reused as usize, od_blob.entries.len() - 1);

    let mut v2_mod_pay = v2.dset_payload.clone();
    *v2_mod_pay.last_mut().unwrap() ^= 0x01;
    let dset_blob2 = OptSubChunkBlob::pack(
        &v2_mod_pay,
        Some(&v2.opt_dir),
        SIFT_OPT_STREAM_MAGIC_DSET,
        SIFT_SCOPE_BULK_LEVEL,
        Some(&dset_blob),
        Some(&host),
    )
    .unwrap();
    assert!(dset_blob2.subchunks_reused >= 1);

    // Corruption rejection on bit-flipped opt_dir block.
    let mut corrupt_od = od_blob.clone();
    corrupt_od.bytes[8] ^= 0xFF;
    let mut corrupt_reader = OptDirReader::new(&corrupt_od);
    assert!(corrupt_reader.verify_all(Some(&host)).is_err());
}

#[test]
fn sdj1_delta_journal_absorbed_and_overlay_parity_vs_full_recomputation() {
    let host = common::TestCompHost;
    let shape = common::make_test_shape(2, 1, 0);

    // Ground-truth dataset: 20 scope keys, each owning 2 members, each member having 3 rows.
    // Every row: (part_gen, granule, row_ord, member, ts, m0, m1)
    #[derive(Clone)]
    struct FactRow {
        part_gen: u64,
        granule: u32,
        row: u16,
        member: i64,
        ts: i64,
        m0: i64,
        m1: i64,
        deleted: bool,
    }

    let mut pairs = Vec::new();
    let mut facts = Vec::new();
    for k in 0..20i64 {
        for sub in 0..2i64 {
            let member = k * 10 + sub;
            pairs.push(PairRow {
                member,
                scope_key: k,
            });
            for r in 0..3u16 {
                facts.push(FactRow {
                    part_gen: 100,
                    granule: (k as u32) / 4,
                    row: (sub as u16) * 10 + r,
                    member,
                    ts: (i64::from(r) + 1) * USECS_PER_DAY,
                    m0: 100 + k * 5 + i64::from(r),
                    m1: 1000 + k * 10 + i64::from(r) * 3,
                    deleted: false,
                });
            }
        }
    }

    let pair_probe = PairProbe::from_pairs(pairs.clone());

    // Helper: full ground-truth recomputation from `facts` for a scope_key.
    let recompute_key =
        |facts_slice: &[FactRow], probe: &PairProbe, scope_key: i64| -> Option<SiftScopeCubeAcc> {
            let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
            for f in facts_slice {
                if f.deleted || !probe.owns_member(scope_key, f.member) {
                    continue;
                }
                let meas = [Some(Ok(f.m0)), Some(Ok(f.m1))];
                let dims = [f.m0 % 5];
                let row_in = ScopeRowInput {
                    time: Some(f.ts),
                    meas: &meas,
                    dims: &dims,
                    dsets: &[],
                };
                acc.add_row(&row_in, None);
            }
            if acc.row_count > 0 { Some(acc) } else { None }
        };

    // 1. Build initial base ChunkTree from initial facts.
    let base_keys: Vec<_> = (0..20i64)
        .map(|k| {
            let acc = recompute_key(&facts, &pair_probe, k).unwrap();
            sift_f2_cube::builder::BuiltKeySummary {
                scope_key: k,
                all_cube: acc,
                months: BTreeMap::new(),
                days: sift_f2_cube::dayblock::SiftScopeDayTable::default(),
                l1_nodes: Vec::new(),
                topk_ring_bytes: vec![0u8; 12],
                topk_count: 1,
                l2_from_l1: false,
            }
        })
        .collect();
    let raw_base = emit_scope_object(
        &base_keys,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        None,
    )
    .unwrap();
    let base_tree = ChunkTree::pack(
        &raw_base,
        &ChunkTreePackOptions {
            version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
            target_chunks: 4,
            ..ChunkTreePackOptions::default()
        },
        None,
        Some(&host),
    )
    .unwrap();

    // 2. Mutate facts for key 3 (settled delete + settled column-delta patch),
    //    recompute key 3 into an SDJ1 DeltaJournal + ScopeAbsorbed!
    let mut absorbed = ScopeAbsorbed::default();
    let del_fact_idx = facts
        .iter()
        .position(|f| f.member == 30 && f.row == 1)
        .unwrap();
    let del_target = facts[del_fact_idx].clone();
    facts[del_fact_idx].deleted = true;
    let newly_abs_del = absorbed.absorb_settled_deletes(
        &[SettledDeleteInput {
            part_gen: del_target.part_gen,
            granule: del_target.granule,
            row: del_target.row,
            xmax: 50,
        }],
        100, // horizon > xmax => settled!
    );
    assert_eq!(newly_abs_del.len(), 1);

    let patch_fact_idx = facts
        .iter()
        .position(|f| f.member == 30 && f.row == 2)
        .unwrap();
    let old_m0 = facts[patch_fact_idx].m0;
    let new_m0 = old_m0 + 500;
    facts[patch_fact_idx].m0 = new_m0;
    let patched_fact = facts[patch_fact_idx].clone();
    let newly_abs_patch = absorbed.absorb_settled_deltas(
        &[SettledDeltaInput {
            part_gen: patched_fact.part_gen,
            cell: AbsorbedCell {
                granule: patched_fact.granule,
                attnum: 1,
                row: patched_fact.row,
                flags: 0,
                val: new_m0,
            },
            xmax: 60,
        }],
        100,
    );
    assert_eq!(newly_abs_patch.len(), 1);

    // Round-trip `ScopeAbsorbed` (`SABS` + `SABD` trailer).
    let abs_wire = absorbed.encode();
    let abs_dec = ScopeAbsorbed::decode(&abs_wire).unwrap();
    assert_eq!(abs_dec, absorbed);

    // Encode `SDJ1` delta journal containing updated key 3 + absorbed state.
    let mut dj_payload = DeltaJournalPayload {
        meta_epoch: 2,
        max_part_gen: 100,
        total_granules: 5,
        stamps: [SiftScopeStampImage::default(); 3],
        parts: vec![PartMapEntry {
            part_gen: 100,
            granule_base: 0,
            ngranules: 5,
        }],
        absorbed: abs_dec,
        updated_keys: BTreeMap::new(),
    };
    dj_payload.upsert_key(3, recompute_key(&facts, &pair_probe, 3));
    let (dj_hdr, dj_bytes) = DeltaJournal::encode_section(
        10,
        4,
        base_tree.packed.len() as u32,
        &dj_payload,
        false,
        Some(&host),
    )
    .unwrap()
    .unwrap();
    assert_eq!(dj_hdr.magic, SIFT_SCOPE_DELTA_MAGIC);
    assert_eq!(dj_hdr.nkeys, 1);

    let dj_decoded = DeltaJournal::decode_section(&dj_bytes, Some(&host)).unwrap();
    assert_eq!(dj_decoded.hdr, dj_hdr);
    DeltaJournal::verify_section(&dj_bytes, Some(&host)).unwrap();

    // Corrupt SDJ1 payload byte -> must fail CRC32C check.
    let mut bad_dj = dj_bytes;
    *bad_dj.last_mut().unwrap() ^= 0xFF;
    assert!(DeltaJournal::decode_section(&bad_dj, Some(&host)).is_err());

    // 3. Now add LIVE uncommitted deltas:
    //    - A live DV delete on key 5 (unabsorbed -> must be subtracted).
    //    - Re-supply the ALREADY ABSORBED delete on key 3 -> MUST BE SKIPPED (no double subtract!).
    //    - Re-supply the ALREADY ABSORBED patch on key 3 -> MUST BE SKIPPED (no double patch!).
    //    - A live uncommitted column-delta patch on key 7 (unabsorbed -> must be applied).
    //    - A live L0-slab added row on key 3 and key 5 -> must be added!
    let mut overlay = ScopeOverlay::from_chunk_tree(
        &base_tree,
        shape,
        Some(dj_decoded),
        ScopeAbsorbed::default(),
        BridgePin::default(),
        ScopeMemberLookup::new(pair_probe.clone()),
        None,
        Some(&host),
    )
    .unwrap();

    // Feed already-absorbed delete & patch on key 3.
    overlay.push_deleted_row(LiveDeletedRow {
        part_gen: del_target.part_gen,
        granule: del_target.granule,
        row: del_target.row,
        member: del_target.member,
        time: Some(del_target.ts),
        meas: vec![Some(del_target.m0), Some(del_target.m1)],
    });
    overlay.push_measure_patch(LiveMeasurePatch {
        part_gen: patched_fact.part_gen,
        granule: patched_fact.granule,
        row: patched_fact.row,
        attnum: 1,
        member: patched_fact.member,
        meas_idx: 0,
        old_val: Some(old_m0),
        new_val: Some(new_m0),
    });

    // Live unabsorbed delete on key 5 (row 1, not an extremum so exact stays true).
    let del5_idx = facts
        .iter()
        .position(|f| f.member == 50 && f.row == 1)
        .unwrap();
    let del5 = facts[del5_idx].clone();
    facts[del5_idx].deleted = true;
    overlay.push_deleted_row(LiveDeletedRow {
        part_gen: del5.part_gen,
        granule: del5.granule,
        row: del5.row,
        member: del5.member,
        time: Some(del5.ts),
        meas: vec![Some(del5.m0), Some(del5.m1)],
    });

    // Live unabsorbed patch on key 7.
    let patch7_idx = facts
        .iter()
        .position(|f| f.member == 70 && f.row == 1)
        .unwrap();
    let old7 = facts[patch7_idx].m0;
    let new7 = old7 + 77;
    facts[patch7_idx].m0 = new7;
    let p7 = facts[patch7_idx].clone();
    overlay.push_measure_patch(LiveMeasurePatch {
        part_gen: p7.part_gen,
        granule: p7.granule,
        row: p7.row,
        attnum: 1,
        member: p7.member,
        meas_idx: 0,
        old_val: Some(old7),
        new_val: Some(new7),
    });

    // Live added rows on key 3 and key 5.
    for &(member, m0, m1) in &[(30i64, 999i64, 888i64), (50, 777, 666)] {
        facts.push(FactRow {
            part_gen: 101,
            granule: 0,
            row: 0,
            member,
            ts: 5 * USECS_PER_DAY,
            m0,
            m1,
            deleted: false,
        });
        overlay.push_added_row(LiveAddedRow {
            part_gen: 101,
            member,
            time: Some(5 * USECS_PER_DAY),
            meas: vec![Some(Ok(m0)), Some(Ok(m1))],
            dims: vec![m0 % 5],
            dsets: vec![],
        });
    }

    // 4. Assert EXACT parity against fresh ground-truth recomputation for EVERY key 0..20!
    for k in 0..20i64 {
        let res = overlay
            .query_key(OverlayQuery {
                scope_key: k,
                need: SiftScopeNeedMask::ALL,
                need_exact_minmax: true,
            })
            .unwrap();
        let expected = recompute_key(&facts, &pair_probe, k).unwrap();
        let got = res.cube.expect("key cube present");
        assert_eq!(
            got.row_count, expected.row_count,
            "row_count mismatch on key {k}"
        );
        assert_eq!(
            got.leaf[0].sum, expected.leaf[0].sum,
            "m0 sum mismatch on key {k}"
        );
        assert_eq!(
            got.leaf[1].sum, expected.leaf[1].sum,
            "m1 sum mismatch on key {k}"
        );
        assert_eq!(
            got.leaf[0].nnull, expected.leaf[0].nnull,
            "nnull mismatch on key {k}"
        );
        if k == 3 {
            assert_eq!(
                res.skipped_absorbed_deletes, 1,
                "absorbed delete must not be double-subtracted"
            );
            assert_eq!(
                res.skipped_absorbed_patches, 1,
                "absorbed patch must not be double-applied"
            );
            assert_eq!(res.applied_added, 1);
        }
        if k == 5 {
            assert_eq!(res.applied_deletes, 1);
            assert_eq!(res.applied_added, 1);
        }
        if k == 7 {
            assert_eq!(res.applied_patches, 1);
        }
    }
}
