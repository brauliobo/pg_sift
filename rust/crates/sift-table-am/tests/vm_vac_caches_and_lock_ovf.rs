use sift_table_am::chain_cache::{
    CacheRelLocator, ChainCacheCore, ChainFitsFast, ChainKey, ChainPageStamp, ChainSlot, FitsMemo,
    PdHeadMemo, eval_chain_fits_fast, eval_chain_fits_rows,
};
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts,
    pg_hash_combine,
};
use sift_table_am::gcache::{
    BlockCacheKey, BlockSlot, FrameCacheKey, FrameSlot, GCacheCore, GranuleCacheKey, GranuleSlot,
    PagePdelLru,
};
use sift_table_am::lock_ovf::{
    OVF_ROOT_INLINE_CHUNKS, find_tagged_index, ovf_hash, root_can_drop_dir, root_chunk_cap,
    root_dir_coords, root_max_entries, root_needs_dir_spare, root_needs_hash_spare,
    root_needs_rehash, root_should_shrink_hash, rowlock_tag, slot_pack, slot_unpack,
};
use sift_table_am::page_sample::{PageRowBuffer, SampleSpanCollector, part_needs_sparse_refine};
use sift_table_am::vac_order::{SIFT_COMPACT_STRAY_BYTES, VacPartMeta, order_vac_chunks};
use sift_table_am::vm_plan::{
    SIFT_VM_BLOCKS_PER_PAGE, SIFT_VM_WORDS_PER_PAGE, VmGapRange, coalesce_u64_ranges,
    tids_to_vblock_spans, vm_all_swept, vm_compute_orphan_gaps, vm_count_window_vblocks,
    vm_next_sweep_base, vm_orphan_gap_contains, vm_orphan_reaped_check, vm_swept_find_idx,
    vm_words_mark,
};

#[test]
fn vm_spans_coalescing_sweep_bitmap_and_orphan_gaps() {
    let tids = [
        (5u64 << 16) | 1,
        (2u64 << 16) | 3,
        (3u64 << 16) | 2,
        (2u64 << 16) | 7,
        (10u64 << 16) | 1,
    ];
    assert_eq!(
        tids_to_vblock_spans(&tids, 0xFFFF_FFFF_FFFF),
        vec![(2, 3), (5, 5), (10, 10)]
    );

    let mut ranges = vec![(10, 12), (1, 3), (4, 6), (5, 8), (20, 20)];
    let n = coalesce_u64_ranges(&mut ranges);
    assert_eq!(&ranges[..n], &[(1, 8), (10, 12), (20, 20)]);

    let win = vm_count_window_vblocks(64 * 1024 * 1024, 1024 * 1024 * 1024, 100_000);
    assert_eq!(win % SIFT_VM_BLOCKS_PER_PAGE, 0);
    assert!(win >= SIFT_VM_BLOCKS_PER_PAGE);

    let clean = [(100, 200), (70_000, 70_050)];
    let unfit = [(40_000, 40_010)];
    assert_eq!(vm_next_sweep_base(&clean, &[], 0, &unfit, 0, 100_000, 0), 0);
    assert_eq!(
        vm_next_sweep_base(&clean, &[], 1, &unfit, 0, 100_000, SIFT_VM_BLOCKS_PER_PAGE),
        SIFT_VM_BLOCKS_PER_PAGE
    );
    assert!(vm_all_swept(false, 0, 500, 500, 999));
    assert!(!vm_all_swept(true, 0, 500, 500, 999));
    assert!(vm_all_swept(false, 0, 999, u64::MAX, 999));

    let mut words = vec![0u64; SIFT_VM_WORDS_PER_PAGE];
    vm_words_mark(&mut words, 0, 0, 3);
    assert_eq!(words[0], 0b0101_0101);

    let gaps = vm_compute_orphan_gaps(&[(2, 4), (10, 12)], &[(5, 6)], 15);
    assert_eq!(
        gaps,
        vec![
            VmGapRange::new(0, 1),
            VmGapRange::new(7, 9),
            VmGapRange::new(13, 14)
        ]
    );
    assert!(vm_orphan_gap_contains(&gaps, 8));
    assert!(!vm_orphan_gap_contains(&gaps, 5));
    assert_eq!(vm_swept_find_idx(&[2, 5, 9], 5), Some(1));
    assert_eq!(vm_swept_find_idx(&[2, 5, 9], 4), None);

    let live = [1u64 << 3, 0, 0, 0, 0];
    assert!(!vm_orphan_reaped_check(2, 3, Some(0), Some(&live), &gaps));
    assert!(vm_orphan_reaped_check(2, 4, Some(0), Some(&live), &gaps));
    assert!(vm_orphan_reaped_check(8, 1, None, Some(&live), &gaps));
    assert!(!vm_orphan_reaped_check(4, 1, None, Some(&live), &gaps));
}

