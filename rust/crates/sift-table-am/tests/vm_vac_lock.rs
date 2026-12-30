use sift_table_am::chain_cache::{
    CacheRelLocator, ChainCacheCore, ChainFitsFast, ChainKey, ChainPageStamp, ChainSlot, FitsMemo,
    PdHeadMemo, eval_chain_fits_fast, eval_chain_fits_rows,
};
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts,
    pg_hash_combine,
};
use sift_table_am::lock_ovf::{
    OVF_HPAGE_CAP, OVF_HPAGE_MASK, OVF_HPAGE_SHIFT, OVF_ROOT_INLINE_CHUNKS, OVF_SLOT_EMPTY,
    OVF_SLOT_TOMB, SIFT_ROWLOCK_CHUNK_ENTRIES, find_tagged_index, ovf_hash, root_can_drop_dir,
    root_chunk_cap, root_dir_coords, root_max_entries, root_needs_dir_spare, root_needs_hash_spare,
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

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct SynthKey {
    db_oid: u32,
    rel_number: u32,
    tid: u64,
}

impl SynthKey {
    fn tag(self) -> u8 {
        rowlock_tag(self.rel_number, self.tid)
    }

    fn hash(self) -> u32 {
        ovf_hash(self.db_oid, self.rel_number, self.tid)
    }
}

struct SynthOvfRoot {
    chunks: Vec<Vec<(SynthKey, u8)>>,
    hash_pages: Vec<Vec<u32>>,
    nhash_pages: u32,
    nused: u32,
    ntomb: u32,
    nentries: u32,
    rebuilds: usize,
    tombstones_written: usize,
}

impl SynthOvfRoot {
    fn new(init_pages: u32) -> Self {
        let hash_pages = (0..init_pages)
            .map(|_| vec![OVF_SLOT_EMPTY; OVF_HPAGE_CAP as usize])
            .collect();
        Self {
            chunks: Vec::new(),
            hash_pages,
            nhash_pages: init_pages,
            nused: 0,
            ntomb: 0,
            nentries: 0,
            rebuilds: 0,
            tombstones_written: 0,
        }
    }

    fn hash_insert(&mut self, k: SynthKey, cid: u32, idx: u32, tg: u8) {
        let cap = self.nhash_pages << OVF_HPAGE_SHIFT;
        let mask = cap - 1;
        let pos = k.hash() & mask;
        let packed = slot_pack(cid, tg, idx);
        let mut first_tomb = u32::MAX;
        for step in 0..cap {
            let p = (pos + step) & mask;
            let slot =
                self.hash_pages[(p >> OVF_HPAGE_SHIFT) as usize][(p & OVF_HPAGE_MASK) as usize];
            if slot == OVF_SLOT_EMPTY {
                let dst = if first_tomb != u32::MAX {
                    self.ntomb -= 1;
                    first_tomb
                } else {
                    p
                };
                self.hash_pages[(dst >> OVF_HPAGE_SHIFT) as usize]
                    [(dst & OVF_HPAGE_MASK) as usize] = packed;
                self.nused += 1;
                return;
            }
            if slot == OVF_SLOT_TOMB && first_tomb == u32::MAX {
                first_tomb = p;
            }
        }
        if first_tomb != u32::MAX {
            self.hash_pages[(first_tomb >> OVF_HPAGE_SHIFT) as usize]
                [(first_tomb & OVF_HPAGE_MASK) as usize] = packed;
            self.ntomb -= 1;
            self.nused += 1;
        }
    }

    fn hash_find(&self, k: SynthKey) -> Option<(u32, u32, u32)> {
        let cap = self.nhash_pages << OVF_HPAGE_SHIFT;
        let mask = cap - 1;
        let pos = k.hash() & mask;
        let want_tg = k.tag();
        for step in 0..cap {
            let p = (pos + step) & mask;
            let slot =
                self.hash_pages[(p >> OVF_HPAGE_SHIFT) as usize][(p & OVF_HPAGE_MASK) as usize];
            if slot == OVF_SLOT_EMPTY {
                return None;
            }
            if slot == OVF_SLOT_TOMB {
                continue;
            }
            let (cid, tg, idx) = slot_unpack(slot);
            if tg == want_tg && self.chunks[cid as usize][idx as usize].0 == k {
                return Some((p, cid, idx));
            }
        }
        None
    }

    fn hash_delete(&mut self, k: SynthKey) -> Option<(u32, u32)> {
        let (pos, cid, idx) = self.hash_find(k)?;
        self.hash_pages[(pos >> OVF_HPAGE_SHIFT) as usize][(pos & OVF_HPAGE_MASK) as usize] =
            OVF_SLOT_TOMB;
        self.nused -= 1;
        self.ntomb += 1;
        self.tombstones_written += 1;
        Some((cid, idx))
    }

    fn hash_rebuild(&mut self, new_pages: u32) {
        self.rebuilds += 1;
        self.nhash_pages = new_pages;
        self.hash_pages.truncate(new_pages as usize);
        while self.hash_pages.len() < new_pages as usize {
            self.hash_pages
                .push(vec![OVF_SLOT_EMPTY; OVF_HPAGE_CAP as usize]);
        }
        for pg in &mut self.hash_pages {
            pg.fill(OVF_SLOT_EMPTY);
        }
        self.nused = 0;
        self.ntomb = 0;
        for cid in 0..self.chunks.len() {
            for idx in 0..self.chunks[cid].len() {
                let (k, tg) = self.chunks[cid][idx];
                self.hash_insert(k, cid as u32, idx as u32, tg);
            }
        }
    }

    fn insert(&mut self, k: SynthKey) {
        if self.chunks.is_empty() || self.chunks.last().unwrap().len() >= SIFT_ROWLOCK_CHUNK_ENTRIES
        {
            self.chunks
                .push(Vec::with_capacity(SIFT_ROWLOCK_CHUNK_ENTRIES));
        }
        if root_needs_hash_spare(self.nentries, self.nhash_pages, self.nhash_pages) {
            self.hash_rebuild(self.nhash_pages * 2);
        } else if root_needs_rehash(self.nhash_pages, self.nused, self.ntomb) {
            self.hash_rebuild(self.nhash_pages);
        }
        let cid = (self.chunks.len() - 1) as u32;
        let idx = self.chunks[cid as usize].len() as u32;
        let tg = k.tag();
        self.chunks[cid as usize].push((k, tg));
        self.nentries += 1;
        self.hash_insert(k, cid, idx, tg);
    }

    fn remove_legacy(&mut self, k: SynthKey) {
        let Some((e_cid, e_idx)) = self.hash_delete(k) else {
            return;
        };
        let last_cid = (self.chunks.len() - 1) as u32;
        let last_idx = (self.chunks[last_cid as usize].len() - 1) as u32;
        if (e_cid, e_idx) != (last_cid, last_idx) {
            let last_key = self.chunks[last_cid as usize][last_idx as usize].0;
            let _ = self.hash_delete(last_key);
        }
        let last = self.chunks[last_cid as usize].pop().unwrap();
        self.nentries -= 1;
        if (e_cid, e_idx) != (last_cid, last_idx) {
            self.chunks[e_cid as usize][e_idx as usize] = last;
            self.hash_insert(last.0, e_cid, e_idx, last.1);
        }
        if self.chunks[last_cid as usize].is_empty() {
            self.chunks.pop();
        }
        if self.chunks.is_empty() {
            return;
        }
        if root_should_shrink_hash(self.nhash_pages, self.nhash_pages, self.nentries) {
            self.hash_rebuild(self.nhash_pages / 2);
        } else if root_needs_rehash(self.nhash_pages, self.nused, self.ntomb) {
            self.hash_rebuild(self.nhash_pages);
        }
    }

    fn remove_inplace_deferred(&mut self, k: SynthKey) {
        let Some((e_cid, e_idx)) = self.hash_delete(k) else {
            return;
        };
        let last_cid = (self.chunks.len() - 1) as u32;
        let last_idx = (self.chunks[last_cid as usize].len() - 1) as u32;
        if (e_cid, e_idx) != (last_cid, last_idx) {
            let last = self.chunks[last_cid as usize][last_idx as usize];
            let last_pos = self.hash_find(last.0).map(|(p, _, _)| p);
            self.chunks[last_cid as usize].pop();
            self.nentries -= 1;
            self.chunks[e_cid as usize][e_idx as usize] = last;
            if let Some(pos) = last_pos {
                self.hash_pages[(pos >> OVF_HPAGE_SHIFT) as usize]
                    [(pos & OVF_HPAGE_MASK) as usize] = slot_pack(e_cid, last.1, e_idx);
            } else {
                self.hash_insert(last.0, e_cid, e_idx, last.1);
            }
        } else {
            self.chunks[last_cid as usize].pop();
            self.nentries -= 1;
        }
        if self.chunks[last_cid as usize].is_empty() {
            self.chunks.pop();
        }
        if self.chunks.is_empty() {
            return;
        }
        let cap = self.nhash_pages << OVF_HPAGE_SHIFT;
        if self.nhash_pages > 0 && self.nused + self.ntomb + 1 >= cap {
            self.hash_rebuild(self.nhash_pages);
        }
    }

    fn finish_deferred(&mut self) {
        if self.chunks.is_empty() {
            return;
        }
        if root_should_shrink_hash(self.nhash_pages, self.nhash_pages, self.nentries) {
            let mut target = self.nhash_pages / 2;
            while root_should_shrink_hash(target, target, self.nentries) {
                target /= 2;
            }
            self.hash_rebuild(target);
        } else if root_needs_rehash(self.nhash_pages, self.nused, self.ntomb) {
            self.hash_rebuild(self.nhash_pages);
        }
    }
}

#[test]
fn ovf_inplace_slot_swap_and_deferred_rehash_bench() {
    use std::time::Instant;

    const TOTAL: usize = 8_192;
    const DRAIN: usize = 8_000;
    let keys: Vec<SynthKey> = (0..TOTAL)
        .map(|i| SynthKey {
            db_oid: 1,
            rel_number: 42,
            tid: ((i as u64 + 1) << 16) | ((i % 200) as u64 + 1),
        })
        .collect();

    let mut legacy = SynthOvfRoot::new(1);
    let mut opt = SynthOvfRoot::new(1);
    for &k in &keys {
        legacy.insert(k);
        opt.insert(k);
    }
    legacy.rebuilds = 0;
    legacy.tombstones_written = 0;
    opt.rebuilds = 0;
    opt.tombstones_written = 0;

    // Drain from front so almost every removal hits e != last.
    let t0 = Instant::now();
    for &k in &keys[..DRAIN] {
        legacy.remove_legacy(k);
    }
    let dt_before = t0.elapsed();

    let t1 = Instant::now();
    for &k in &keys[..DRAIN] {
        opt.remove_inplace_deferred(k);
    }
    opt.finish_deferred();
    let dt_after = t1.elapsed();

    assert_eq!(legacy.nentries, (TOTAL - DRAIN) as u32);
    assert_eq!(opt.nentries, (TOTAL - DRAIN) as u32);
    assert_eq!(opt.nused, opt.nentries);
    assert_eq!(opt.ntomb, 0);
    assert_eq!(opt.nhash_pages, 1);
    assert!(
        opt.tombstones_written < legacy.tombstones_written,
        "opt tombs={} legacy tombs={}",
        opt.tombstones_written,
        legacy.tombstones_written
    );
    assert!(opt.rebuilds < legacy.rebuilds);

    for &k in &keys[..DRAIN] {
        assert_eq!(opt.hash_find(k), None);
    }
    for &k in &keys[DRAIN..] {
        let Some((_, cid, idx)) = opt.hash_find(k) else {
            panic!("missing live key {:?}", k);
        };
        assert_eq!(opt.chunks[cid as usize][idx as usize].0, k);
    }

    eprintln!(
        "[bench ovf_drain TOTAL={TOTAL} DRAIN={DRAIN}] before={:?} (rebuilds={}, tombs={}) after={:?} (rebuilds={}, tombs={}) speedup={:.1}x",
        dt_before,
        legacy.rebuilds,
        legacy.tombstones_written,
        dt_after,
        opt.rebuilds,
        opt.tombstones_written,
        dt_before.as_secs_f64() / dt_after.as_secs_f64().max(1e-9),
    );
}

#[test]
fn settle_batch_single_pass_bucketing_and_esc_batching_bench() {
    use std::collections::HashMap;
    use std::time::Instant;

    const NPARTITIONS: usize = 256;
    const NRECS: usize = 16_384;

    let recs: Vec<(SynthKey, u64)> = (0..NRECS)
        .map(|i| {
            let k = SynthKey {
                db_oid: 1,
                rel_number: 7,
                tid: ((i as u64 + 1) << 16) | 1,
            };
            (k, (i % 4) as u64)
        })
        .collect();

    let stripe_of = |k: &SynthKey| -> usize { (k.hash() as usize) % NPARTITIONS };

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
