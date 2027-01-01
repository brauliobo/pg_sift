use sift_table_am::chain_cache::{
    CacheRelLocator, ChainCacheCore, ChainFitsFast, ChainKey, ChainPageStamp, ChainSlot, FitsMemo, PdHeadMemo,
    eval_chain_fits_fast, eval_chain_fits_rows,
};
use sift_table_am::ddl_vac_engine::filter_vblock_granule_rows;
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts, pg_hash_combine,
};
use sift_table_am::page_sample::{PageRowBuffer, SampleSpanCollector, part_needs_sparse_refine};
use sift_table_am::vac_order::{SIFT_COMPACT_STRAY_BYTES, VacPartMeta, order_vac_chunks};
use sift_table_am::vm_plan::{
    SIFT_VM_BLOCKS_PER_PAGE, SIFT_VM_WORDS_PER_PAGE, VmGapRange, coalesce_u64_ranges, tids_to_vblock_spans,
    vm_all_swept, vm_compute_orphan_gaps, vm_count_window_vblocks, vm_next_sweep_base, vm_orphan_gap_contains,
    vm_orphan_reaped_check, vm_swept_find_idx, vm_words_mark,
};

#[test]
fn vm_spans_coalescing_sweep_bitmap_and_orphan_gaps() {
    let tids = [(5u64 << 16) | 1, (2u64 << 16) | 3, (3u64 << 16) | 2, (2u64 << 16) | 7, (10u64 << 16) | 1];
    assert_eq!(tids_to_vblock_spans(&tids, 0xFFFF_FFFF_FFFF), vec![(2, 3), (5, 5), (10, 10)]);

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
    assert_eq!(gaps, vec![VmGapRange::new(0, 1), VmGapRange::new(7, 9), VmGapRange::new(13, 14)]);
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
        VacPartMeta { age: 0, nbytes: SIFT_COMPACT_STRAY_BYTES * 2, key_lo: bound(10), key_hi: bound(30) },
        VacPartMeta { age: 1, nbytes: SIFT_COMPACT_STRAY_BYTES * 2, key_lo: bound(20), key_hi: bound(40) },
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
    let loc = CacheRelLocator { spc_oid: 1, db_oid: 2, rel_number: 3 };
    let k1 = ChainKey { part_id: 1, loc, head: 10 };
    let k2 = ChainKey { part_id: 2, loc, head: 20 };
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
fn bitmap_offsets_distinguish_lossy_and_empty_pages() {
    let block = 7u64 << 16;
    for (sorted, tids, all, exact) in [
        (true, [block - 1, block, block + 2, block + 5, block + 65537], [(2, 2), (3, 5)], (3, 5)),
        (false, [block + 5, block + 65537, block, block + 2, block - 1], [(0, 5), (3, 2)], (0, 5)),
    ] {
        let rows = |offsets| filter_vblock_granule_rows(&tids, sorted, 7, offsets);
        assert_eq!(rows(None), all);
        assert!(rows(Some(&[])).is_empty());
        assert_eq!(rows(Some(&[5, 0, 5])), [exact]);
    }
}

#[test]
fn sample_span_map_page_buffer_and_paths() {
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

    assert_eq!(explicit_paths_opt(b"auto"), None);
    assert_eq!(explicit_paths_opt(b"auto: a, b"), Some(&b"a, b"[..]));
    assert_eq!(explicit_paths_opt(b"x.y"), Some(&b"x.y"[..]));
    let (below, tag) = path_identity_parts(b"doc.items[]", b"doc", 1, 1, 4, 0, 0);
    assert_eq!(below, b".items[]");
    assert_ne!(tag & (1 << 20), 0);
    assert_eq!(pg_hash_combine(1, 2), pg_hash_combine(1, 2));
    assert_eq!(check_path_hashes_distinct(&[10, 0, 20]), Some(PathHashIssue::ZeroHash(1)));
    assert_eq!(check_path_hashes_distinct(&[10, 30, 10]), Some(PathHashIssue::Duplicate(0, 2)));
    assert_eq!(check_path_hashes_distinct(&[10, 20, 30]), None);
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct SynthKey {
    db_oid: u32,
    rel_number: u32,
    tid: u64,
}

#[test]
fn settle_batch_single_pass_bucketing_and_esc_batching_bench() {
    use std::collections::HashMap;
    use std::time::Instant;

    const NPARTITIONS: usize = 256;
    const NRECS: usize = 16_384;

    let recs: Vec<(SynthKey, u64)> = (0..NRECS)
        .map(|i| {
            let k = SynthKey { db_oid: 1, rel_number: 7, tid: ((i as u64 + 1) << 16) | 1 };
            (k, (i % 4) as u64)
        })
        .collect();

    let stripe_of =
        |k: &SynthKey| -> usize { ((k.tid >> 16).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize % NPARTITIONS };

    // Before: 3x stripe_of calls + per-record ESC HashMap updates inside stripe lock.
    let mut esc_before: HashMap<u64, u32> = (0..4).map(|p| (p, 0)).collect();
    let t0 = Instant::now();
    let mut first = [0u32; NPARTITIONS + 1];
    let mut order_before = vec![0u32; NRECS];
    let mut stripe = vec![0u16; NRECS];
    for (k, _) in &recs {
        first[stripe_of(k) + 1] += 1;
    }
    for si in 0..NPARTITIONS {
        first[si + 1] += first[si];
    }
    for (i, (k, _)) in recs.iter().enumerate() {
        let si = stripe_of(k);
        let pos = first[si] as usize;
        first[si] += 1;
        order_before[pos] = i as u32;
    }
    for j in 0..NRECS {
        stripe[j] = stripe_of(&recs[order_before[j] as usize].0) as u16;
    }
    let mut esc_calls_before = 0usize;
    let mut lo = 0usize;
    while lo < NRECS {
        let si = stripe[lo];
        let mut hi = lo;
        while hi < NRECS && stripe[hi] == si {
            let pid = recs[order_before[hi] as usize].1;
            *esc_before.get_mut(&pid).unwrap() += 1;
            esc_calls_before += 1;
            hi += 1;
        }
        lo = hi;
    }
    let dt_before = t0.elapsed();

    // After: 1x stripe_of call + (starts[si], starts[si+1]) + batched ESC updates outside lock.
    let mut esc_after: HashMap<u64, u32> = (0..4).map(|p| (p, 0)).collect();
    let t1 = Instant::now();
    let mut stripe_of_i = vec![0u8; NRECS];
    let mut starts = [0usize; NPARTITIONS + 1];
    for (i, (k, _)) in recs.iter().enumerate() {
        let si = stripe_of(k);
        stripe_of_i[i] = si as u8;
        starts[si + 1] += 1;
    }
    for si in 0..NPARTITIONS {
        starts[si + 1] += starts[si];
    }
    let mut cursors = [0usize; NPARTITIONS];
    cursors.copy_from_slice(&starts[..NPARTITIONS]);
    let mut order_after = vec![0u32; NRECS];
    for (i, &si) in stripe_of_i.iter().enumerate() {
        let pos = cursors[usize::from(si)];
        cursors[usize::from(si)] = pos + 1;
        order_after[pos] = i as u32;
    }
    let mut esc_calls_after = 0usize;
    let mut rel_counts: Vec<(u64, u32)> = Vec::new();
    for si in 0..NPARTITIONS {
        let (s, e) = (starts[si], starts[si + 1]);
        if s == e {
            continue;
        }
        rel_counts.clear();
        for &idx in &order_after[s..e] {
            let pid = recs[idx as usize].1;
            if let Some((_, cnt)) = rel_counts.iter_mut().find(|(p, _)| *p == pid) {
                *cnt += 1;
            } else {
                rel_counts.push((pid, 1));
            }
        }
        for &(pid, cnt) in &rel_counts {
            *esc_after.get_mut(&pid).unwrap() += cnt;
            esc_calls_after += 1;
        }
    }
    let dt_after = t1.elapsed();

    assert_eq!(order_before, order_after);
    assert_eq!(esc_before, esc_after);
    assert!(esc_calls_after <= esc_calls_before / 10);

    eprintln!(
        "[bench settle_batch N={NRECS}] before={:?} (esc_calls={}) after={:?} (esc_calls={}) speedup={:.1}x",
        dt_before,
        esc_calls_before,
        dt_after,
        esc_calls_after,
        dt_before.as_secs_f64() / dt_after.as_secs_f64().max(1e-9),
    );
}
