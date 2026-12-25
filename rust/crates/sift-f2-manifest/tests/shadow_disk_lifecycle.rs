#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Full Format 2.0–2.5 manifest lifecycle stress test on `ShadowDisk`:
//! - Block 0 init + `MINL` inline fast-path -> >16 partitions multi-level CoW `PartDir`
//! - 550+ parts across partitions with `PartList` checkpoints & F2.1 delta log compaction
//! - `PartTail` (`PTAL` v2), in-place `SiftL0Bounds` widening, and tail relocation/rehoming
//! - `ScopeDir` (`SCPD`) CAS & lineage, `TierDir` (`TRDR`/`TRDI`) multi-level CoW B+tree,
//!   `PackOwners` (`POWN`), `ColDelta` -> `ColDeltaDir` (`CDDR` v2) promotion/overlay/remap,
//!   `KeyJournal` (`KJRN` v2) 16-slot ring + eviction + trim, `ManifestCache` zero-copy `Arc`,
//!   and full `check_manifest` (zero orphans, zero overlaps) + `inspect_manifest`.

use std::collections::HashSet;

use sift_f2_fsm::FsmHorizons;
use sift_f2_wire::caps::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SIFT_F21_LOG_MANIFEST,
    SiftAmKind,
};
use sift_f2_wire::page::SiftPageType;
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};

use sift_f2_manifest::{
    CheckOptions, ColDeltaPartMap, ColDeltaPatch, ColDeltaPrune, ColDeltaRecord, ColDeltaValue,
    ManifestCache, ManifestEdit, ManifestEngine, ManifestRoute, PartEditBatch,
    SIFT_CDLA_INDEXED_DIR, SIFT_KJ_DOM_ENTITY, SIFT_KJ_FL_AFTER, SIFT_KJ_FL_BEFORE,
    SIFT_KJ_OP_UPDATE, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_NONEMPTY,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE, SIFT_TIER_OBJ_V2,
    SIFT_TIER_REMOTE_ONLY, SiftBound, SiftColDeltaAnchor, SiftColDeltaEntryHdr, SiftKeyJrnlEdit,
    SiftL0Bounds, SiftManifestScopeRef, SiftPartDesc, SiftTierPartRef, SiftTierRefV2, TierOp,
    append_col_delta_page, append_journal_edits, cd_att_bit, check_manifest, create_key_journal,
    find_tier, find_tier_batch, inspect_manifest, part_pack_flags, query_journal_dirty_keys,
    read_col_delta_chain, read_part_tail, read_partlist, read_scope_dir, read_tier_dir,
    remap_col_delta_records, trim_key_journal, widen_part_tail_l0_bounds,
};

fn alloc_dummy_part_page(
    disk: &ShadowDisk,
    engine: &ManifestEngine<'_, ShadowDisk, sift_f2_fsm::ShadowDiskLifecycle<'_>>,
    horizons: &FsmHorizons,
    page_type: SiftPageType,
    part_id: u32,
    gen_id: u64,
) -> BlockNo {
    let ext = engine.fsm().alloc_meta_page(horizons).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), page_type as u16, 0, part_id, gen_id);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::PartHeader, gen_id);
    blk
}

