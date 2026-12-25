#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Crash-at-every-WAL-commit (`ShadowDisk::clone_at_lsn`), concurrent `StandbyView`
//! consistency, and exhaustive corruption detection tests for `sift-f2-manifest`.

use sift_abi::SiftStatus;
use sift_f2_fsm::{FsmEngine, FsmHorizons};
use sift_f2_wire::caps::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SIFT_F21_LOG_MANIFEST,
    SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{
    BlockNo, BlockOwnerKind, ExtentRange, Host, NoopPageValidator, RelHandle, ShadowDisk,
    SiftPageValidator, XlogGuard, init_sift_page,
};

use sift_f2_manifest::{
    CheckOptions, ManifestCache, ManifestEdit, ManifestEngine, SIFT_PART_EXT_REMOTE,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0, SIFT_SCOPEREF_ACTIVE,
    SIFT_TIER_REMOTE_ONLY, SiftBound, SiftManifestScopeRef, SiftPartDesc, SiftTierPartRef, TierOp,
    ZERO_BOUND, check_key_journal, check_manifest, create_key_journal, part_pack_flags,
    read_partlist, read_range, read_scope_dir, read_tier_dir,
};

fn alloc_header(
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

fn raw_overwrite_block(disk: &ShadowDisk, blk: BlockNo, mutate: impl FnOnce(&mut [u8; BLCKSZ])) {
    let mut page = [0u8; BLCKSZ];
    disk.read_page(RelHandle::null(), blk.as_u32(), &mut page)
        .unwrap();
    mutate(&mut page);
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let _ = tx.register_full_page(blk, &page).unwrap();
    let _ = tx.commit(&NoopPageValidator).unwrap();
}

#[test]
fn crash_at_every_wal_commit_and_standby_view_consistency() {
    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null())
        .with_dir_caps(4, 3)
        .with_tier_caps(4, 3)
        .with_delta_compact_depth(3);
    let mut horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };

    // 1. Init relation.
    let _ = engine
        .init_relation(
            SiftAmKind::Col,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_PART_TAIL | SIFT_COMPAT_PACK_OWNERS | SIFT_F21_LOG_MANIFEST,
            0,
            77,
            0,
        )
        .unwrap();

    // 2. Split into 6 partitions.
    let split_keys: Vec<_> = (1..=5).map(|i| SiftBound::pack_i64(i * 100)).collect();
    let _ = engine.split_empty(&split_keys, &horizons).unwrap();

    // 3. Add parts (including packed + remote + delta log + ScopeDir + PartTail).
    let packed_blk = alloc_header(&disk, &engine, &horizons, SiftPageType::PackedPart, 0, 5000);
    let scope_blk = alloc_header(&disk, &engine, &horizons, SiftPageType::PartHdr, 0, 5001);
    let l0_blk = alloc_header(&disk, &engine, &horizons, SiftPageType::L0Slab, 1, 5002);

    let (p1, _, _) = engine.find_key(&SiftBound::pack_i64(10)).unwrap();
    for step in 0..4usize {
        let pgen = engine.new_gen(1).unwrap();
        let part = SiftPartDesc {
            part_gen: pgen,
            level: 1,
            flags: ((SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16)
                | part_pack_flags(step as u16),
            header_blk: packed_blk.as_u32(),
            min_xid: 50,
            max_xid: 55,
            nrows: 40,
            ndead: 1,
            nbytes: 512,
            key_lo: SiftBound::pack_i64((step as i64) * 10),
            key_hi: SiftBound::pack_i64((step as i64) * 10 + 5),
            time_min: [100, i64::MAX],
            time_max: [200, i64::MIN],
            ..SiftPartDesc::default()
        };
        let mut edit = ManifestEdit {
            part_id: p1.part_id,
            key_lo: p1.key_lo,
            add_parts: vec![part],
            allow_delta_log: true,
            ..ManifestEdit::default()
        };
        if step == 0 {
            edit.set_l0_slab = Some((l0_blk, 1, 10));
            edit.update_scopes = vec![SiftManifestScopeRef {
                scope_ord: 0,
                flags: SIFT_SCOPEREF_ACTIVE,
                pad: 0,
                header_blk: scope_blk.as_u32(),
                meta_gen: 5001,
            }];
        }
        let _ = engine.commit_edit(&edit, &horizons).unwrap();
    }

    // Add remote parts on partition 2 to exercise TierDir commits.
    let (p2, _, _) = engine.find_key(&SiftBound::pack_i64(150)).unwrap();
    let mut tier_ops = Vec::new();
    let mut remote_parts = Vec::new();
    for j in 0..6u64 {
        let pgen = engine.new_gen(1).unwrap();
        tier_ops.push(TierOp::Set(SiftTierPartRef {
            part_gen: pgen,
            part_id: p2.part_id as u32,
            flags: SIFT_TIER_REMOTE_ONLY,
            byte_len: 16_384,
            header_len: 8192,
            ..SiftTierPartRef::default()
        }));
        remote_parts.push(SiftPartDesc {
            part_gen: pgen,
            level: 2,
            ext_flags: SIFT_PART_EXT_REMOTE,
            flags: (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
            header_blk: BlockNo::INVALID.as_u32(),
            min_xid: 50,
            max_xid: 55,
            nrows: 100,
            ndead: 0,
            nbytes: 16_384,
            key_lo: SiftBound::pack_i64(100 + (j as i64) * 10),
            key_hi: SiftBound::pack_i64(100 + (j as i64) * 10 + 9),
            time_min: [10, i64::MAX],
            time_max: [20, i64::MIN],
            ..SiftPartDesc::default()
        });
    }
    let _ = engine
        .commit_edit(
            &ManifestEdit {
                part_id: p2.part_id,
                key_lo: p2.key_lo,
                add_parts: remote_parts,
                tier_ops,
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();

    // Create KeyJournal & merge two empty neighbouring partitions (5 & 6).
    let _ = create_key_journal(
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
    let (_, cur_dir) = engine.read_directory().unwrap();
    let last_idx = cur_dir.entries.len() - 1;
    let _ = engine
        .merge_partitions(
            cur_dir.entries[last_idx - 1].part_id,
            cur_dir.entries[last_idx].part_id,
            &horizons,
        )
        .unwrap();

    // Reclaim structural queue safely (only after standby catches up in real life; here we keep
    // all historical snapshots intact in ShadowDisk's LSN history).
    horizons.struct_epoch_floor = u64::MAX;
    horizons.standby_replay_lsn = u64::MAX;
    let _ = engine.fsm().reclaim_struct_batch(&horizons, 64).unwrap();

    let final_lsn = disk.current_lsn();
    assert!(
        final_lsn >= 30,
        "expected >= 30 WAL commits, got {final_lsn}"
    );

    // Verify EVERY single historical WAL commit LSN 1..=final_lsn!
    let mut standby_cache = ManifestCache::default();
    for lsn in 1..=final_lsn {
        // A. Crash-recovery snapshot check (`clone_at_lsn`): zero corrupt roots at any LSN!
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        let crash_fsm = FsmEngine::on_shadow_disk(&crashed, RelHandle::null());
        let crash_check = check_manifest(
            &crashed,
            RelHandle::null(),
            &crash_fsm,
            CheckOptions {
                check_fsm: true,
                check_orphans: false,
            },
        )
        .unwrap();
        assert!(crash_check.npartitions >= 1);

        // B. Concurrent read-only StandbyView check: zero panics & zero on-disk UAFs!
        let standby = disk.standby_view(lsn).unwrap();
        let smeta =
            sift_f2_manifest::MetaPage::read(&standby, RelHandle::null(), None, false).unwrap();
        let smr = read_range(
            &standby,
            RelHandle::null(),
            &smeta,
            None,
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(smr.entries.len() as u32, smeta.data.npartitions);
        for ent in &smr.entries {
            let pl = read_partlist(&standby, RelHandle::null(), ent, 256).unwrap();
            assert_eq!(pl.parts.len() as u32, ent.nparts);
        }
        let _ = read_scope_dir(&standby, RelHandle::null(), &smeta.data).unwrap();
        let _ = read_tier_dir(&standby, RelHandle::null(), &smeta.data).unwrap();
        let _ = check_key_journal(
            &standby,
            RelHandle::null(),
            BlockNo::new(smeta.data.jrnl_blk),
            smeta.data.high_water,
        )
        .unwrap();
        let _ = standby_cache
            .get_or_refresh(&standby, RelHandle::null(), 1)
            .unwrap();
    }

    // Final quiescent full check WITH orphan detection must also pass cleanly.
    let final_report = check_manifest(
        &disk,
        RelHandle::null(),
        engine.fsm(),
        CheckOptions::default(),
    )
    .unwrap();
    assert!(final_report.orphan_blocks.is_empty());
}

fn setup_populated_disk() -> (ShadowDisk, FsmHorizons) {
    let disk = ShadowDisk::new();
    let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
    let horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };
    let _ = engine
        .init_relation(
            SiftAmKind::Col,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_PART_TAIL | SIFT_COMPAT_PACK_OWNERS,
            0,
            1,
            0,
        )
        .unwrap();
    let _ = engine
        .split_empty(&[SiftBound::pack_i64(100)], &horizons)
        .unwrap();
    let h1 = alloc_header(&disk, &engine, &horizons, SiftPageType::PartHdr, 1, 10);
    let _ = engine
        .commit_edit(
            &ManifestEdit {
                part_id: 1,
                key_lo: ZERO_BOUND,
                add_parts: vec![SiftPartDesc {
                    part_gen: 10,
                    level: 1,
                    flags: (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
                    header_blk: h1.as_u32(),
                    min_xid: 10,
                    max_xid: 10,
                    nrows: 10,
                    ndead: 0,
                    nbytes: 4096,
                    key_lo: SiftBound::pack_i64(1),
                    key_hi: SiftBound::pack_i64(50),
                    time_min: [1, i64::MAX],
                    time_max: [2, i64::MIN],
                    ..SiftPartDesc::default()
                }],
                ..ManifestEdit::default()
            },
            &horizons,
        )
        .unwrap();
    (disk, horizons)
}

#[test]
fn corruption_detection_rejects_magic_crc_fences_overlaps_and_orphans() {
    // 1. Bad Block 0 magic -> ErrCorruptIndex.
    {
        let (disk, _) = setup_populated_disk();
        let fsm = FsmEngine::on_shadow_disk(&disk, RelHandle::null());
        raw_overwrite_block(&disk, BlockNo::META, |p| {
            p[SIFT_PAGE_DATA_OFFSET] ^= 0xFF;
        });
        let err =
            check_manifest(&disk, RelHandle::null(), &fsm, CheckOptions::default()).unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }

    // 2. Bad CRC32C bit-flip on PartDir root -> ErrCorruptIndex.
    {
        let (disk, _) = setup_populated_disk();
        let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
        let root_blk = BlockNo::new(engine.read_meta().unwrap().data.partdir_root_blk);
        raw_overwrite_block(&disk, root_blk, |p| {
            p[SIFT_PAGE_DATA_OFFSET + 40] ^= 0x01;
        });
        let err = check_manifest(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            CheckOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }

    // 3. Bad magic on PartList page -> ErrCorruptIndex.
    {
        let (disk, _) = setup_populated_disk();
        let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
        let (p1, _, _) = engine.find_key(&ZERO_BOUND).unwrap();
        raw_overwrite_block(&disk, BlockNo::new(p1.manifest_blk), |p| {
            p[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4]
                .copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        });
        let err = check_manifest(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            CheckOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }

    // 4. Broken PartDir fence order (swap partition 1 & 2 fences + reseal PartDir) -> ErrCorruptIndex.
    {
        let (disk, _) = setup_populated_disk();
        let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
        let meta = engine.read_meta().unwrap();
        let root_blk = BlockNo::new(meta.data.partdir_root_blk);
        let mut ents = meta.inline_entries.clone().unwrap();
        // Corrupt fence: gap between partition 0 key_hi (90) and partition 1 key_lo (100).
        ents[0].key_hi = SiftBound::pack_i64(90);
        raw_overwrite_block(&disk, root_blk, |p| {
            sift_f2_manifest::format_partdir_leaf(p, meta.data.manifest_version, &ents).unwrap();
        });
        // Also update Block 0 inline summary so MINL check doesn't trip first; fence check must trip!
        let mut m2 = meta;
        m2.set_inline_entries(Some(ents)).unwrap();
        let _ = m2.write_delta(&disk, RelHandle::null()).unwrap();
        let err = check_manifest(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            CheckOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }

    // 5. Overlapping extents: two non-packed parts claiming the exact same header_blk -> ErrCorruptIndex.
    {
        let (disk, horizons) = setup_populated_disk();
        let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
        let (p1, _, _) = engine.find_key(&ZERO_BOUND).unwrap();
        let pl1 = read_partlist(&disk, RelHandle::null(), &p1, 64).unwrap();
        let dup_hdr = pl1.parts[0].header_blk;
        let _ = engine
            .commit_edit(
                &ManifestEdit {
                    part_id: 2,
                    key_lo: SiftBound::pack_i64(100),
                    add_parts: vec![SiftPartDesc {
                        part_gen: 11,
                        level: 1,
                        flags: (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME0) as u16,
                        header_blk: dup_hdr,
                        min_xid: 10,
                        max_xid: 10,
                        nrows: 10,
                        ndead: 0,
                        nbytes: 4096,
                        key_lo: SiftBound::pack_i64(100),
                        key_hi: SiftBound::pack_i64(150),
                        time_min: [1, i64::MAX],
                        time_max: [2, i64::MIN],
                        ..SiftPartDesc::default()
                    }],
                    ..ManifestEdit::default()
                },
                &horizons,
            )
            .unwrap();
        let err = check_manifest(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            CheckOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }

    // 6. Orphaned block detection: allocate a data extent and never reference it -> ErrCorruptIndex.
    {
        let (disk, horizons) = setup_populated_disk();
        let engine = ManifestEngine::on_shadow_disk(&disk, RelHandle::null());
        let orphan_ext = engine.fsm().alloc_extent(2, &horizons).unwrap();
        let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
        for blk in orphan_ext.blocks() {
            let s = tx.register_full(blk).unwrap();
            init_sift_page(tx.page_mut(s), SiftPageType::Data as u16, 0, 1, 999);
        }
        let proof = tx.commit(&SiftPageValidator).unwrap();
        let _: ExtentRange =
            disk.promote_to_live(orphan_ext, &proof, BlockOwnerKind::PartData, 999);

        // Without orphan check it passes; WITH orphan check it rejects the leaked blocks!
        assert!(
            check_manifest(
                &disk,
                RelHandle::null(),
                engine.fsm(),
                CheckOptions {
                    check_fsm: true,
                    check_orphans: false,
                },
            )
            .is_ok()
        );
        let err = check_manifest(
            &disk,
            RelHandle::null(),
            engine.fsm(),
            CheckOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    }
}
