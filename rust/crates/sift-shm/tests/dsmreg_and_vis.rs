//! Integration tests for `sift_shm::dsmreg` and `sift_shm::vis`.

use core::sync::atomic::Ordering;

use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_DSA, DSM_DIR_WARM_LEDGER, DSM_DYN_MAX, DSM_NAME_LEN, DsmDir, DsmDirEnt, DsmDynBytes,
    dyn_bytes_lookup, test_dsm_fail_matches,
};
use sift_shm::vis::{
    VM_VISIBLE_BITS, VisPageCache, VmPass, mask_past_heap, set_bit_range, vm_bytes_to_pagemask, vm_slice_allvisible,
};

fn table(directory: &DsmDir, i: usize, (name, build): (&str, &str), size: u64, users: u32) {
    directory.ent[i].fill(name.as_bytes(), build.as_bytes(), size, 100 + i as u32);
    directory.ent[i].users.store(users, Ordering::Relaxed);
}

#[test]
fn the_directory_finds_claims_and_gives_back_tables() {
    let words = vec![0u64; size_of::<DsmDir>() / 8];
    // SAFETY: the memory is zeroed, aligned to 8 bytes and as large as a directory, whose fields are all atomic.
    let directory = unsafe { &*words.as_ptr().cast::<DsmDir>() };
    assert!(directory.is_unfinished() && !directory.is_ready());
    directory.init();
    assert!(directory.is_ready() && !directory.is_unfinished());
    let place =
        |entry: Option<&DsmDirEnt>| entry.map(|entry| directory.ent.iter().position(|e| core::ptr::eq(e, entry)));
    assert_eq!(place(directory.claim(DSM_DIR_ENTRIES)), Some(Some(0)));

    table(directory, 0, ("leaf_cache", "buildA"), 4096, 1);
    table(directory, 1, ("old_tbl", "buildOLD"), 512, 0);
    table(directory, 2, ("leaf_cache", "buildA"), 2048, 0);
    for (name, build, size, found) in [
        (&b"leaf_cache"[..], &b"buildA"[..], 4096, Some(Some(0))),
        (b"leaf_cache", b"buildA", 0, Some(Some(0))),
        (b"leaf_cache", b"buildA", 2048, Some(Some(2))),
        (b"leaf_cache", b"buildA", 8192, None),
        (b"leaf_cache", b"buildB", 4096, None),
        (b"leaf", b"buildA", 4096, None),
    ] {
        assert_eq!(place(directory.find(name, build, size, 16)), found);
    }
    let stale = |i: usize, name: &[u8]| directory.ent[i].is_stale(name, b"buildA", 4096);
    assert!(!stale(0, b"leaf_cache") && stale(1, b"leaf_cache") && stale(2, b"leaf_cache") && !stale(2, b"other"));
    assert_eq!(place(directory.claim(2)), Some(Some(1)));
    assert_eq!(place(directory.claim(1)), None);

    table(directory, 3, ("warm_dsa", "buildWARM"), 1, DSM_DIR_WARM_DSA);
    table(directory, 4, ("warm_ledger", "buildWARM"), 1, DSM_DIR_WARM_LEDGER);
    let warm = || directory.idle_warm_build(b"buildWARM").into_iter().map(DsmDirEnt::segment).collect::<Vec<_>>();
    assert_eq!(warm(), [Some(103), Some(104)]);
    directory.ent[3].users.fetch_add(1, Ordering::Relaxed);
    assert!(warm().is_empty());

    directory.ent[4].free();
    assert!(directory.ent[4].segment().is_none() && directory.ent[4].name.is(b"warm_ledger"));
}

#[test]
fn a_shared_name_keeps_what_fits_and_ends_at_the_nul() {
    let name = mapped_bytes().name;
    name.set(&[b'x'; DSM_NAME_LEN + 5]);
    assert_eq!(name.text().count(), DSM_NAME_LEN - 1);
    name.set(b"short");
    assert!(name.is(b"short") && !name.is(b"shor") && !name.is(b"shorter"));
    name.set(b"");
    assert!(name.is(b""));
}

fn mapped_bytes() -> DsmDynBytes {
    // SAFETY: a record of atomic integers, for which all zero is valid.
    unsafe { core::mem::zeroed() }
}

#[test]
fn a_test_setting_names_the_tables_that_fail() {
    for (setting, table, is_worker, fails) in [
        ("", "foo", false, false),
        ("foo, bar", "my_bar_tbl", false, true),
        ("bgworker:sched", "sched_1", false, false),
        ("bgworker:sched", "sched_1", true, true),
        ("\"Upper\", other", "has_Upper", false, true),
        ("\"unclosed", "unclosed", false, false),
    ] {
        assert_eq!(test_dsm_fail_matches(setting, table, is_worker), fails, "{setting}");
    }
}

#[test]
fn mapped_bytes_are_found_by_the_start_of_the_name() {
    let table: [DsmDynBytes; DSM_DYN_MAX] = core::array::from_fn(|_| mapped_bytes());
    table[0].name.set(b"sift_cache_dsa");
    table[0].bytes.store(123_456, Ordering::Relaxed);
    assert_eq!(dyn_bytes_lookup(&table, b"sift_cache_dsa_v2"), 123_456);
    assert_eq!(dyn_bytes_lookup(&table, b"other"), 0);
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
