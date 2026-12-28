//! Integration tests for `sift_shm::dsmreg` and `sift_shm::vis`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_MAGIC, DSM_DIR_WARM_DSA, DSM_DIR_WARM_LEDGER, DSM_DYN_MAX,
    DSM_HANDLE_INVALID, DSM_NAME_LEN, DsmDir, DsmDirEnt, DsmDynBytes, cbuf_bytes, cbuf_copy,
    dyn_bytes_lookup, test_dsm_fail_matches,
};
use sift_shm::vis::{
    VM_VISIBLE_BITS, VisPageCache, VmPass, mask_past_heap, set_bit_range, vm_bytes_to_pagemask,
    vm_slice_allvisible,
};

fn zero_dir() -> Box<DsmDir> {
    let mut dir = Box::new(DsmDir {
        magic: 0,
        pad: 0,
        ent: std::array::from_fn(|_| DsmDirEnt {
            name: [0; _],
            build: [0; _],
            size: 0,
            handle: 0,
            users: AtomicU32::new(0),
        }),
    });
    dir.init();
    dir
}

#[test]
fn dsmreg_init_find_claim_reap_and_warm() {
    let mut dir = zero_dir();
    assert_eq!(dir.magic, DSM_DIR_MAGIC);
    assert_eq!(dir.claim_slot(DSM_DIR_ENTRIES), Some((0, None)));

    cbuf_copy(&mut dir.ent[0].name, b"leaf_cache");
    cbuf_copy(&mut dir.ent[0].build, b"buildA");
    dir.ent[0].size = 4096;
    dir.ent[0].handle = 101;
    dir.ent[0].users.store(1, Ordering::Relaxed);

    assert_eq!(dir.find_index(b"leaf_cache", b"buildA", 4096, 16), Some(0));
    assert_eq!(dir.find_index(b"leaf_cache", b"buildA", 0, 16), Some(0));
    assert_eq!(dir.find_index(b"leaf_cache", b"buildA", 8192, 16), None);
    assert_eq!(dir.find_index(b"leaf_cache", b"buildB", 4096, 16), None);

    // Slot 1: stale build with 0 users -> plain reapable
    cbuf_copy(&mut dir.ent[1].name, b"old_tbl");
    cbuf_copy(&mut dir.ent[1].build, b"buildOLD");
    dir.ent[1].size = 512;
    dir.ent[1].handle = 202;
    dir.ent[1].users.store(0, Ordering::Relaxed);
    assert!(dir.is_plain_reapable(1, b"leaf_cache", b"buildA", 4096));

    // Slot 2: same build, same name, different size, 0 users -> plain reapable
    cbuf_copy(&mut dir.ent[2].name, b"leaf_cache");
    cbuf_copy(&mut dir.ent[2].build, b"buildA");
    dir.ent[2].size = 2048;
    dir.ent[2].handle = 303;
    dir.ent[2].users.store(0, Ordering::Relaxed);
    assert!(dir.is_plain_reapable(2, b"leaf_cache", b"buildA", 4096));
    assert!(!dir.is_plain_reapable(2, b"other", b"buildA", 4096));

    // Claim under tight limit evicts idle slot 1 when all 2 slots occupied.
    assert_eq!(dir.claim_slot(2), Some((1, Some(202))));
    // When only slot 0 (mapped) is in limit=1, claim returns None.
    assert_eq!(dir.claim_slot(1), None);

    // Warm build collection: idle warm build returns all warm entries; active user blocks it.
    cbuf_copy(&mut dir.ent[3].name, b"warm_dsa");
    cbuf_copy(&mut dir.ent[3].build, b"buildWARM");
    dir.ent[3].handle = 404;
    dir.ent[3].users.store(DSM_DIR_WARM_DSA, Ordering::Relaxed);

    cbuf_copy(&mut dir.ent[4].name, b"warm_ledger");
    cbuf_copy(&mut dir.ent[4].build, b"buildWARM");
    dir.ent[4].handle = 405;
    dir.ent[4]
        .users
        .store(DSM_DIR_WARM_LEDGER, Ordering::Relaxed);

    let mut out = [0usize; DSM_DIR_ENTRIES];
    assert_eq!(dir.collect_idle_warm_build(b"buildWARM", &mut out), Some(2));
    assert_eq!(&out[..2], &[3, 4]);

    dir.ent[3]
        .users
        .store(DSM_DIR_WARM_DSA | 1, Ordering::Relaxed);
    assert_eq!(dir.collect_idle_warm_build(b"buildWARM", &mut out), None);

    // Clear handle and verify cbuf_bytes.
    dir.ent[4].handle = DSM_HANDLE_INVALID;
    assert_eq!(cbuf_bytes(&dir.ent[4].name), b"warm_ledger");
}