fn bound(v: u8) -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0] = v;
    b
}

#[test]
fn vac_order_attaches_strays_to_oldest_overlapping_host() {
    let parts = vec![
        VacPartMeta {
            age: 0,
            nbytes: SIFT_COMPACT_STRAY_BYTES * 2,
            key_lo: bound(10),
            key_hi: bound(30),
        },
        VacPartMeta {
            age: 1,
            nbytes: SIFT_COMPACT_STRAY_BYTES * 2,
            key_lo: bound(20),
            key_hi: bound(40),
        },
        VacPartMeta {
            age: 2,
            nbytes: 1024, // overlaps both hosts -> attaches to oldest host (0)
            key_lo: bound(22),
            key_hi: bound(25),
        },
        VacPartMeta {
            age: 3,
            nbytes: 1024, // overlaps only host 1
            key_lo: bound(35),
            key_hi: bound(38),
        },
        VacPartMeta {
            age: 4,
            nbytes: 1024, // disjoint stray -> stays standalone
            key_lo: bound(80),
            key_hi: bound(90),
        },
    ];
    let out = order_vac_chunks(&parts);
    assert_eq!(out.order, vec![0, 2, 1, 3, 4]);
    assert_eq!(out.attached, vec![false, true, false, true, false]);
}

#[test]
fn chain_cache_lru_memos_and_invalidation() {
    let mut cc: ChainCacheCore<u64, u64> = ChainCacheCore::new();
    let loc = CacheRelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
    };
    let k1 = ChainKey {
        part_id: 1,
        loc,
        head: 10,
    };
    let k2 = ChainKey {
        part_id: 2,
        loc,
        head: 20,
    };
    let make_slot = |key: ChainKey, relhash: u32, tick: u64, ready: bool| ChainSlot {
        key,
        cx: key.part_id * 100,
        log: key.part_id * 1000,
        is_probe: false,
        ready,
        relhash,
        manifest_gen: 7,
        tail_seq: 1,
        stamp: ChainPageStamp::default(),
        appends: 0,
        checked_epoch: 0,
        tick,
    };
    assert!(cc.insert_slot(make_slot(k1, 11, 1, true)).is_none());
    assert!(cc.insert_slot(make_slot(k2, 22, 2, true)).is_none());
    cc.touch(&k1, 5);
    assert_eq!(cc.oldest_evictable_tick(|t| t >= 5), 2);
    assert_eq!(cc.evict_one(|t| t >= 5).map(|s| s.key), Some(k2));

    cc.pd_memo_store(PdHeadMemo {
        loc,
        part_id: 1,
        manifest_gen: 7,
        appends: 3,
        relhash: 11,
        tail_blk: 99,
        pd_head: 10,
        valid: true,
    });
    assert_eq!(cc.pd_memo_lookup(loc, 1, 99, 7, 3), Some(10));
    let removed = cc.invalidate_matching(|rh| rh == 11);
    assert_eq!(removed.len(), 1);
    assert_eq!(cc.pd_memo_lookup(loc, 1, 99, 7, 3), None);

    assert_eq!(eval_chain_fits_fast(1, 0, 1024 * 1024), ChainFitsFast::Fits);
    assert_eq!(eval_chain_fits_fast(20, 0, 1024), ChainFitsFast::TooLarge);
    assert!(eval_chain_fits_rows(1, 10, 16_384));
    cc.fits_memo_store(FitsMemo {
        loc,
        part_id: 1,
        head_blk: 5,
        npages: 2,
        appends: 0,
        budget: 65_536,
        fits: true,
        valid: true,
    });
    assert_eq!(cc.fits_memo_lookup(loc, 1, 5, 2, 0, 65_536), Some(true));
}

