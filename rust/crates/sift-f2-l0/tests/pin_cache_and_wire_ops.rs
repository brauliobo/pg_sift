//! Unit tests for safe pin cache, L0 slab/href/shard wire ops, delvec consolidation,
//! and scan mask helpers migrated from C into `sift-f2-l0`.

use sift_f2_l0::delvec_algo::{
    DV_CONSOLIDATE_TAIL_BYTES, dv_dirty_zone_bounds, dv_tail_needs_consolidate,
};
use sift_f2_l0::gbuf_algo::{
    PIN_META_THRESHOLD, PinCacheKey, PinCacheTable, SINGLE_ROW_EXC_CHUNK_FLAGS,
    SINGLE_ROW_GRANULE_MAGIC, encode_single_row_granule_rec,
};
use sift_f2_l0::l0_wire::{
    L0SlabPageHeader, SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE, SIFT_L0_FLUSH_NOW,
    SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, href_eff_limits, href_page_takes,
    l0_hot_result, part_desc_f21_flags, raw_page_free, raw_page_reset_body, shard_dir_flush_want,
    shard_pd_add_raw, shard_pd_format_raw, shard_slab_add_batch_raw, shard_slab_format_raw,
    slab_chain_has_room, slab_page_is_href, slab_page_lsn, slab_stamp_accumulate,
    slab_watchdog_due,
};
use sift_f2_l0::scan_algo::{
    active_popcount_le, apply_residual_verdicts, extract_mask_rows, filter_slab_live_rows,
    intersect_row_mask, mask_is_empty,
};
use sift_f2_wire::page::BLCKSZ;

fn make_key(rel: u32, part_gen: u64, blk: u32) -> PinCacheKey {
    PinCacheKey {
        spc_oid: 1663,
        db_oid: 5,
        rel_number: rel,
        part_gen,
        header_blk: blk,
        schema_hash: 0x1234,
    }
}

#[test]
fn pin_cache_lru_trim_and_invalidation() {
    let mut cache: PinCacheTable<u32> = PinCacheTable::new();
    assert!(cache.is_empty());
    assert_eq!(cache.oldest_tick(), u64::MAX);

    let k1 = make_key(100, 1, 10);
    let k2 = make_key(100, 2, 20);
    let k3 = make_key(200, 3, 30);

    let id1 = cache.insert(k1, 100, 0xAA, 101);
    let id2 = cache.insert(k2, 100, 0xAA, 102);
    let id3 = cache.insert(k3, 200, 0xBB, 201);

    assert_eq!(cache.lookup(&k1), Some((id1, 101)));
    assert!(cache.contains_key(&k2));

    cache.mark_scan(id2);
    cache.enter_idle(id1, 4096, 10, false);
    cache.enter_idle(id2, PIN_META_THRESHOLD + 1024, 5, false);
    cache.enter_idle(id3, 8192, 20, true);

    assert_eq!(cache.oldest_tick(), 5);
    assert_eq!(
        cache.total_idle_bytes(),
        4096 + PIN_META_THRESHOLD + 1024 + 8192
    );

    // Evict oldest idle pin (id2 at tick 5).
    assert_eq!(cache.evict_one(), Some(102));
    assert_eq!(cache.lookup(&k2), None);
    assert_eq!(cache.oldest_tick(), 10);

    // Trim down to tiny limit evicts remaining idle pins.
    let (evicted, freed) = cache.trim(1024, 1024);
    assert_eq!(evicted.len(), 2);
    assert_eq!(freed, 4096 + 8192);
    assert!(cache.is_empty());

    // Invalidate separates idle vs active pins.
    let id4 = cache.insert(k1, 100, 0xAA, 301);
    let id5 = cache.insert(k2, 100, 0xAA, 302);
    cache.enter_idle(id4, 2048, 30, false);
    let (to_free, to_stale) = cache.invalidate(100, |p| p == 301);
    assert_eq!(to_free, vec![301]);
    assert_eq!(to_stale, vec![302]);

    // Uncache active slot.
    assert_eq!(cache.uncache_slot(id5, false), Some((302, false)));
    assert!(cache.is_empty());

    // Forget relation separates idle vs active and unlinks idle LRU pointers cleanly.
    let id6 = cache.insert(k1, 100, 0xAA, 401);
    let id7 = cache.insert(k2, 100, 0xAA, 402);
    let id8 = cache.insert(k3, 200, 0xBB, 403);
    cache.enter_idle(id6, 1024, 1, false);
    cache.enter_idle(id7, 1024, 2, false);
    cache.enter_idle(id8, 1024, 3, false);
    for tick in 4..2004u64 {
        cache.leave_idle(id6);
        cache.enter_idle(id6, 1024, tick, false);
    }
    assert_eq!(cache.oldest_tick(), 2);
    let (f_idle, f_active) = cache.forget_rel(100, |_| true);
    assert_eq!(f_idle.len(), 2);
    assert!(f_active.is_empty());
    assert_eq!(cache.oldest_tick(), 3);
    assert_eq!(cache.evict_one(), Some(403));
    assert!(cache.is_empty());
}