#[test]
fn dsmreg_test_fail_spec_and_dyn_bytes() {
    assert!(!test_dsm_fail_matches("", "foo", false));
    assert!(test_dsm_fail_matches("foo, bar", "my_bar_tbl", false));
    assert!(!test_dsm_fail_matches("bgworker:sched", "sched_1", false));
    assert!(test_dsm_fail_matches("bgworker:sched", "sched_1", true));
    assert!(test_dsm_fail_matches(
        "\"Upper\", other",
        "has_Upper",
        false
    ));
    assert!(!test_dsm_fail_matches("\"unclosed", "unclosed", false));

    let mut dyn_tbl: [DsmDynBytes; DSM_DYN_MAX] = core::array::from_fn(|_| DsmDynBytes {
        name: [0u8; DSM_NAME_LEN],
        bytes: AtomicU64::new(0),
    });
    cbuf_copy(&mut dyn_tbl[0].name, b"sift_cache_dsa");
    dyn_tbl[0].bytes.store(123_456, Ordering::Relaxed);
    assert_eq!(dyn_bytes_lookup(&dyn_tbl, b"sift_cache_dsa_v2"), 123_456);
    assert_eq!(dyn_bytes_lookup(&dyn_tbl, b"other"), 0);
}

#[test]
fn vis_pass_slice_mask_and_lru_cache() {
    // 1 full clean superblock (8 words = 256 pages) + 1 partial word of 5 all-visible pages.
    let mut pass = VmPass::new();
    let full_sb = [VM_VISIBLE_BITS; 8];
    pass.run_words(&full_sb);
    assert_eq!(pass.visible, 256);
    assert_eq!(pass.clean, 1);

    let tail_bytes = [0x55u8, 0x01u8]; // 4 + 1 = 5 pages all-visible
    pass.finish_tail_word(&tail_bytes, 5);
    pass.finish();
    assert_eq!(pass.visible, 261);
    assert_eq!(pass.clean, 2);

    // vm_slice_allvisible checks partial head/tail bytes and 8-byte aligned runs.
    let mut map = [0x55u8; 64];
    assert!(vm_slice_allvisible(&map, 1, 250));
    map[10] &= !0x04; // clear page 41
    assert!(!vm_slice_allvisible(&map, 1, 250));
    assert!(vm_slice_allvisible(&map, 0, 41));
    assert!(vm_slice_allvisible(&map, 42, 250));

    // vm_bytes_to_pagemask + mask_past_heap
    let mut vmbytes = [0x55u8; 64];
    vmbytes[0] = 0x51; // pages 0, 2, 3 visible; page 1 not visible
    let mut pmask = [0u64; 4];
    vm_bytes_to_pagemask(&vmbytes, &mut pmask);
    assert_eq!(pmask[0] & 0xF, 0b1101);
    mask_past_heap(70, 0, &mut pmask);
    assert_eq!(pmask[1], (1u64 << 6) - 1);
    assert_eq!(pmask[2], 0);
    assert_eq!(pmask[3], 0);

    // set_bit_range across word boundary
    let mut bits = [0u64; 2];
    set_bit_range(&mut bits, 60, 68);
    assert_eq!(bits[0], 0xF000_0000_0000_0000);
    assert_eq!(bits[1], 0x0000_0000_0000_000F);

    // VisPageCache LRU + stream pinning
    let mut cache = VisPageCache::new(2);
    let Some((s0, f0)) = cache.get_or_insert(10) else {
        panic!("slot 0");
    };
    assert!(!f0);
    cache.set_full_mask(s0, &[0xAA, 0xBB]);
    assert!(cache.stream_try_skip(10, 1));
    let Some((s1, _)) = cache.get_or_insert(20) else {
        panic!("slot 1");
    };
    cache.set_full_mask(s1, &[0xCC]);
    // Adding block 30 must evict unpinned 20, keeping pinned 10!
    assert!(cache.get_or_insert(30).is_some());
    assert!(cache.stream_try_skip(10, 2));
    assert!(!cache.stream_try_skip(20, 3));
    cache.unpin_all();
    assert_eq!(cache.last_skip(s0), 0);
}