#[test]
fn gcache_and_page_pdel_lru_budget_eviction() {
    let mut gc: GCacheCore<u64, u64, u64, u64, u64, u64, u64> = GCacheCore::new();
    let loc = CacheRelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
    };
    let gk = GranuleCacheKey {
        locator: loc,
        part_gen: 1,
        header_blk: 2,
        granule_id: 3,
        schema_hash: 4,
    };
    gc.g_insert(
        gk,
        GranuleSlot {
            relhash: 77,
            gb: 1,
            pin: 2,
            bytes: 1000,
            c_entry: 3,
        },
    );
    assert_eq!(gc.g_cached_bytes, 1000);
    assert!(gc.g_update_bytes(&gk, 1500));
    assert_eq!(gc.g_cached_bytes, 1500);

    let fk1 = FrameCacheKey {
        granule: gk,
        col: 0,
        frame: 0,
    };
    let fk2 = FrameCacheKey {
        granule: gk,
        col: 0,
        frame: 1,
    };
    gc.f_insert(FrameSlot {
        key: fk1,
        relhash: 77,
        tick: 1,
        bytes: 600,
        off: 1,
        bytes_buf: 2,
        nstr: 3,
        f8: 4,
    });
    gc.f_insert(FrameSlot {
        key: fk2,
        relhash: 77,
        tick: 2,
        bytes: 600,
        off: 5,
        bytes_buf: 6,
        nstr: 7,
        f8: 8,
    });
    let ev = gc.f_evict_to(1000, 400);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].key, fk1);

    let bk = BlockCacheKey {
        locator: loc,
        part_gen: 1,
        header_blk: 2,
        blk: 9,
    };
    gc.b_insert(
        bk,
        BlockSlot {
            relhash: 77,
            tick: 10,
            block: 99,
        },
    );
    assert_eq!(gc.b_touch_get(&bk, 11), Some(99));
    assert_eq!(gc.b_oldest_tick(), 11);

    let mut pdel: PagePdelLru<u64> = PagePdelLru::new();
    assert!(
        pdel.insert_within_budget((1, 10), 100, 600, 1000)
            .is_empty()
    );
    let evicted = pdel.insert_within_budget((2, 20), 200, 600, 1000);
    assert_eq!(evicted, vec![100]);
    assert_eq!(pdel.total_bytes(), 600);
    assert_eq!(pdel.touch_get((2, 20)), Some(200));
}

#[test]
fn sample_span_map_page_buffer_lock_ovf_and_paths() {
    let mut col = SampleSpanCollector::with_capacity(4);
    col.push(10, 12);
    col.push(13, 15);
    col.push(100, 101);
    let map = col.finish();
    assert_eq!(map.nblocks, 8);
    assert_eq!(map.vblock_at(0), 10);
    assert_eq!(map.vblock_at(5), 15);
    assert_eq!(map.vblock_at(6), 100);
    assert_eq!(map.vblock_at(7), 101);
    assert!(part_needs_sparse_refine(0, 5000, 10, 0));

    let mut buf = PageRowBuffer::new();
    buf.push((5u16, "b"));
    buf.push((2u16, "a"));
    buf.sort_by_offset(|r| r.0);
    assert_eq!(buf.max_offset(|r| r.0), 5);
    assert!(buf.seek_offset(2, |r| r.0));
    assert_eq!(buf.peek(), Some(&(2, "a")));
    buf.advance();
    assert!(buf.seek_offset(5, |r| r.0));

    let tg = rowlock_tag(42, 0x1234_5678);
    let h = ovf_hash(7, 42, 0x1234_5678);
    assert_ne!(h, 0);
    let packed = slot_pack(12, tg, 37);
    assert_eq!(slot_unpack(packed), (12, tg, 37));
    assert_eq!(root_dir_coords(10), None);
    assert_eq!(
        root_dir_coords(OVF_ROOT_INLINE_CHUNKS as u32 + 5),
        Some((0, 5))
    );
    assert!(root_chunk_cap(0) == OVF_ROOT_INLINE_CHUNKS as u32);
    assert!(root_max_entries() > 700_000);
    assert!(root_needs_dir_spare(255, 0));
    assert!(root_needs_hash_spare(100, 0, 0));
    assert!(root_needs_rehash(1, 1536, 0));
    assert!(root_should_shrink_hash(4, 4, 100));
    assert!(root_can_drop_dir(100, 1));

    let mut tags = [0u8; 64];
    tags[19] = tg;
    tags[41] = tg;
    assert_eq!(find_tagged_index(&tags, 50, tg, |i| i == 41), Some(41));
    assert_eq!(find_tagged_index(&tags, 30, tg, |i| i == 41), None);

    assert_eq!(explicit_paths_opt(b"auto"), None);
    assert_eq!(explicit_paths_opt(b"auto: a, b"), Some(&b"a, b"[..]));
    assert_eq!(explicit_paths_opt(b"x.y"), Some(&b"x.y"[..]));
    let (below, tag) = path_identity_parts(b"doc.items[]", b"doc", 1, 1, 4, 0, 0);
    assert_eq!(below, b".items[]");
    assert_ne!(tag & (1 << 20), 0);
    assert_eq!(pg_hash_combine(1, 2), pg_hash_combine(1, 2));
    assert_eq!(
        check_path_hashes_distinct(&[10, 0, 20]),
        Some(PathHashIssue::ZeroHash(1))
    );
    assert_eq!(
        check_path_hashes_distinct(&[10, 30, 10]),
        Some(PathHashIssue::Duplicate(0, 2))
    );
    assert_eq!(check_path_hashes_distinct(&[10, 20, 30]), None);
}
