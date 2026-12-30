//! Unit tests for safe-Rust FSM slab, directory, queue, sweep, and
//! bulk-run state machines (`sift-f2-fsm`).

use sift_f2_fsm::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use sift_f2_fsm::slab::{
    SlabDirectory, slab_init, slab_mark_allocated,
};
use sift_f2_fsm::slab_reclaim::{
    build_relocated_chain_page, pending_meta_reclaimable_blocks, plan_host_move,
    plan_sparse_repack_floor, plan_tail_slab_move, slabs_drop_in_table, slabs_idle_from_table,
    spills_into_empty_tail_slab,
};
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SiftFsmExtent,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::BlockNo;

#[test]
fn slab_reclaim_host_move_tail_and_idle_drop() {
    let mut s0 = slab_init(BlockNo::new(2), 8).expect("s0");
    slab_mark_allocated(&mut s0, BlockNo::new(2)).expect("blk 2");
    let s1 = slab_init(BlockNo::new(64), 32).expect("s1");
    let mut slabs = vec![s0, s1];
    let mut mf = 7 + 32;
    let idle = slabs_idle_from_table(&slabs, mf, BlockNo::new(96), false, true, false);
    assert_eq!(idle.len(), 1);
    assert_eq!((idle[0].start, idle[0].nblocks), (72, 24));
    assert!(!spills_into_empty_tail_slab(
        &slabs,
        BlockNo::new(96),
        mf,
        &idle,
        31
    ));
    assert!(spills_into_empty_tail_slab(
        &slabs,
        BlockNo::new(96),
        mf,
        &idle,
        32
    ));

    slabs_drop_in_table(&mut slabs, &mut mf, &idle);
    assert_eq!(slabs.len(), 2);
    assert_eq!(slabs[1].nblocks, 8);
    assert_eq!(mf, 15);

    // Tail slab move planner.
    let mut tail = slab_init(BlockNo::new(200), 16).expect("tail");
    slab_mark_allocated(&mut tail, BlockNo::new(200)).expect("alloc");
    let merge_first = [0u32; 32];
    let mut mf_arr = merge_first;
    mf_arr[16] = 40;
    let planned = plan_tail_slab_move(&[s0, tail], BlockNo::new(216), 8, 16, &mf_arr, 1);
    assert_eq!(planned, Some(SiftFsmExtent::new(40, 16, 0)));

    // Chain host relocation plan and page build.
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    root.chain = 300;
    root.meta.meta_free_count = 40;
    let mut old_host = slab_init(BlockNo::new(300), 16).expect("host");
    slab_mark_allocated(&mut old_host, BlockNo::new(300)).expect("host page");
    let lower = slab_init(BlockNo::new(100), 16).expect("lower");
    let cp = FsmChainPage {
        chain: 0,
        slabs: vec![old_host, lower],
    };
    let mut dir = SlabDirectory {
        page_blks: vec![BlockNo::new(1), BlockNo::new(300)],
        chain_pages: vec![cp],
        index: Vec::new(),
        chain_dirty: vec![false],
    };
    dir.reindex(&root);
    let mv = plan_host_move(&dir, &root).expect("host move plan");
    assert_eq!(mv.owner_blk, BlockNo::new(300));
    assert_eq!(mv.target_start, BlockNo::new(100));

    let rebuilt = build_relocated_chain_page(
        &dir.chain_pages[0].slabs,
        0,
        BlockNo::new(300),
        1,
        BlockNo::new(100),
    )
    .expect("rebuilt chain page");
    assert_eq!(rebuilt.slabs[0].start, 100);
    assert_eq!(rebuilt.slabs[1].start, 300);
    assert_eq!(plan_sparse_repack_floor(&dir, &root), None);

    // Pending meta reclaimable blocks.
    assert_eq!(pending_meta_reclaimable_blocks(4, true, 16, 4, 20, 4), 16);
    assert_eq!(
        pending_meta_reclaimable_blocks(2, true, 32, 10, 20, 4),
        32 - 8
    );
    assert_eq!(pending_meta_reclaimable_blocks(0, true, 16, 4, 20, 4), 0);
}