#[test]
fn single_row_granule_rec_layout() {
    let payload = b"hello-exc";
    let rec = encode_single_row_granule_rec(2, &[None, Some(payload)]);
    assert_eq!(
        u32::from_le_bytes(rec[0..4].try_into().unwrap()),
        SINGLE_ROW_GRANULE_MAGIC
    );
    assert_eq!(u16::from_le_bytes(rec[4..6].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(rec[6..8].try_into().unwrap()), 3);

    // Header is 16 + 3*16 = 64 bytes; column 1 chunk ref sits at chunks[2] = 16 + 32 = 48.
    let off = u32::from_le_bytes(rec[48..52].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(rec[52..56].try_into().unwrap()) as usize;
    let flags = u16::from_le_bytes(rec[58..60].try_into().unwrap());
    assert_eq!(off, 64);
    assert_eq!(len, 8 + 16 + 16);
    assert_eq!(flags, SINGLE_ROW_EXC_CHUNK_FLAGS);
    assert_eq!(flags, (1 << 4) | (1 << 1));
    assert_eq!(&rec[off + 24..off + 24 + payload.len()], payload);
}

#[test]
fn l0_wire_raw_page_and_limits_roundtrip() {
    let mut pg = [0u8; BLCKSZ];
    // Write LSN = (0x12 << 32) | 0x3456 and pd_upper = 8176 (initialized PG page).
    pg[0..4].copy_from_slice(&0x12u32.to_le_bytes());
    pg[4..8].copy_from_slice(&0x3456u32.to_le_bytes());
    pg[14..16].copy_from_slice(&8176u16.to_le_bytes());
    assert_eq!(slab_page_lsn(&pg), (0x12u64 << 32) | 0x3456);

    raw_page_reset_body(&mut pg);
    assert!(raw_page_free(&pg) > 8000);

    shard_slab_format_raw(&mut pg, 77, 3, 120);
    let info = L0SlabPageHeader::decode(&pg[24..]).unwrap();
    assert!(!info.is_dir());
    assert_eq!(info.link_blk, 77);
    assert_eq!(info.chain_pages, 3);
    assert_eq!(info.chain_rows, 120);
    assert_ne!(info.flags & SIFT_L0_SLAB_REV, 0);

    // Append a tiny 16-byte compact batch header (nrows = 5 at 0..2, bytes = 16 at 4..6).
    let mut batch = [0u8; 16];
    batch[0..2].copy_from_slice(&5u16.to_le_bytes());
    batch[4..6].copy_from_slice(&16u16.to_le_bytes());
    shard_slab_add_batch_raw(&mut pg, &batch, 999);
    let info2 = L0SlabPageHeader::decode(&pg[24..]).unwrap();
    assert_eq!(info2.page_rows, 5);
    assert_eq!(info2.chain_rows, 125);
    assert_eq!(info2.min_xid, 999);
    assert_eq!(info2.max_xid, 999);

    // Pending-delete raw formatting + append.
    let mut pd = [0u8; BLCKSZ];
    raw_page_reset_body(&mut pd);
    shard_pd_format_raw(&mut pd, 88, 2);
    let mut del_rec = [0u8; 16];
    del_rec[0..8].copy_from_slice(&42u64.to_le_bytes());
    del_rec[8..12].copy_from_slice(&100u32.to_le_bytes());
    shard_pd_add_raw(&mut pd, &del_rec, 1, u64::from);
    assert_eq!(u16::from_le_bytes([pd[30], pd[31]]), 1);
    assert_eq!(u64::from_le_bytes(pd[40..48].try_into().unwrap()), 100);

    // Stamp accumulation + chain room + watchdog + shard flush want.
    let (mut lsn, mut pages, mut count, mut mxid) = (0u64, 0u32, 0u64, 0u64);
    slab_stamp_accumulate(
        &mut lsn, &mut pages, &mut count, &mut mxid, 55, true, 10, 500,
    );
    assert_eq!((lsn, pages, count, mxid), (55, 1, 10, 500));
    assert!(slab_chain_has_room(false, 4, 2, 16));
    assert!(!slab_chain_has_room(true, 4, 2, 16));
    assert!(slab_watchdog_due(2048, 1, false, 4096));
    assert!(!slab_watchdog_due(10, 1, false, 4096));

    assert_eq!(
        shard_dir_flush_want(2, &[10, 10], &[1, 1], &[0, 0], 128, 4096),
        SIFT_L0_FLUSH_NONE
    );
    assert_eq!(
        shard_dir_flush_want(2, &[5000, 4000], &[2, 2], &[0, 0], 128, 4096),
        SIFT_L0_FLUSH_ASYNC
    );
    assert_eq!(
        shard_dir_flush_want(2, &[10, 10], &[80, 60], &[0, 0], 128, 4096),
        SIFT_L0_FLUSH_NOW
    );

    // Part desc F21/F23/F24 flags.
    assert_eq!(part_desc_f21_flags(1, 0), 0);
    let f24 = part_desc_f21_flags(4, 1 | 2 | 4);
    assert_ne!(f24 & (1 << 8), 0);
    assert_ne!(f24 & (1 << 12), 0);
    assert_ne!(f24 & (1 << 15), 0);
    assert_ne!(f24 & (1 << 9), 0);
    assert_ne!(f24 & (1 << 10), 0);
    assert_ne!(f24 & (1 << 11), 0);

    // Heap-ref limits, page_takes, hot result.
    assert_eq!(href_eff_limits(512), (512, 512, 16));
    assert_eq!(href_eff_limits(4096), (4096, 32768, 64));
    assert_eq!(l0_hot_result(0), Some(0));
    assert_eq!(l0_hot_result(5), Some(2));
    assert_eq!(l0_hot_result(3), Some(1));
    assert_eq!(l0_hot_result(2), None);

    let mut hpg = [0u8; BLCKSZ];
    raw_page_reset_body(&mut hpg);
    shard_slab_format_raw(&mut hpg, u32::MAX, 1, 10);
    let fl_hr = u16::from_le_bytes([hpg[28], hpg[29]]) | SIFT_L0_SLAB_HEAPREF;
    hpg[28..30].copy_from_slice(&fl_hr.to_le_bytes());
    assert!(slab_page_is_href(&hpg));
    assert_ne!(
        L0SlabPageHeader::decode(&hpg[24..]).unwrap().flags & SIFT_L0_SLAB_HEAPREF,
        0
    );
    assert!(href_page_takes(&hpg, 10, false, 4096));
    // Mark sealed: in-place must reject.
    let fl = u16::from_le_bytes([hpg[28], hpg[29]]) | SIFT_L0_SLAB_SEALED;
    hpg[28..30].copy_from_slice(&fl.to_le_bytes());
    assert!(!href_page_takes(&hpg, 10, true, 4096));
}

#[test]
fn delvec_consolidate_and_dirty_zone_bounds() {
    assert_eq!(
        dv_tail_needs_consolidate(false, true, true, 72, 2048, 1),
        None
    );
    assert_eq!(
        dv_tail_needs_consolidate(true, true, false, 0, 200, 1),
        Some(false)
    );
    assert_eq!(
        dv_tail_needs_consolidate(true, true, true, 72, 72 + DV_CONSOLIDATE_TAIL_BYTES, 1),
        Some(true)
    );
    assert_eq!(
        dv_tail_needs_consolidate(true, true, true, 72, 200, 1),
        Some(false)
    );

    let zones = [(0, 10, 0), (100, 200, 0), (5, 50, 0), (50, 300, 0)];
    assert_eq!(
        dv_dirty_zone_bounds(&[1, 3], 4, |g| zones[g as usize], 1),
        (50, 300)
    );
    assert_eq!(
        dv_dirty_zone_bounds(&[], 4, |g| zones[g as usize], 1),
        (i64::MAX, i64::MIN)
    );
}

#[test]
fn scan_mask_helpers_behavior() {
    let mut active = [0b1111_0001u64];
    intersect_row_mask(&mut active, Some(&[0b1010_1111u64]), 8);
    assert_eq!(active[0], 0b1010_0001u64);
    assert!(active_popcount_le(&active, 8, 3));
    assert!(!active_popcount_le(&active, 8, 2));
    assert!(!mask_is_empty(&active, 8));
    assert!(mask_is_empty(&[0], 8));

    let tids = [10u64, 20, 30, 40, 50, 60, 70, 80];
    let mut rows = [0u16; 8];
    let mut yes = [false; 8];
    let n = extract_mask_rows(
        &active,
        Some(&[0b0010_0001u64]),
        &tids,
        8,
        |tid| tid == 60,
        &mut rows,
        Some(&mut yes),
    );
    assert_eq!(&rows[..n], &[0, 7]);
    assert_eq!(&yes[..n], &[true, false]);

    let mut sink_live = [0u64; 1];
    let mut sink_maybe = [0u64; 1];
    let mut res_active = [0u64; 1];
    let (cnt, has_maybe) = apply_residual_verdicts(
        &[0, 5, 7],
        &[1, 0, 2],
        1,
        &mut sink_live,
        &mut sink_maybe,
        &mut res_active,
    );
    assert_eq!((cnt, has_maybe), (2, true));
    assert_eq!(sink_live[0], 1u64 << 0);
    assert_eq!(sink_maybe[0], 1u64 << 7);
    assert_eq!(res_active[0], (1u64 << 0) | (1u64 << 7));

    let mut live = [0i32; 4];
    let nl = filter_slab_live_rows(
        &[10, 20, 30, 40],
        Some(&[0b0111u64]),
        |tid| tid == 20,
        &mut live,
    );
    assert_eq!(&live[..nl], &[0, 2]);
}
