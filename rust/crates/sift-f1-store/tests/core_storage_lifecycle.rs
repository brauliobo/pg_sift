#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::format::SIFT_KEY_DESC;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_f1_store::dir_substrate::dirchain::{
    Block1Directory, ChainBelowMode, ChainCaps, DirChainMemo, DirPart,
};
use sift_f1_store::dir_substrate::freelist::{
    FreeListPage, FreeProfile, FreelistAllocator, free_below, freelist_stats, recycle_and_coalesce,
    verify_freelist_extents, walk_freelist, write_freelist_chain,
};
use sift_f1_store::dir_substrate::live::{
    LiveUnit, SIFT_LIVE2_BOUNDS_MAX, SiftLive2BoundEntry, SiftLive2Dead, dir_clear_order,
    live1_audit, live1_bits, live1_clear, live1_dirty, live1_ndead, live1_repair, live1_write,
    live2_bounds_cap, live2_bounds_checksum, live2_bounds_header, live2_bounds_read, live2_clear,
    live2_dead_all, live2_dead_fields, live2_dirty, live2_header, live2_region, live2_set_bounds,
    live2_set_dead, live2_write, payload_pages,
};
use sift_f1_store::dir_substrate::space::{
    RelocMap, ShrinkLayout, plan_tail_truncate, relocate_extents, store_extent_map,
};
use sift_f1_store::dir_substrate::store::{
    StreamReader, StreamWriter, find_orphans, init_store, publish_dir, read_dir, read_meta,
    read_seghdr, reserve_gen, verify_store, write_meta_page, write_seghdr,
};
use sift_f1_store::dir_substrate::wire::{
    SIFT_CHAIN_REF_SIZE, SIFT_FORMAT_MINOR_DIRCHAIN, SIFT_META_BASE_SIZE, SIFT_META_FULL_SIZE,
    SIFT_SEG_ENTRY_SIZE, SIFT_SEG_SCOPE, SiftBound, SiftChainRef, SiftComp, SiftFreeExtent,
    SiftKeyRange, SiftMetaPage, SiftPageType, SiftRange, SiftSectionRef, SiftSegEntry,
    SiftSegHeader, SiftSegKind, WireCursor, range_span,
};
use sift_host::{
    BlockNo, BlockOwnerKind, ExtentRange, Host, RelHandle, ShadowDisk, SiftPageValidator,
    XlogGuard, init_sift_page,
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

fn make_bound(v: i64) -> [u8; 40] {
    let mut b = SiftBound::empty();
    assert!(b.push_i64(v));
    b.pack()
}

#[test]
fn wire_struct_sizes_and_bound_ordering() {
    let base_meta = SiftMetaPage::default();
    assert!(!base_meta.is_extended());
    let enc_base = base_meta.encode();
    assert_eq!(enc_base.len(), SIFT_META_BASE_SIZE);
    assert_eq!(SiftMetaPage::decode(&enc_base).unwrap(), base_meta);

    let mut ext_meta = base_meta;
    ext_meta.inserted = 42;
    ext_meta.analyzer_config[..7].copy_from_slice(b"english");
    assert!(ext_meta.is_extended());
    let enc_ext = ext_meta.encode();
    assert_eq!(enc_ext.len(), SIFT_META_FULL_SIZE);
    assert_eq!(SiftMetaPage::decode(&enc_ext).unwrap(), ext_meta);

    let seg = SiftSegEntry {
        generation: 7,
        kind: SiftSegKind::Immutable as u8,
        format: 55,
        flags: SIFT_SEG_SCOPE,
        header_blk: 10,
        sb_lo: 0,
        sb_hi: 5,
        reserved: 1,
        pad: 2,
        ndocs: 1000,
        sum_dl: 9000,
        bytes: 65_536,
    };
    let mut sb = Vec::new();
    seg.encode(&mut sb);
    assert_eq!(sb.len(), SIFT_SEG_ENTRY_SIZE);
    assert_eq!(
        SiftSegEntry::decode(&mut WireCursor::new(&sb)).unwrap(),
        seg
    );

    let cref = SiftChainRef {
        blk: 99,
        n: 4,
        at: 1,
        generation: 12,
        lineage: 77,
        lo: make_bound(-50),
    };
    let mut cb = Vec::new();
    cref.encode(&mut cb);
    assert_eq!(cb.len(), SIFT_CHAIN_REF_SIZE);
    assert_eq!(
        SiftChainRef::decode(&mut WireCursor::new(&cb)).unwrap(),
        cref
    );

    // Verify SiftBound ASC / DESC / NULLS_FIRST / TID ordering & unpack validation.
    let mut b_neg = SiftBound::empty();
    assert!(b_neg.push_i64(-100));
    assert!(b_neg.push_tid(42));
    let mut b_pos = SiftBound::empty();
    assert!(b_pos.push_i64(100));
    let mut b_null = SiftBound::empty();
    assert!(b_null.push_null());
    assert!(b_neg < b_pos);
    assert!(b_pos < b_null);
    assert_eq!(b_neg.comp(0), SiftComp::Value(-100));
    assert_eq!(b_neg.tid(), Some(42));
    assert_eq!(b_null.comp(0), SiftComp::Null);

    let packed = b_neg.pack();
    assert_eq!(SiftBound::unpack(&packed), Some(b_neg));

    // Malformed packed bound (trailing garbage after zero) must fail.
    let mut bad = packed;
    bad[39] = 0xAA;
    assert_eq!(SiftBound::unpack(&bad), None);

    // DESC + NULLS_FIRST ordering.
    let mut nf_null = SiftBound::empty();
    nf_null.push_key_null(SIFT_KEY_NULLS_FIRST);
    let mut nf_hi = SiftBound::empty();
    nf_hi.push_key_i64(500, SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST);
    let mut nf_lo = SiftBound::empty();
    nf_lo.push_key_i64(10, SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST);
    assert!(nf_null < nf_hi);
    assert!(nf_hi < nf_lo);

    let bounds = vec![b_neg, b_pos, b_null];
    let mut qlo = SiftBound::empty();
    qlo.push_i64(0);
    let mut qhi = SiftBound::empty();
    qhi.push_i64(200);
    let span = range_span(&bounds, &SiftRange { lo: qlo, hi: qhi }, false);
    assert_eq!(span, (0, 2));
}

#[test]
fn dirchain_multi_level_range_prune_and_crash_at_lsn_recovery() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();

    // Allocate Block 0 (meta) & Block 1 (directory).
    let ext01 = disk.alloc_extent(2).unwrap();
    let mut meta = SiftMetaPage::default();
    let init_proof = init_store(&disk, rel, &meta).unwrap();
    disk.promote_to_live(ext01, &init_proof, BlockOwnerKind::Meta, 0);

    // Use tight caps to force flat -> level-1 -> level-2 transitions deterministically.
    let caps = ChainCaps {
        flat_max: 2,
        leaf_cap: 2,
        root_cap: 2,
    };

    // 1. Flat update (2 segments).
    let segs_flat: Vec<SiftSegEntry> = (1..=2)
        .map(|g| SiftSegEntry {
            generation: g,
            kind: SiftSegKind::ValRun as u8,
            header_blk: alloc_block_on_shadow(&disk).as_u32(),
            ..SiftSegEntry::default()
        })
        .collect();
    let res1 = publish_dir(
        &disk,
        rel,
        &mut meta,
        &segs_flat,
        &[],
        caps,
        0,
        ChainBelowMode::Strict,
        |_| Ok(Some(alloc_block_on_shadow(&disk))),
    )
    .unwrap();
    assert!(!res1.deferred);
    assert!(res1.new_chain_blocks.is_empty());
    let snap1 = read_dir(&disk, rel, None).unwrap();
    assert_eq!(snap1.segs, segs_flat);
    assert!(snap1.chain.is_none());

    // 2. Promote to level-2 chained directory (6 partitioned segments => 6 leaves => 3 interior nodes? Wait: root_cap=2 => max 4 leaves for level 2 -> use 4 partitioned segments with 1 each!).
    let segs_l2: Vec<SiftSegEntry> = (10..14)
        .map(|g| SiftSegEntry {
            generation: g,
            kind: SiftSegKind::ValRun as u8,
            header_blk: alloc_block_on_shadow(&disk).as_u32(),
            ..SiftSegEntry::default()
        })
        .collect();
    let parts_l2: Vec<DirPart> = (0..4)
        .map(|i| DirPart {
            lineage: (i as u64) + 100,
            first: i as u32,
            n: 1,
            lo: make_bound((i as i64) * 100),
        })
        .collect();
    let res2 = publish_dir(
        &disk,
        rel,
        &mut meta,
        &segs_l2,
        &parts_l2,
        caps,
        0,
        ChainBelowMode::Strict,
        |_| Ok(Some(alloc_block_on_shadow(&disk))),
    )
    .unwrap();
    assert!(!res2.deferred);
    assert!(meta.format_minor >= SIFT_FORMAT_MINOR_DIRCHAIN);

    let snap2 = read_dir(&disk, rel, None).unwrap();
    assert_eq!(snap2.segs, segs_l2);
    let chain = snap2.chain.as_ref().unwrap();
    assert_eq!(chain.level, 2);
    assert_eq!(chain.parts().len(), 4);

    // Memo cache hit/invalidation.
    let mut memo = DirChainMemo::new();
    memo.put(
        chain.root,
        u64::from(snap2.version),
        snap2.segs.clone(),
        chain.clone(),
    );
    assert!(memo.get(chain.root, u64::from(snap2.version)).is_some());
    memo.invalidate();
    assert!(memo.get(chain.root, u64::from(snap2.version)).is_none());

    // Range-pruned read: query [150, 250) should only load partitions covering 100..300 (segs 11 & 12).
    let mut lo = SiftBound::empty();
    lo.push_i64(150);
    let mut hi = SiftBound::empty();
    hi.push_i64(250);
    let pruned = read_dir(
        &disk,
        rel,
        Some(&SiftKeyRange {
            keys: SiftRange { lo, hi },
            shared: false,
        }),
    )
    .unwrap();
    assert!(pruned.partial);
    let pruned_gens: Vec<u64> = pruned.segs.iter().map(|s| s.generation).collect();
    assert_eq!(pruned_gens, vec![11, 12]);

    // ChainBelowMode::Defer returns deferred=true cleanly when no block is below `chain_below`.
    let defer_res = publish_dir(
        &disk,
        rel,
        &mut meta,
        &segs_l2,
        &parts_l2,
        caps,
        3,
        ChainBelowMode::Defer,
        |limit| {
            if limit.is_some() {
                Ok(None)
            } else {
                Ok(Some(alloc_block_on_shadow(&disk)))
            }
        },
    )
    .unwrap();
    assert!(defer_res.deferred);
    assert!(defer_res.proof.is_none());

    // ChainBelowMode::Strict returns Err when no block below `chain_below`.
    let strict_err = publish_dir(
        &disk,
        rel,
        &mut meta,
        &segs_l2,
        &parts_l2,
        caps,
        3,
        ChainBelowMode::Strict,
        |limit| {
            if limit.is_some() {
                Ok(None)
            } else {
                Ok(Some(alloc_block_on_shadow(&disk)))
            }
        },
    );
    assert!(strict_err.is_err());

    // ChainBelowMode::Fallback succeeds by falling back to normal allocation.
    let mut segs_l2_b = segs_l2.clone();
    segs_l2_b[3].ndocs = 999;
    let fb_res = publish_dir(
        &disk,
        rel,
        &mut meta,
        &segs_l2_b,
        &parts_l2,
        caps,
        3,
        ChainBelowMode::Fallback,
        |limit| {
            if limit.is_some() {
                Ok(None)
            } else {
                Ok(Some(alloc_block_on_shadow(&disk)))
            }
        },
    )
    .unwrap();
    assert!(!fb_res.deferred);
    assert!(!fb_res.retired_chain_extents.is_empty());

    // Crash-at-every-LSN recovery verification + StandbyView verification!
    for lsn in disk.snapshot_lsns() {
        if lsn == 0 {
            continue;
        }
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        crashed.verify_full_conservation();
        let snap = read_dir(&crashed, rel, None).unwrap();
        assert!(snap.version >= 1);
        let standby = disk.standby_view(lsn).unwrap();
        let s_snap = read_dir(&standby, rel, None).unwrap();
        assert_eq!(s_snap.version, snap.version);
        assert_eq!(s_snap.segs, snap.segs);
    }

    // Reserve generation P6 check.
    let g = reserve_gen(&disk, rel).unwrap();
    assert_eq!(g, 1);
    assert_eq!(read_meta(&disk, rel).unwrap().next_gen, 2);

    // Reject malformed Block 1 encoding.
    assert!(Block1Directory::decode(&[0u8; 4]).is_err());
}