#[test]
fn repack_lists_skips_wal_snapshot_conflict_under_exclusive_lock() {
    use core::cell::RefCell;
    use sift_f2_fsm::repack::{
        RepackCommit, RepackEnv, RepackHost, RepackMode, RepackVisit, repack_lists,
    };
    use sift_host::SiftError;

    struct MockHost {
        root: [u8; BLCKSZ],
        q_blk: u32,
        q_page: [u8; BLCKSZ],
        hw: u32,
        conflicts: RefCell<Vec<u64>>,
    }
    impl RepackHost for MockHost {
        fn check_interrupts(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn high_water(&self) -> Result<u32, SiftError> {
            Ok(self.hw)
        }
        fn read_root(&self) -> Result<[u8; BLCKSZ], SiftError> {
            Ok(self.root)
        }
        fn read_chain_page(&self, _blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
            Err(SiftError::invalid("unexpected chain read"))
        }
        fn read_list_page(&self, blk: u32, _cls: u16) -> Result<[u8; BLCKSZ], SiftError> {
            assert_eq!(blk, self.q_blk);
            Ok(self.q_page)
        }
        fn quarantine_lag(&self, _held: u64) -> Result<u64, SiftError> {
            Ok(INVALID_FULL_XID)
        }
        fn bridge_fenced(
            &self,
            _start: u32,
            _nblocks: u32,
            _safexid: u64,
        ) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn wal_snapshot_conflict(&self, max_matured: u64) -> Result<(), SiftError> {
            self.conflicts.borrow_mut().push(max_matured);
            Ok(())
        }
        fn claim_slab(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn recycle_tail_slabs(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn commit_repack(&self, _commit: &RepackCommit) -> Result<(), SiftError> {
            Ok(())
        }
        fn phase_visit(&self, _visit: RepackVisit) {}
    }

    let make_host = || {
        let mut root = FsmRootPage::build_initial(BlockNo::new(2));
        let q_blk = 3u32;
        slab_mark_allocated(&mut root.slabs[0], BlockNo::new(q_blk)).expect("alloc q_blk");
        root.meta.meta_free_count = root.meta.meta_free_count.saturating_sub(1);
        root.meta.quarantine_head = q_blk;
        root.meta.quarantine_tail = q_blk;
        root.meta.quarantine_blocks = 8;
        root.meta.quarantine_extents = 1;
        root.root_v2.quarantine_min_safexid = 500;
        root.root_v2.quarantine_min_count = 1;
        let mut root_buf = [0u8; BLCKSZ];
        root.encode_into(&mut root_buf, true).expect("encode root");

        let mut q = FsmListPage::new(SIFT_FSM_CLASS_QUEUE, 0, 0xFFFF_FFFF);
        q.entries.push(SiftFsmExtent::new(32, 8, 500));
        let mut q_buf = [0u8; BLCKSZ];
        q.encode_into(&mut q_buf, true).expect("encode q");

        MockHost {
            root: root_buf,
            q_blk,
            q_page: q_buf,
            hw: 40,
            conflicts: RefCell::new(Vec::new()),
        }
    };

    let base_env = RepackEnv {
        replayed: true,
        exclusive: false,
        vacuum_reading: false,
        trim_inner_slabs: false,
        is_index: true,
        is_relation: true,
        meta_move_active: false,
        max_root_slabs: 8,
        nblocks: 40,
        horizon: 600,
        standby_horizon: INVALID_FULL_XID,
        standby_lag: INVALID_FULL_XID,
    };

    let host_online = make_host();
    let (freed, _) =
        repack_lists(&host_online, &base_env, true, RepackMode::Reclaim).expect("online");
    assert_eq!(freed, 8);
    assert_eq!(*host_online.conflicts.borrow(), vec![500]);

    let host_excl = make_host();
    let mut excl_env = base_env;
    excl_env.exclusive = true;
    let (freed, _) = repack_lists(&host_excl, &excl_env, true, RepackMode::Reclaim).expect("excl");
    assert_eq!(freed, 8);
    assert!(host_excl.conflicts.borrow().is_empty());
}

#[test]
fn rehome_sparse_lists_bounds_list_next_under_lsn_churn() {
    use core::cell::Cell;
    use sift_f2_fsm::slab_ops::{SparseCursorCache, SparseRehomeHost, rehome_sparse_lists};
    use sift_f2_fsm::sweep::RelLocator;
    use sift_host::SiftError;

    const INVALID_BLK: u32 = u32::MAX;
    const L: u32 = 512;
    const MAX_PAGES: u32 = 8;
    const SCAN_MAX: u32 = 64;

    struct CountingSparseHost {
        lsn: Cell<u64>,
        list_next_calls: Cell<u32>,
    }

    impl SparseRehomeHost for CountingSparseHost {
        fn root_lsn(&self) -> Result<u64, SiftError> {
            Ok(self.lsn.get())
        }
        fn sparse_repack_floor(&self) -> Result<(u32, bool), SiftError> {
            Ok((1000, false))
        }
        fn list_head(&self, cls: i32) -> Result<u32, SiftError> {
            Ok(if cls == 0 { 1 } else { INVALID_BLK })
        }
        fn list_next(&self, _cls: i32, blk: u32) -> Result<u32, SiftError> {
            self.list_next_calls.set(self.list_next_calls.get() + 1);
            if blk < L {
                Ok(blk + 1)
            } else {
                Ok(INVALID_BLK)
            }
        }
        fn rehome_list_page(&self, _cls: i32, _prev: u32, blk: u32) -> Result<u32, SiftError> {
            Ok(blk)
        }
    }

    let host = CountingSparseHost {
        lsn: Cell::new(100),
        list_next_calls: Cell::new(0),
    };
    let mut cache = SparseCursorCache::new();
    let loc = RelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
    };

    // Advance cursor deep into the 512-page list across 4 steady calls (skip -> 256).
    let mut max_steady = 0u32;
    for _ in 0..4 {
        host.list_next_calls.set(0);
        let _ = rehome_sparse_lists(&mut cache, loc, &host, MAX_PAGES, SCAN_MAX)
            .expect("steady rehome");
        let calls = host.list_next_calls.get();
        max_steady = max_steady.max(calls);
        assert!(
            calls <= SCAN_MAX,
            "steady call exceeded scan_max: {calls} > {SCAN_MAX}"
        );
    }

    // Now increment root_lsn between calls so cur.root_lsn != lsn triggers catch-up.
    let mut max_churn = 0u32;
    for step in 0..8 {
        host.lsn.set(200 + step);
        host.list_next_calls.set(0);
        let _ = rehome_sparse_lists(&mut cache, loc, &host, MAX_PAGES, SCAN_MAX)
            .expect("churn rehome");
        let calls = host.list_next_calls.get();
        max_churn = max_churn.max(calls);
        assert!(
            calls <= SCAN_MAX,
            "lsn-churn step {step} exceeded scan_max: {calls} > {SCAN_MAX}"
        );
    }
    eprintln!(
        "rehome_sparse_lists_bench: L={L} scan_max={SCAN_MAX} max_steady_list_next={max_steady} max_churn_list_next={max_churn}"
    );
}

#[test]
fn online_reclaim_negative_cache_keying_and_invalidation() {
    use sift_f2_fsm::slab_ops::OnlineReclaimNegativeCache;
    use sift_f2_fsm::sweep::RelLocator;

    let mut cache = OnlineReclaimNegativeCache::new();
    let loc_a = RelLocator::new(1, 2, 10);
    let loc_b = RelLocator::new(1, 2, 20);

    // root_lsn == 0 is never cached and never hits.
    cache.record_clean(loc_a, 0, 512);
    assert!(!cache.is_clean(loc_a, 0, 512));

    // Identical (loc, root_lsn, hw) with root_lsn != 0 hits.
    cache.record_clean(loc_a, 1000, 512);
    assert!(cache.is_clean(loc_a, 1000, 512));
    assert!(!cache.is_clean(loc_b, 1000, 512));

    // root_lsn change misses even if chain_stamp / meta_free_count would be unchanged.
    assert!(!cache.is_clean(loc_a, 1001, 512));

    // hw change misses.
    assert!(!cache.is_clean(loc_a, 1000, 513));

    // Updating same loc replaces its slot cleanly.
    cache.record_clean(loc_a, 1001, 513);
    assert!(!cache.is_clean(loc_a, 1000, 512));
    assert!(cache.is_clean(loc_a, 1001, 513));

    // forget(loc) clears only that relation.
    cache.record_clean(loc_b, 2000, 1024);
    cache.forget(loc_a);
    assert!(!cache.is_clean(loc_a, 1001, 513));
    assert!(cache.is_clean(loc_b, 2000, 1024));
}

#[test]
fn online_reclaim_coalesced_scan_drops_chain_reads_from_3x_to_1x_and_0x() {
    use core::cell::Cell;
    use sift_alloc::{BudgetClass, MemPressure};
    use sift_f2_fsm::slab_ops::{OnlineReclaimNegativeCache, plan_online_reclaim_coalesced};
    use sift_f2_fsm::slab_reclaim::{plan_empty_slabs, plan_suffix_trims};
    use sift_f2_fsm::sweep::RelLocator;
    use sift_host::{Host, RelHandle, SiftError, TrackerHandle};
    use std::collections::HashMap;

    struct CountingChainHost {
        pages: HashMap<u32, [u8; BLCKSZ]>,
        chain_reads: Cell<u32>,
    }

    impl Host for CountingChainHost {
        fn interrupt_pending(&self) -> bool {
            false
        }
        fn check_interrupts_slow(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn mem_pressure(&self, _tracker: Option<TrackerHandle>, _force: bool) -> MemPressure {
            MemPressure::Ok
        }
        fn mem_budget_bytes(&self, _class: BudgetClass, _a: i32, _b: i32) -> usize {
            64 * 1024 * 1024
        }
        fn pin_heap(&self) {}
        fn read_page(
            &self,
            _rel: RelHandle,
            blk: u32,
            dst: &mut [u8; BLCKSZ],
        ) -> Result<(), SiftError> {
            self.chain_reads.set(self.chain_reads.get() + 1);
            let src = self
                .pages
                .get(&blk)
                .ok_or_else(|| SiftError::invalid(format!("missing page {blk}")))?;
            dst[..BLCKSZ].copy_from_slice(src);
            Ok(())
        }
        fn hash_bytes_ext(&self, _data: &[u8], _seed: u64) -> u64 {
            0
        }
        fn hash_u32_ext(&self, _val: u32, _seed: u64) -> u64 {
            0
        }
        fn lz4_compress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<usize, SiftError> {
            Err(SiftError::invalid("unused"))
        }
        fn lz4_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
            Err(SiftError::invalid("unused"))
        }
        fn zstd_compress(
            &self,
            _src: &[u8],
            _level: i32,
            _dst: &mut [u8],
        ) -> Result<usize, SiftError> {
            Err(SiftError::invalid("unused"))
        }
        fn zstd_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
            Err(SiftError::invalid("unused"))
        }
        fn log(&self, _level: u8, _msg: &str) {}
    }

    // Build a root + 4 FSLB chain pages whose slabs are partially full (nothing reclaimable),
    // but meta_free_count > reserve + min_trim so all 3 planners are eligible to scan.
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    root.page_lsn = 500;
    root.chain = 100;
    let mut free_total = 0u32;
    // Root slab 0: 8 blocks, block 2 already allocated by build_initial; mark 3..6 (4 used, 4 free).
    for b in 3..6 {
        slab_mark_allocated(&mut root.slabs[0], BlockNo::new(b)).expect("root alloc");
    }
    free_total += 4;
    // Root slab 1 (kept): 32 blocks, 18 used, 14 free (nblocks < 64 so not suffix-trimmable).
    let mut r1 = slab_init(BlockNo::new(16), 32).expect("root slab 1");
    for b in 16..(16 + 18) {
        slab_mark_allocated(&mut r1, BlockNo::new(b)).expect("root1 alloc");
    }
    root.slabs.push(r1);
    free_total += 14;

    let mut pages = HashMap::new();
    let chain_starts = [100u32, 200, 300, 400];
    for (idx, &start) in chain_starts.iter().enumerate() {
        let mut s = slab_init(BlockNo::new(start), 32).expect("chain slab");
        // Mark host block + 28 other blocks allocated (29 used, 3 free -> not empty, not sparse/trim).
        for b in start..(start + 29) {
            slab_mark_allocated(&mut s, BlockNo::new(b)).expect("chain alloc");
        }
        free_total += 3;
        let cp = FsmChainPage {
            chain: chain_starts.get(idx + 1).copied().unwrap_or(0),
            slabs: vec![s],
        };
        let mut buf = [0u8; BLCKSZ];
        cp.encode_into(&mut buf, true).expect("encode chain");
        pages.insert(start, buf);
    }
    root.meta.meta_free_count = free_total; // 36 > reserve(16) + min_trim(8)

    let host = CountingChainHost {
        pages,
        chain_reads: Cell::new(0),
    };
    let rel = RelHandle::null();
    let loc = RelLocator::new(1, 2, 3);
    let hw = 4096u32;

    // Baseline uncoalesced: 3 independent SlabDirectory::load calls (empty + suffix + sparse).
    host.chain_reads.set(0);
    let d1 = SlabDirectory::load(&host, rel, &root, hw as usize).expect("d1");
    let e_base = plan_empty_slabs(&d1, &root, BlockNo::new(hw), false, 64);
    let d2 = SlabDirectory::load(&host, rel, &root, hw as usize).expect("d2");
    let s_base = plan_suffix_trims(&d2, &root, BlockNo::new(hw), 32);
    let d3 = SlabDirectory::load(&host, rel, &root, hw as usize).expect("d3");
    let f_base = plan_sparse_repack_floor(&d3, &root);
    let base_reads = host.chain_reads.get();
    assert_eq!(base_reads, 12); // 3 * 4 chain pages
    assert!(e_base.is_empty() && s_base.is_empty() && f_base.is_none());

    // Coalesced call 1 (cold cache / changed root): exactly 1x chain walk (4 reads).
    let mut neg_cache = OnlineReclaimNegativeCache::new();
    host.chain_reads.set(0);
    let p1 = plan_online_reclaim_coalesced(&host, rel, &root, loc, hw, 64, 32, &neg_cache)
        .expect("p1");
    let coalesced_cold_reads = host.chain_reads.get();
    assert_eq!(coalesced_cold_reads, 4);
    assert!(p1.scanned);
    assert_eq!(p1.empty, e_base);
    assert_eq!(p1.suffix, s_base);
    assert_eq!(p1.sparse_floor, f_base);
    neg_cache.record_clean(loc, p1.root_lsn, hw);

    // Coalesced call 2 (unchanged root_lsn & hw): 0x chain reads!
    host.chain_reads.set(0);
    let p2 = plan_online_reclaim_coalesced(&host, rel, &root, loc, hw, 64, 32, &neg_cache)
        .expect("p2");
    let coalesced_warm_reads = host.chain_reads.get();
    assert_eq!(coalesced_warm_reads, 0);
    assert!(!p2.scanned);

    // Coalesced call 3 (root_lsn advanced with identical chain_stamp/meta_free_count): 1x chain walk (4 reads).
    root.page_lsn = 501;
    host.chain_reads.set(0);
    let p3 = plan_online_reclaim_coalesced(&host, rel, &root, loc, hw, 64, 32, &neg_cache)
        .expect("p3");
    let coalesced_changed_reads = host.chain_reads.get();
    assert_eq!(coalesced_changed_reads, 4);
    assert!(p3.scanned);

    eprintln!(
        "online_reclaim_coalesced_bench: chain_pages=4 baseline_reads={base_reads} coalesced_cold_reads={coalesced_cold_reads} coalesced_warm_reads={coalesced_warm_reads} coalesced_changed_reads={coalesced_changed_reads}"
    );
}

#[test]
fn pick_free_slab_owner_prefers_lowest_start_and_ignores_skip_hint_when_bloated() {
    use sift_f2_fsm::alloc::pick_free_slab_owner;
    use std::collections::HashMap;

    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    // Fill root slab 0 completely so root cannot satisfy allocation.
    for b in 3..10 {
        slab_mark_allocated(&mut root.slabs[0], BlockNo::new(b)).expect("fill root0");
    }
    root.chain = 5000;
    root.meta.meta_free_count = 300; // > 256 -> must ignore skip_hint and pick lowest start

    // Chain page 1 at block 5000 (high start), partial slab.
    let mut c1_host = slab_init(BlockNo::new(5000), 64).expect("c1_host");
    slab_mark_allocated(&mut c1_host, BlockNo::new(5000)).expect("c1_host blk");
    slab_mark_allocated(&mut c1_host, BlockNo::new(5001)).expect("c1_host used");
    let cp1 = FsmChainPage {
        chain: 1000,
        slabs: vec![c1_host],
    };
    let mut cp1_buf = [0u8; BLCKSZ];
    cp1.encode_into(&mut cp1_buf, true).expect("encode cp1");

    // Chain page 2 at block 1000 (lower start), partial slab.
    let mut c2_host = slab_init(BlockNo::new(1000), 64).expect("c2_host");
    slab_mark_allocated(&mut c2_host, BlockNo::new(1000)).expect("c2_host blk");
    slab_mark_allocated(&mut c2_host, BlockNo::new(1001)).expect("c2_host used");
    let cp2 = FsmChainPage {
        chain: 0,
        slabs: vec![c2_host],
    };
    let mut cp2_buf = [0u8; BLCKSZ];
    cp2.encode_into(&mut cp2_buf, true).expect("encode cp2");

    let mut root_buf = [0u8; BLCKSZ];
    root.encode_into(&mut root_buf, true).expect("encode root");

    let mut pages = HashMap::new();
    pages.insert(5000u32, cp1_buf);
    pages.insert(1000u32, cp2_buf);

    let (owner, slab_idx, new_hint) =
        pick_free_slab_owner(&root_buf, true, 5000, |blk| Ok(pages[&blk]))
            .expect("pick")
            .expect("some owner");
    assert_eq!(owner, 1000, "must pick lowest-start slab owner, ignoring skip_hint");
    assert_eq!(slab_idx, 0);
    assert_eq!(new_hint, 0, "must reset skip_hint when meta_free_count > 256");
}

#[test]
fn reclaim_eliminates_swiss_cheesed_free_slab_bloat() {
    use sift_f2_fsm::slab::{slab_first_free, slab_used_count};
    use sift_f2_fsm::slab_reclaim::{plan_empty_slabs, plan_suffix_trims};

    // Build 400 slabs across root (16) + 2 FSLB chain pages (192 + 192 = 384).
    // Mix of empty interior slabs, 32/64-block interior slabs with >= 25% trailing free
    // (prefix * 4 > nblocks), an empty chain host with lower free slab on another page,
    // and sparse interior slabs holding 1-2 pages each.
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    // Keep root slab 0 (start=2, n=8, 1 used) and root slab 1 (start=32, n=256, 4 used)
    // so lower slabs have room to absorb sparse interior pages.
    let mut r1 = slab_init(BlockNo::new(32), 256).expect("r1");
    for b in 32..36 {
        slab_mark_allocated(&mut r1, BlockNo::new(b)).expect("r1 alloc");
    }
    root.slabs.push(r1);

    let mut next_start = 512u32;
    let mut alloc_slab =
        |nblocks: u32, used_prefix: u32, pin_tail: bool| -> sift_f2_fsm::wire::SiftFsmSlab {
            let mut s = slab_init(BlockNo::new(next_start), nblocks).expect("slab");
            for b in next_start..(next_start + used_prefix) {
                slab_mark_allocated(&mut s, BlockNo::new(b)).expect("alloc");
            }
            if pin_tail {
                slab_mark_allocated(&mut s, BlockNo::new(next_start + nblocks - 1))
                    .expect("tail alloc");
            }
            next_start += nblocks + 64;
            s
        };

    // 14 additional root slabs (total 16 root slabs): interior trimmable (n=32, used=10 -> 68% free)
    // and empty interior slabs.
    for i in 0..14 {
        let s = if i % 2 == 0 {
            alloc_slab(64, 0, false)
        } else {
            alloc_slab(32, 10, false)
        };
        root.slabs.push(s);
    }

    // Chain page 1: 192 slabs. Host slab at index 0 has only itself used (used=1);
    // remaining 191 slabs are a mix of empty, trimmable (n=64, used=18 -> prefix*4=72 > 64),
    // and Swiss-cheesed sparse slabs (1 block pinned at tail, un-trimmable).
    let cp1_host = alloc_slab(64, 1, false);
    let cp1_blk = cp1_host.start;
    let mut cp1_slabs = vec![cp1_host];
    for i in 0..191 {
        let s = match i % 8 {
            0 | 1 => alloc_slab(64, 0, false), // empty interior
            2 => alloc_slab(64, 18, false),    // trimmable interior (prefix*4=72 > 64)
            _ => alloc_slab(64, 0, true),      // Swiss-cheesed sparse interior (un-trimmable)
        };
        cp1_slabs.push(s);
    }

    // Chain page 2: 192 slabs. Host slab at index 0 has only itself used (used=1),
    // and all its other slabs are HIGHER than cp2_host.start (so cross-page host move is needed!).
    let cp2_host = alloc_slab(64, 1, false);
    let cp2_blk = cp2_host.start;
    let mut cp2_slabs = vec![cp2_host];
    for i in 0..191 {
        let s = match i % 8 {
            0 | 1 => alloc_slab(64, 0, false), // empty interior
            2 => alloc_slab(32, 10, false),    // trimmable interior (n=32 < 64)
            _ => alloc_slab(64, 0, true),      // Swiss-cheesed sparse interior (un-trimmable)
        };
        cp2_slabs.push(s);
    }

    root.chain = cp1_blk;
    let mut dir = SlabDirectory {
        page_blks: vec![BlockNo::new(1), BlockNo::new(cp1_blk), BlockNo::new(cp2_blk)],
        chain_pages: vec![
            FsmChainPage {
                chain: cp2_blk,
                slabs: cp1_slabs,
            },
            FsmChainPage {
                chain: 0,
                slabs: cp2_slabs,
            },
        ],
        index: Vec::new(),
        chain_dirty: vec![false, false],
    };
    dir.reindex(&root);
    assert_eq!(dir.index.len(), 400);

    let count_free = |d: &SlabDirectory, r: &FsmRootPage| -> u32 {
        r.slabs
            .iter()
            .chain(d.chain_pages.iter().flat_map(|cp| cp.slabs.iter()))
            .map(|s| s.nblocks - slab_used_count(s))
            .sum()
    };
    let initial_free = count_free(&dir, &root);
    root.meta.meta_free_count = initial_free;
    let hw = BlockNo::new(next_start + 128);

    // 1. Cross-page host move must find a lower slab across dir for cp1/cp2 host.
    let hm = plan_host_move(&dir, &root);
    assert!(
        hm.is_some(),
        "plan_host_move must find a lower slab across dir for an empty chain host"
    );

    // 2. Relaxed suffix trims must trim 32-block and 64-block interior slabs with >=25% free.
    let trims = plan_suffix_trims(&dir, &root, hw, 400);
    assert!(
        trims.len() >= 50,
        "expected >=50 interior suffix trims with relaxed threshold, got {}",
        trims.len()
    );

    // 3. Simulate full reclaim: recycle empty slabs + trim suffixes + evacuate sparse interior
    // slabs into lower slabs, then assert >95% of initial free_slab bloat is reclaimed.
    let apply_empty_and_suffix = |d: &mut SlabDirectory, r: &mut FsmRootPage| {
        loop {
            d.reindex(r);
            let mut progress = false;
            let empties = plan_empty_slabs(d, r, hw, false, 64);
            if !empties.is_empty() {
                for v in empties {
                    if v.owner_blk.as_u32() == 1 {
                        if let Some(pos) = r.slabs.iter().position(|s| s.start == v.start.as_u32())
                        {
                            r.slabs.remove(pos);
                            r.meta.meta_free_count -= v.nblocks;
                            progress = true;
                        }
                    } else if let Some(p_idx) = d
                        .page_blks
                        .iter()
                        .skip(1)
                        .position(|&b| b == v.owner_blk)
                    {
                        let cp = &mut d.chain_pages[p_idx];
                        if let Some(pos) = cp.slabs.iter().position(|s| s.start == v.start.as_u32())
                        {
                            cp.slabs.remove(pos);
                            r.meta.meta_free_count -= v.nblocks;
                            progress = true;
                        }
                    }
                }
            }
            d.reindex(r);
            let trims = plan_suffix_trims(d, r, hw, 32);
            if !trims.is_empty() {
                for v in trims {
                    let trim = v.old_nblocks - v.keep;
                    let apply = |s: &mut sift_f2_fsm::wire::SiftFsmSlab| {
                        s.nblocks = v.keep;
                        for b in v.keep..v.old_nblocks {
                            s.free[(b / 64) as usize] &= !(1u64 << (b % 64));
                        }
                    };
                    if v.owner_blk.as_u32() == 1 {
                        if let Some(s) = r.slabs.iter_mut().find(|s| s.start == v.start.as_u32()) {
                            apply(s);
                            r.meta.meta_free_count -= trim;
                            progress = true;
                        }
                    } else if let Some(p_idx) = d
                        .page_blks
                        .iter()
                        .skip(1)
                        .position(|&b| b == v.owner_blk)
                    {
                        if let Some(s) = d.chain_pages[p_idx]
                            .slabs
                            .iter_mut()
                            .find(|s| s.start == v.start.as_u32())
                        {
                            apply(s);
                            r.meta.meta_free_count -= trim;
                            progress = true;
                        }
                    }
                }
            }
            if !progress {
                break;
            }
        }
    };

    apply_empty_and_suffix(&mut dir, &mut root);

    // Evacuate sparse interior slabs guided by plan_sparse_interior_slabs into lower slabs.
    dir.reindex(&root);
    let cut = sift_f2_fsm::slab_reclaim::plan_sparse_interior_slabs(&dir, &root)
        .expect("plan_sparse_interior_slabs must return a cut when bloated");
    assert!(
        cut.as_u32() > root.slabs[1].start,
        "cut must lie above kept root slabs"
    );
    let cut_raw = cut.as_u32();
    for cp in &mut dir.chain_pages {
        for (idx, s) in cp.slabs.iter_mut().enumerate() {
            if idx == 0 || s.start < cut_raw {
                continue;
            }
            let used = slab_used_count(s);
            if used > 0 && used <= 2 {
                for _ in 0..used {
                    if let Some(dst) = slab_first_free(&root.slabs[1]) {
                        slab_mark_allocated(&mut root.slabs[1], dst).expect("rehome alloc");
                    }
                }
                *s = slab_init(BlockNo::new(s.start), s.nblocks).expect("empty slab");
            }
        }
    }
    apply_empty_and_suffix(&mut dir, &mut root);

    // After reclamation, plan_sparse_interior_slabs must return None (no longer bloated).
    dir.reindex(&root);
    assert_eq!(
        sift_f2_fsm::slab_reclaim::plan_sparse_interior_slabs(&dir, &root),
        None
    );

    let final_free = count_free(&dir, &root);
    let reclaimed_pct = ((initial_free - final_free) as f64) * 100.0 / (initial_free as f64);
    eprintln!(
        "swiss_cheese_reclaim: initial_free={initial_free} final_free={final_free} reclaimed_pct={reclaimed_pct:.2}%"
    );
    assert!(
        reclaimed_pct > 95.0,
        "expected >95% free_slab bloat reclamation, got {reclaimed_pct:.2}% ({initial_free} -> {final_free})"
    );
}