#[test]
fn full_manifest_lifecycle_550_parts_and_all_aux_directories() {
    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    // Use compact tier caps (8/4) to exercise multi-level CoW TierDir B+tree cleanly,
    // and leaf_cap=12 / int_cap=4 on PartDir to force 3+ levels alongside 550+ parts!
    let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null())
        .with_dir_caps(12, 4)
        .with_tier_caps(8, 4)
        .with_delta_compact_depth(6);
    let mut horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };

    // 1. Initialize relation with PartTail + PackOwners + F2.1 Log Manifest.
    let _ = engine
        .init_relation(
            SiftAmKind::Col,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_PART_TAIL | SIFT_COMPAT_PACK_OWNERS | SIFT_F21_LOG_MANIFEST,
            0,
            0x1234_ABCD,
            0,
        )
        .unwrap();
    disk.assert_strict_conservation();
    let meta0 = engine.read_meta().unwrap();
    assert!(meta0.inline_entries.is_some());
    let (_, _, pages_inline) = engine.find_key(&SiftBound::pack_i64(50)).unwrap();
    assert_eq!(
        pages_inline, 0,
        "MINL inline lookup must read 0 extra pages"
    );
    let chk0 = check_manifest(
        &disk,
        RelHandle::null(),
        engine.fsm(),
        CheckOptions::default(),
    )
    .unwrap();
    assert_eq!(chk0.npartitions, 1);

    // 2. Pre-split into 24 partitions (> 16 => drops MINL inline, builds multi-level CoW PartDir!).
    let split_keys: Vec<_> = (1..=23).map(|i| SiftBound::pack_i64(i * 1_000)).collect();
    let (_first_id, _) = engine.split_empty(&split_keys, &horizons).unwrap();
    disk.assert_strict_conservation();
    let meta_split = engine.read_meta().unwrap();
    assert_eq!(meta_split.data.npartitions, 24);
    assert!(meta_split.inline_entries.is_none());
    assert!(meta_split.data.partdir_level >= 1);

    // Route cursor cache test across partitions.
    let mut route = ManifestRoute::default();
    let r_a = route
        .route(&disk, RelHandle::null(), &SiftBound::pack_i64(2_500))
        .unwrap();
    let r_b = route
        .route(&disk, RelHandle::null(), &SiftBound::pack_i64(2_750))
        .unwrap();
    assert_eq!(r_a.part_id, r_b.part_id);
    let r_c = route
        .route(&disk, RelHandle::null(), &SiftBound::pack_i64(15_500))
        .unwrap();
    assert_ne!(r_a.part_id, r_c.part_id);

    // 3. Insert 550+ parts across the 24 partitions (mixing checkpoints, F2.1 delta log
    //    pages + automatic compaction, packed inline parts with PackOwners, and remote TierDir parts).
    let (_, dir_now) = engine.read_directory().unwrap();
    assert_eq!(dir_now.entries.len(), 24);

    let mut total_inserted = 0usize;
    let mut remote_gens = Vec::new();

    // Allocate 4 shared packed-part blocks (up to 16 slots each = 64 packed parts).
    let mut packed_blks = Vec::new();
    for i in 0..4u64 {
        let pblk = alloc_dummy_part_page(
            &disk,
            &engine,
            &horizons,
            SiftPageType::PackedPart,
            0,
            90_000 + i,
        );
        packed_blks.push(pblk);
    }

    // Batch-insert 20 base parts into every partition (24 * 20 = 480 parts) in 4 multi-partition batches.
    for batch_idx in 0..4usize {
        let mut batch = PartEditBatch::default();
        for p_offset in 0..6usize {
            let pidx = batch_idx * 6 + p_offset;
            let ent = dir_now.entries[pidx];
            let base_key = (pidx as i64) * 1_000;
            let mut add_parts = Vec::new();
            for j in 0..20usize {
                let pgen = engine.new_gen(1).unwrap();
                let lo = SiftBound::pack_i64(base_key + (j as i64) * 10);
                let hi = SiftBound::pack_i64(base_key + (j as i64) * 10 + 9);
                let is_packed = pidx < 4 && j < 12;
                let is_remote = pidx >= 18 && j < 12; // 6 * 12 = 72 remote parts -> multi-level TierDir!
                let (hblk, flags, ext_flags) = if is_packed {
                    (
                        packed_blks[pidx].as_u32(),
                        ((SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16)
                            | part_pack_flags(j as u16),
                        0u8,
                    )
                } else if is_remote {
                    let mut tref = SiftTierPartRef {
                        part_gen: pgen,
                        part_id: ent.part_id as u32,
                        flags: SIFT_TIER_REMOTE_ONLY,
                        byte_len: 65_536,
                        header_len: 8192,
                        policy_id: 1,
                        rel_number: 42,
                        tiered_at: 1_000_000,
                        ..SiftTierPartRef::default()
                    };
                    if j % 2 == 0 {
                        tref.set_v2_locator(&SiftTierRefV2 {
                            root_off: 60_000,
                            root_len: 5_536,
                            root_crc32c: 0x1122_3344,
                            root_digest: pgen,
                        });
                        assert_ne!(tref.flags & SIFT_TIER_OBJ_V2, 0);
                    }
                    batch.tier_ops.push(TierOp::Set(tref));
                    remote_gens.push(pgen);
                    (
                        BlockNo::INVALID.as_u32(),
                        (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
                        SIFT_PART_EXT_REMOTE,
                    )
                } else {
                    let h = alloc_dummy_part_page(
                        &disk,
                        &engine,
                        &horizons,
                        SiftPageType::PartHdr,
                        ent.part_id as u32,
                        pgen,
                    );
                    (
                        h.as_u32(),
                        (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
                        0u8,
                    )
                };
                add_parts.push(SiftPartDesc {
                    part_gen: pgen,
                    level: if j < 2 { 0 } else { 1 },
                    ext_flags,
                    flags,
                    header_blk: hblk,
                    min_xid: 50,
                    max_xid: 60,
                    nrows: 100,
                    ndead: 5,
                    nbytes: if is_packed { 1024 } else { 4096 },
                    key_lo: lo,
                    key_hi: hi,
                    time_min: [1_000 + (j as i64) * 10, i64::MAX],
                    time_max: [1_000 + (j as i64) * 10 + 9, i64::MIN],
                    ..SiftPartDesc::default()
                });
                total_inserted += 1;
            }
            batch.edits.push(ManifestEdit {
                part_id: ent.part_id,
                key_lo: ent.key_lo,
                add_parts,
                ..ManifestEdit::default()
            });
        }
        let _ = engine.commit_batch(&batch, &horizons).unwrap();
    }

    // 4. Exercise F2.1 delta log append (8 commits -> crosses compact depth 6, compacts automatically!)
    //    adding 80 more parts (total 560 parts!), plus updating and dropping parts!
    let target_part_key = SiftBound::pack_i64(5_000);
    let (mut target_ent, _, _) = engine.find_key(&target_part_key).unwrap();
    let mut dropped_count = 0usize;
    let mut prev_added_gen = 0u64;
    for step in 0..8usize {
        let mut adds = Vec::new();
        for k in 0..10usize {
            let pgen = engine.new_gen(1).unwrap();
            let h = alloc_dummy_part_page(
                &disk,
                &engine,
                &horizons,
                SiftPageType::PartHdr,
                target_ent.part_id as u32,
                pgen,
            );
            adds.push(SiftPartDesc {
                part_gen: pgen,
                level: 0,
                flags: (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
                header_blk: h.as_u32(),
                min_xid: 60,
                max_xid: 65,
                nrows: 50,
                ndead: 0,
                nbytes: 2048,
                key_lo: SiftBound::pack_i64(5_200 + (step as i64) * 50 + (k as i64)),
                key_hi: SiftBound::pack_i64(5_200 + (step as i64) * 50 + (k as i64)),
                time_min: [2_000, i64::MAX],
                time_max: [2_100, i64::MIN],
                ..SiftPartDesc::default()
            });
            total_inserted += 1;
        }
        let mut drops = Vec::new();
        let mut rel_exts = Vec::new();
        if step == 3 && prev_added_gen != 0 {
            let cur_pl = read_partlist(&disk, RelHandle::null(), &target_ent, 256).unwrap();
            let victim = cur_pl
                .parts
                .iter()
                .find(|p| p.part_gen == prev_added_gen)
                .unwrap();
            drops.push(victim.part_gen);
            rel_exts.push(sift_host::ExtentRange::single(BlockNo::new(victim.header_blk)).unwrap());
            dropped_count += 1;
        }
        prev_added_gen = adds[0].part_gen;
        let edit = ManifestEdit {
            part_id: target_ent.part_id,
            key_lo: target_ent.key_lo,
            drop_gens: drops,
            add_parts: adds,
            allow_delta_log: true,
            release_extents: rel_exts,
            safe_xid: 105,
            ..ManifestEdit::default()
        };
        let _ = engine.commit_edit(&edit, &horizons).unwrap();
        let (refreshed, _, _) = engine.find_key(&target_part_key).unwrap();
        target_ent = refreshed;
    }

    // 5. Exercise PartTail (PTAL v2), in-place L0Bounds widening, and ColDelta -> CDDR v2 promotion!
    let (p1_ent, _, _) = engine.find_key(&SiftBound::pack_i64(1_000)).unwrap();
    let p1_pl = read_partlist(&disk, RelHandle::null(), &p1_ent, 256).unwrap();
    let sample_part_gen = p1_pl.parts[0].part_gen;
    let l0_blk = alloc_dummy_part_page(
        &disk,
        &engine,
        &horizons,
        SiftPageType::L0Slab,
        p1_ent.part_id as u32,
        77_001,
    );

    // Build a 5-page ColDelta chain (automatically promotes flat chain to CDDR v2 on page 5!).
    let mut cd_anchor = SiftColDeltaAnchor::none();
    for pg in 0..5u32 {
        let dgen = engine.new_gen(1).unwrap();
        let dir_gen = engine.new_gen(1).unwrap();
        let rec = ColDeltaRecord {
            hdr: SiftColDeltaEntryHdr {
                part_gen: sample_part_gen,
                granule_id: pg,
                tid_blk: 10 + pg,
                tid_off: 1,
                row_ordinal: pg as u16,
                rec_bytes: 0,
                ncols: 1,
                flags: 0,
                xmin: 80 + pg,
                cid: 0,
            },
            cols: vec![ColDeltaPatch {
                attnum: 2 + (pg as i16),
                value: ColDeltaValue::Int(1_000 + i64::from(pg)),
                tag: 0,
                key_absent: false,
                group_replace: false,
            }],
        };
        let (next_a, _) = append_col_delta_page(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            &engine.lifecycle(),
            &horizons,
            p1_ent.part_id as u32,
            &cd_anchor,
            &[rec],
            dgen,
            dir_gen,
        )
        .unwrap();
        cd_anchor = next_a;
    }
    assert_ne!(cd_anchor.flags & SIFT_CDLA_INDEXED_DIR, 0);
    assert_eq!(cd_anchor.npages, 5);

    // Verify pruned CDDR read & snapshot overlay & compaction remap.
    let pruned = read_col_delta_chain(
        &disk,
        RelHandle::null(),
        p1_ent.part_id as u32,
        &cd_anchor,
        Some(&ColDeltaPrune {
            part_gen: sample_part_gen,
            granule_range: Some((2, 3)),
            attnum_bloom: cd_att_bit(4),
        }),
        64,
    )
    .unwrap();
    assert_eq!(pruned.pages.len(), 1);
    let full_cd = read_col_delta_chain(
        &disk,
        RelHandle::null(),
        p1_ent.part_id as u32,
        &cd_anchor,
        None,
        64,
    )
    .unwrap();
    let overlay = ColDeltaPartMap::build_from_chain(&full_cd, sample_part_gen, |_, _| true);
    assert!(overlay.touches(cd_att_bit(4)));
    assert_eq!(
        overlay.find_cell(2, 4, 2).unwrap().value,
        ColDeltaValue::Int(1_002)
    );
    let rewritten: HashSet<u64> = [sample_part_gen].into_iter().collect();
    let remapped = remap_col_delta_records(&full_cd, &rewritten, |tid| {
        Some((999_999, (tid >> 16) as u32, 7))
    });
    assert_eq!(remapped.len(), 5);
    assert_eq!(remapped[0].hdr.part_gen, 999_999);

    // Publish PartTail + ColDeltaAnchor + ScopeDir (with lineage ref) atomically!
    let scope0_blk =
        alloc_dummy_part_page(&disk, &engine, &horizons, SiftPageType::PartHdr, 0, 88_001);
    let lineage_blk =
        alloc_dummy_part_page(&disk, &engine, &horizons, SiftPageType::PartHdr, 0, 88_002);
    let tail_edit = ManifestEdit {
        part_id: p1_ent.part_id,
        key_lo: p1_ent.key_lo,
        set_l0_slab: Some((l0_blk, 1, 50)),
        set_l0_bounds: Some(SiftL0Bounds {
            time_min: [500, i64::MAX],
            time_max: [600, i64::MIN],
            key_lo: SiftBound::pack_i64(1_010),
            key_hi: SiftBound::pack_i64(1_020),
            flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
            key_sig: 1,
        }),
        set_col_delta: Some(cd_anchor),
        update_scopes: vec![
            SiftManifestScopeRef {
                scope_ord: 0,
                flags: SIFT_SCOPEREF_ACTIVE,
                pad: 0,
                header_blk: scope0_blk.as_u32(),
                meta_gen: 88_001,
            },
            SiftManifestScopeRef {
                scope_ord: SIFT_SCOPE_LINEAGE_ORD,
                flags: SIFT_SCOPEREF_LINEAGE,
                pad: 0,
                header_blk: lineage_blk.as_u32(),
                meta_gen: 88_002,
            },
        ],
        ..ManifestEdit::default()
    };
    let _ = engine.commit_edit(&tail_edit, &horizons).unwrap();

    // Widen PartTail L0Bounds in place (zero PartDir rewrite!).
    let (p1_after, _, _) = engine.find_key(&SiftBound::pack_i64(1_000)).unwrap();
    let tv_before = read_part_tail(&disk, RelHandle::null(), &p1_after).unwrap();
    assert!(tv_before.tail_blk.is_valid());
    let wide_res = widen_part_tail_l0_bounds(
        &disk,
        RelHandle::null(),
        tv_before.tail_blk,
        p1_after.part_id as u32,
        &SiftL0Bounds {
            time_min: [400, i64::MAX],
            time_max: [700, i64::MIN],
            key_lo: SiftBound::pack_i64(1_005),
            key_hi: SiftBound::pack_i64(1_090),
            flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
            key_sig: 1,
        },
    )
    .unwrap();
    assert!(wide_res.is_some());

    // ScopeDir CAS mismatch leaves ScopeDir untouched.
    let cas_fail = engine
        .commit_edit(
            &ManifestEdit {
                part_id: p1_after.part_id,
                key_lo: p1_after.key_lo,
                update_scopes: vec![SiftManifestScopeRef {
                    scope_ord: 0,
                    flags: SIFT_SCOPEREF_ACTIVE,
                    pad: 0,
                    header_blk: scope0_blk.as_u32(),
                    meta_gen: 99_999,
                }],
                expect_scopes: Some(vec![SiftManifestScopeRef {
                    scope_ord: 0,
                    flags: SIFT_SCOPEREF_ACTIVE,
                    pad: 0,
                    header_blk: scope0_blk.as_u32(),
                    meta_gen: 12_345, // wrong expected gen
                }]),
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();
    assert!(!cas_fail.scope_applied);

    // 6. Exercise KeyJournal (KJRN v2) create, append across slots, dirty-key query, and trim.
    let (jrnl_blk, _, _) = create_key_journal(
        &disk,
        RelHandle::null(),
        engine.fsm(),
        &engine.lifecycle(),
        &horizons,
        1,
        10,
        true,
    )
    .unwrap();
    let edits: Vec<SiftKeyJrnlEdit> = (0..32i64)
        .map(|k| SiftKeyJrnlEdit {
            xid: 20 + (k as u32 % 4),
            flags: SIFT_KJ_FL_BEFORE | SIFT_KJ_FL_AFTER,
            operation: SIFT_KJ_OP_UPDATE,
            domain: SIFT_KJ_DOM_ENTITY,
            spec: 1,
            before_key: k,
            after_key: k + 1000,
        })
        .collect();
    append_journal_edits(&disk, RelHandle::null(), jrnl_blk, 22, 0b101, &edits).unwrap();
    let dirty = query_journal_dirty_keys(&disk, RelHandle::null(), jrnl_blk, 20)
        .unwrap()
        .unwrap();
    assert!(dirty.contains(&0) && dirty.contains(&1031));
    assert!(
        query_journal_dirty_keys(&disk, RelHandle::null(), jrnl_blk, 5)
            .unwrap()
            .is_none(),
        "since_xid below trim must signal fallback"
    );
    let trimmed = trim_key_journal(&disk, RelHandle::null(), jrnl_blk, 22).unwrap();
    assert!(trimmed > 0);

    // 7. Verify TierDir O(log N) point & batch lookups.
    let meta_cur = engine.read_meta().unwrap();
    let tier_all = read_tier_dir(&disk, RelHandle::null(), &meta_cur.data).unwrap();
    assert_eq!(tier_all.refs.len(), remote_gens.len());
    let (found_one, pages_one) =
        find_tier(&disk, RelHandle::null(), &meta_cur.data, remote_gens[35]).unwrap();
    assert_eq!(found_one.unwrap().part_gen, remote_gens[35]);
    assert!(pages_one <= 4);
    let (batch_res, _) = find_tier_batch(
        &disk,
        RelHandle::null(),
        &meta_cur.data,
        &[
            remote_gens[0],
            999_999_999,
            remote_gens[remote_gens.len() - 1],
        ],
    )
    .unwrap();
    assert!(batch_res[0].is_some() && batch_res[1].is_none() && batch_res[2].is_some());

    // 8. Exercise ManifestCache zero-copy Arc hit & incremental refresh!
    let mut cache = ManifestCache::new(16 * 1024 * 1024);
    let snap1 = cache.get_or_refresh(&disk, RelHandle::null(), 1).unwrap();
    let snap1_hit = cache.get_or_refresh(&disk, RelHandle::null(), 1).unwrap();
    assert!(std::sync::Arc::ptr_eq(&snap1, &snap1_hit));
    assert_eq!(cache.stats().hits, 1);

    // 9. Rehome high manifest/tail blocks & reclaim structural queue, then full check + inspect!
    let cutoff = BlockNo::new(
        meta_cur
            .data
            .partdir_root_blk
            .min(tv_before.tail_blk.as_u32()),
    );
    let rehomed = engine
        .rehome_manifest_above(cutoff, &horizons)
        .unwrap()
        .expect("cutoff includes partdir root and PartTail so rehome must commit");
    assert!(rehomed.manifest_version > snap1.manifest_version);
    horizons.struct_epoch_floor = u64::MAX;
    horizons.standby_replay_lsn = u64::MAX;
    horizons.horizon_xid = 200;
    let _ = engine.fsm().reclaim_struct_batch(&horizons, 64).unwrap();
    let _ = engine.fsm().reclaim(&horizons).unwrap();

    // Refresh cache after rehome and verify incremental refresh succeeded.
    let snap2 = cache.get_or_refresh(&disk, RelHandle::null(), 1).unwrap();
    assert_eq!(snap2.manifest_version, rehomed.manifest_version);
    assert_eq!(cache.stats().refreshes, 1);
    assert_eq!(
        read_scope_dir(&disk, RelHandle::null(), &engine.read_meta().unwrap().data)
            .unwrap()
            .refs
            .len(),
        2
    );

    // Final strict ShadowDisk conservation + full sift.check() (with orphan detection!) + inspect!
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    let report = check_manifest(
        &disk,
        RelHandle::null(),
        engine.fsm(),
        CheckOptions::default(),
    )
    .unwrap();
    assert_eq!(report.npartitions, 24);
    assert_eq!(report.total_parts, (total_inserted - dropped_count) as u64);
    assert_eq!(report.nscopes, 2);
    assert_eq!(report.nremote_parts, remote_gens.len() as u64);
    assert!(report.orphan_blocks.is_empty());

    let insp = inspect_manifest(&disk, RelHandle::null(), engine.fsm()).unwrap();
    assert_eq!(insp.total_parts, report.total_parts);
    assert!(insp.has_key_journal);
    assert_eq!(insp.npacked_blocks, 4);
    assert!(insp.npart_tails >= 1);
    assert!(!insp.blocks_by_kind.is_empty());
}