#[test]
fn freelist_space_shrink_relocate_and_stream_io_on_shadow_disk() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();

    // Allocate 20 blocks upfront on ShadowDisk.
    let ext = disk.alloc_extent(20).unwrap();
    let mut meta = SiftMetaPage {
        high_water: 20,
        ..SiftMetaPage::default()
    };
    let proof = init_store(&disk, rel, &meta).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Meta, 0);

    // Write a segment byte stream spanning 2 extents across blocks [3, 4] and [7, 8] + header at 2 + live at 5.
    let payload_a = vec![0xABu8; 17_000]; // spans > 2 SIFT_PAGE_PAYLOAD (8152), uses blocks 3, 4, 7
    let mut alloc_seq = vec![BlockNo::new(3), BlockNo::new(4), BlockNo::new(7)].into_iter();
    let mut sw = StreamWriter::new(&disk, rel, 1, || Ok(alloc_seq.next().unwrap()));
    sw.write(&payload_a).unwrap();
    sw.align(64).unwrap();
    let off_b = sw.tell();
    sw.write(b"ALIGNED_TRAILER").unwrap();
    let extents = sw.finish().unwrap();
    assert_eq!(extents.len(), 2);

    let mut sr = StreamReader::new(&disk, rel, extents.clone(), 1);
    assert_eq!(sr.read_vec(0, payload_a.len()).unwrap(), payload_a);
    assert_eq!(sr.read_vec(off_b, 15).unwrap(), b"ALIGNED_TRAILER");
    sr.release();

    let live_run = live1_write(&disk, rel, 1, 2, 100, BlockNo::new(5)).unwrap();
    let seghdr = SiftSegHeader {
        generation: 1,
        ndocs: 100,
        live_first: live_run.first.as_u32(),
        live_npages: live_run.npages,
        sections: [SiftSectionRef::default(); 4],
        extents: extents.clone(),
        ..SiftSegHeader::default()
    };
    let _ = write_seghdr(&disk, rel, BlockNo::new(2), &seghdr).unwrap();
    let seg_entry = SiftSegEntry {
        generation: 1,
        kind: SiftSegKind::Immutable as u8,
        header_blk: 2,
        ndocs: 100,
        ..SiftSegEntry::default()
    };
    assert_eq!(
        read_seghdr(&disk, rel, &seg_entry).unwrap().extents,
        extents
    );

    // Remaining blocks [6], [8..=18] go on freelist page at block 19!
    let mut fl_alloc = FreelistAllocator::new(vec![
        SiftFreeExtent {
            start: 6,
            nblocks: 1,
            safexid: 0,
        },
        SiftFreeExtent {
            start: 8,
            nblocks: 5,
            safexid: 50,
        },
        SiftFreeExtent {
            start: 13,
            nblocks: 6,
            safexid: 100,
        },
    ]);
    verify_freelist_extents(&fl_alloc.records, 20).unwrap();

    // Horizon 40: only block 6 is reusable.
    let st40 = freelist_stats(1, &fl_alloc.records, 40, false);
    assert_eq!(st40.blocks, 12);
    assert_eq!(st40.reusable, 1);
    assert_eq!(free_below(&fl_alloc.records, 10, 1, 40, false), 1);

    // Horizon 100: recycle coalesces [8..13) + [13..19) -> [8..19) (11 blocks)!
    assert_eq!(fl_alloc.recycle(100), 2);
    assert_eq!(fl_alloc.records.len(), 2);
    assert_eq!(fl_alloc.records[1].start, 8);
    assert_eq!(fl_alloc.records[1].nblocks, 11);

    let profile = FreeProfile::build(&fl_alloc.records, 1, 100);
    assert_eq!(profile.free_below(12), 5); // blk 6 + blks 8..12

    // Persist freelist on block 19 and publish directory + metapage.
    let fl_head = write_freelist_chain(&disk, rel, &fl_alloc.records, &[BlockNo::new(19)]).unwrap();
    meta.freelist_head = fl_head;
    let _ = publish_dir(
        &disk,
        rel,
        &mut meta,
        &[seg_entry],
        &[],
        ChainCaps::default(),
        0,
        ChainBelowMode::Strict,
        |_| Ok(None),
    )
    .unwrap();

    // Full store verification & zero orphans!
    let referenced = verify_store(&disk, rel).unwrap();
    assert_eq!(referenced.len(), 20);
    assert!(find_orphans(&disk, rel).unwrap().is_empty());

    let (fl_pages, walked) = walk_freelist(&disk, rel, &meta).unwrap();
    assert_eq!(fl_pages, vec![BlockNo::new(19)]);
    assert_eq!(walked, fl_alloc.records);

    let emap = store_extent_map(&disk, rel, 100).unwrap();
    assert!(emap.iter().any(|e| e.what == "segment header"));
    assert!(emap.iter().any(|e| e.what == "free extent" && !e.pending));

    // ShrinkLayout & P7/P7a tail truncation plan.
    let snap = read_dir(&disk, rel, None).unwrap();
    let layout = ShrinkLayout::build(&disk, rel, &snap, 100, false).unwrap();
    assert_eq!(layout.shrink_above(BlockNo::new(8)), 0);
    assert_eq!(layout.shrink_above(BlockNo::new(7)), 1);
    assert!(layout.shrink_fits(BlockNo::new(7), 0));
    // Block 7 fits into free block 6 below it, so best_keep is 7!
    assert_eq!(layout.best_keep(0), BlockNo::new(7));

    let trunc = plan_tail_truncate(20, &fl_alloc.records, &fl_pages, 100, false);
    assert_eq!(trunc.new_hwm, 8);
    assert_eq!(trunc.cut_blocks, 12);
    assert_eq!(trunc.dropped_fl_pages, vec![BlockNo::new(19)]);

    // Relocate block 7 down into free block 6 via `relocate_extents` + `RelocMap`.
    let reloc = relocate_extents(
        &disk,
        rel,
        &[ExtentRange::single(BlockNo::new(7)).unwrap()],
        &mut fl_alloc,
        7,
        4,
        100,
    )
    .unwrap()
    .unwrap();
    assert_eq!(reloc.0, vec![ExtentRange::single(BlockNo::new(6)).unwrap()]);
    assert_eq!(reloc.1, 1);
    let rmap = RelocMap::new(vec![ExtentRange::single(BlockNo::new(7)).unwrap()], reloc.0).unwrap();
    assert_eq!(rmap.relocate_block(BlockNo::new(7)), BlockNo::new(6));
    assert_eq!(rmap.relocate_block(BlockNo::new(3)), BlockNo::new(3));

    // Reject corrupt freelist record past hwm.
    let mut bad_fl = FreeListPage::empty();
    bad_fl.extents.push(SiftFreeExtent {
        start: 18,
        nblocks: 5,
        safexid: 0,
    });
    let bad_bytes = bad_fl.encode().unwrap();
    assert!(FreeListPage::decode(&bad_bytes, 20).is_err());

    // Unused helper sanity.
    let mut tmp_records = vec![
        SiftFreeExtent {
            start: 2,
            nblocks: 2,
            safexid: 10,
        },
        SiftFreeExtent {
            start: 4,
            nblocks: 3,
            safexid: 10,
        },
    ];
    assert_eq!(recycle_and_coalesce(&mut tmp_records, 10), 2);
    assert_eq!(
        tmp_records,
        vec![SiftFreeExtent {
            start: 2,
            nblocks: 5,
            safexid: 0
        }]
    );
}

#[test]
fn live1_live2_bnd2_and_p8_clear_order_on_shadow_disk() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();

    // P8 clear order: scope segments come strictly before entity segments; TOMB skipped.
    let dir_segs = vec![
        SiftSegEntry {
            generation: 1,
            kind: SiftSegKind::Immutable as u8,
            flags: 0,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 2,
            kind: SiftSegKind::Tomb as u8,
            flags: 0,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 3,
            kind: SiftSegKind::Immutable as u8,
            flags: SIFT_SEG_SCOPE,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            generation: 4,
            kind: SiftSegKind::Immutable as u8,
            flags: SIFT_SEG_SCOPE,
            ..SiftSegEntry::default()
        },
    ];
    assert_eq!(dir_clear_order(&dir_segs), vec![2, 3, 0]);

    // Live1 lifecycle + audit + repair.
    let ext1 = disk.alloc_extent(2).unwrap();
    let live1 = live1_write(&disk, rel, 11, 4, 200, ext1.start()).unwrap();
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 0);
    live1_clear(&disk, rel, &live1, 1, &[5, 10, 64, 199]).unwrap();
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 4);
    assert_eq!(live1_dirty(&disk, rel, &live1).unwrap()[0], 0b0010);
    let bits = live1_bits(&disk, rel, &live1, 0, 70).unwrap();
    assert_eq!((bits[0] >> 5) & 1, 0);
    assert_eq!((bits[0] >> 6) & 1, 1);
    assert_eq!(bits[1] & 1, 0); // rank 64 cleared

    // Corrupt special space & ndead on block 0 of live1, then verify audit + repair fixes it!
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let slot = tx.register_full(live1.first).unwrap();
    let mut raw = [0u8; 8192];
    disk.read_page(rel, live1.first.as_u32(), &mut raw).unwrap();
    // Corrupt ndead in header to 0 and clear dirty bitmap to simulate lost unit.
    raw[24 + 4..24 + 8].copy_from_slice(&0u32.to_le_bytes());
    raw[24 + 8] = 0;
    tx.page_mut(slot).copy_from_slice(&raw);
    let _ = tx.commit(&SiftPageValidator).unwrap();

    let units = vec![
        LiveUnit {
            sbidx: 0,
            nrows: 100,
            rank_base: 0,
        },
        LiveUnit {
            sbidx: 1,
            nrows: 100,
            rank_base: 100,
        },
    ];
    let audit = live1_audit(&disk, rel, &live1, &units).unwrap();
    assert_eq!(audit.cleared, 4);
    assert_eq!(audit.ndead_header, 0);
    assert_eq!(audit.units_lost, 2);

    let rep = live1_repair(&disk, rel, &live1, &units).unwrap();
    assert_eq!(rep.pages_written, 1);
    assert_eq!(live1_ndead(&disk, rel, &live1).unwrap(), 4);
    let audit2 = live1_audit(&disk, rel, &live1, &units).unwrap();
    assert_eq!(audit2.units_lost, 0);

    // Live2 + 14-field dead_fdl + dead-posting table + BND2 bounded by SIFT_LIVE2_BOUNDS_MAX!
    assert_eq!(live2_bounds_cap(1000, 1000), SIFT_LIVE2_BOUNDS_MAX);
    assert_eq!(live2_bounds_cap(4, 10), 40);

    let nsb = 4u32;
    let nslots = 16u32;
    let region_bytes = vec![0xFFu8; 64];
    let region_offsets = vec![0u64, 16, 32, 48, 64];
    // Reserve enough blocks for live2 + BND2 sidecar.
    let est_pages = payload_pages(4096) + 2;
    let ext2 = disk.alloc_extent(est_pages).unwrap();
    let (live2, hdr) = live2_write(
        &disk,
        rel,
        22,
        nsb,
        500,
        nslots,
        &region_offsets,
        &region_bytes,
        true,
        ext2.start(),
    )
    .unwrap();

    let rhdr = live2_header(&disk, rel, &live2).unwrap();
    assert_eq!(rhdr, hdr);
    assert!(rhdr.has_fields());
    assert_eq!(
        live2_region(&disk, rel, &live2, &rhdr, 2).unwrap(),
        (rhdr.rows_off + 32, 16)
    );

    // Clear 2 bits inside region 1 and record dead_dl + field lengths.
    let bit_base = (rhdr.rows_off + 16) * 8;
    let mut dead_delta = SiftLive2Dead {
        dl: 42,
        fdl: [0; 14],
    };
    dead_delta.fdl[0] = 15;
    dead_delta.fdl[3] = 27;
    live2_clear(
        &disk,
        rel,
        &live2,
        &rhdr,
        1,
        &[bit_base + 1, bit_base + 9],
        &dead_delta,
    )
    .unwrap();

    let rhdr2 = live2_header(&disk, rel, &live2).unwrap();
    assert_eq!(rhdr2.ndead, 2);
    assert_eq!(rhdr2.dead_dl, 42);
    assert_eq!(live2_dirty(&disk, rel, &live2, &rhdr2).unwrap()[0], 0b0010);
    let fdl = live2_dead_fields(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(fdl[0], 15);
    assert_eq!(fdl[3], 27);

    // Update dead-posting table & verify tbl_ndead catches up to ndead.
    let dead_counts: Vec<u32> = (0..nslots).map(|i| i * 3).collect();
    live2_set_dead(&disk, rel, &live2, &rhdr2, 0, &dead_counts).unwrap();
    assert_eq!(
        live2_dead_all(&disk, rel, &live2, &rhdr2).unwrap(),
        dead_counts
    );
    assert_eq!(live2_header(&disk, rel, &live2).unwrap().tbl_ndead, 2);

    // Write BND2 dirty-block bound overrides & verify FNV-1a checksum round-trip!
    let bh0 = live2_bounds_header(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(bh0.cap, 64);
    let bnd_entries = vec![
        SiftLive2BoundEntry {
            post_off: 1024,
            sb: 1,
            pad: 0,
            blk: [12; 16],
        },
        SiftLive2BoundEntry {
            post_off: 4096,
            sb: 2,
            pad: 0,
            blk: [34; 16],
        },
    ];
    let lsn_before_bnd = disk.current_lsn();
    live2_set_bounds(&disk, rel, &live2, &rhdr2, &bnd_entries, 2).unwrap();
    let bh1 = live2_bounds_header(&disk, rel, &live2, &rhdr2)
        .unwrap()
        .unwrap();
    assert_eq!(bh1.nentries, 2);
    assert_eq!(bh1.checksum, live2_bounds_checksum(&bnd_entries));
    assert_eq!(
        live2_bounds_read(&disk, rel, &live2, &rhdr2).unwrap(),
        bnd_entries
    );

    // Exceeding BND2 capacity must fail with ErrLimit.
    let too_many = vec![SiftLive2BoundEntry::default(); (bh0.cap as usize) + 1];
    assert!(live2_set_bounds(&disk, rel, &live2, &rhdr2, &too_many, 2).is_err());

    // Crash recovery at lsn_before_bnd cleanly rolls back BND2 to 0 entries while keeping live2 valid.
    let crashed = disk.clone_at_lsn(lsn_before_bnd).unwrap();
    assert!(
        live2_bounds_read(&crashed, rel, &live2, &rhdr2)
            .unwrap()
            .is_empty()
    );

    // Corrupt a BND2 entry byte -> live2_bounds_read MUST detect checksum mismatch!
    let mut tx = XlogGuard::start(&disk, rel).unwrap();
    let s = tx.register_delta(live2.first).unwrap();
    let ent_off = 24 + (rhdr2.bounds_off() as usize) + 24;
    tx.page_mut(s)[ent_off] ^= 0xFF;
    let _ = tx.commit(&SiftPageValidator).unwrap();
    assert!(live2_bounds_read(&disk, rel, &live2, &rhdr2).is_err());

    // Keep unused helper exercised cleanly.
    let mut meta_page = [0u8; 8192];
    write_meta_page(&mut meta_page, &SiftMetaPage::default()).unwrap();
}
