//! Integration tests for live C-ABI FFI exports (`sift-shm`, `sift-quarantine`, `sift-maint`).

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_base::abi::sift_types::CAdmitLedger;
use sift_pg_base::guard::opt_slice;
use std::ffi::CString;

use sift_pg_runtime::runtime::maint::pick::{CAdmission, CDeferDbs};
use sift_pg_runtime::runtime::maint::policy::CStandbyHorizon;
use sift_pg_runtime::runtime::maint::sched::{
    CMaintCleanStamp, CMaintDbDir, CMaintDbState, CMaintLive, CMaintPartKey, CMaintRelHold, CMaintSlot, CMaintTailSlot,
    CMaintWorkerSlot, CTailCursor,
};
use sift_pg_runtime::runtime::pacer::{CPaceDecision, CPaceLoad};
use sift_pg_runtime::runtime::qset::{
    sift_rs_qset_hash_add, sift_rs_qset_hash_rebuild, sift_rs_qset_hash_remove, sift_rs_qset_inline_find,
    sift_rs_qset_mirror_count, sift_rs_qset_mirror_gen, sift_rs_qset_mirror_has, sift_rs_qset_mirror_replace,
};
use sift_pg_runtime::runtime::quarantine::{
    CQuarEntry, CQuarKey, CQuarShmView, sift_rs_quar_ask_due, sift_rs_quar_cache_gen, sift_rs_quar_cache_has,
    sift_rs_quar_cache_refresh, sift_rs_quar_find, sift_rs_quar_guard_decision, sift_rs_quar_mark_persisted,
    sift_rs_quar_mark_unflaggable, sift_rs_quar_needs_mark, sift_rs_quar_publish, sift_rs_quar_reap,
    sift_rs_quar_record_local, sift_rs_quar_spill_has, sift_rs_quar_warn_due,
};
use sift_pg_runtime::runtime::shm_budget::{
    sift_rs_admit_give, sift_rs_admit_limit_bytes, sift_rs_admit_lower, sift_rs_admit_pressure, sift_rs_admit_take,
};
use sift_pg_runtime::runtime::shm_par::{
    CAtomicBound, CParTopK, CRadixLine, CRadixMark, CRadixOut, CShmArena, CShmErr, CShmErrLatch, sift_bound_f32,
    sift_bound_i64, sift_bound_init, sift_bound_key_f32, sift_bound_key_i64, sift_bound_load, sift_bound_raise,
    sift_err_fill, sift_errlatch_get, sift_errlatch_init, sift_errlatch_peek, sift_errlatch_post, sift_par_topk_init,
    sift_par_topk_merge, sift_par_topk_offer, sift_radix_init, sift_radix_mark, sift_radix_publish,
    sift_radix_reserve_flush, sift_radix_rewind, sift_radix_scan, sift_radix_simd_init,
};
use sift_quarantine::types::{QUAR_ASK_RETRY_US, QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_LOCAL, QUAR_SPILL};
use sift_shm::RelFileLocator;
use sift_shm::morsel::{LocalMorselQueue, MorselHead, atomic_raise_u64};

#[test]
fn abi_struct_sizes_and_offsets_match_c_headers() {
    assert_eq!(
        (size_of::<CQuarEntry>(), offset_of!(CQuarEntry, reason), offset_of!(CQuarEntry, refused_scans)),
        (264, 44, 256)
    );
    assert_eq!(
        (size_of::<MorselHead>(), offset_of!(MorselHead, topn_theta), MorselHead::size_for(0)),
        (4360, 4352, 4364)
    );
    assert_eq!(
        (
            size_of::<CMaintSlot>(),
            offset_of!(CMaintSlot, backed_off),
            size_of::<CMaintWorkerSlot>(),
            size_of::<CMaintDbDir>()
        ),
        (128, 127, 24, 32)
    );
    assert_eq!(
        (size_of::<CMaintDbState>(), size_of::<CMaintRelHold>(), size_of::<CMaintLive>(), size_of::<CDeferDbs>()),
        (24, 24, 48, 352)
    );
    assert_eq!(
        (size_of::<CAdmission>(), size_of::<CMaintPartKey>(), size_of::<CTailCursor>(), size_of::<CMaintTailSlot>()),
        (4112, 40, 48, 56)
    );
    assert_eq!(
        (
            size_of::<CMaintCleanStamp>(),
            size_of::<CStandbyHorizon>(),
            size_of::<CPaceLoad>(),
            size_of::<CPaceDecision>()
        ),
        (80, 136, 32, 8)
    );
}

unsafe extern "C" fn i64_desc_better(a: *const c_void, b: *const c_void, _ctx: *const c_void) -> bool {
    // SAFETY: test passes valid `*const i64` pointers.
    unsafe { *a.cast::<i64>() > *b.cast::<i64>() }
}

unsafe extern "C" fn collect_radix_bytes(arg: *mut c_void, data: *const u8, len: u32) -> bool {
    // SAFETY: `arg` points to a test `Vec<u8>` and `data` holds `len` readable bytes.
    unsafe {
        let out = &mut *arg.cast::<Vec<u8>>();
        out.extend_from_slice(core::slice::from_raw_parts(data, len as usize));
    }
    true
}

#[test]
fn shm_par_errlatch_topk_radix_morsel_and_budget() {
    // 1. ErrLatch + err_fill
    let mut latch = CShmErrLatch {
        state: AtomicU32::new(99),
        first: CShmErr { code: 0, arg0: 0, arg1: 0, hint: ptr::null(), msg: [0; 96] },
    };
    let mut err1 = latch.first;
    let mut err2 = latch.first;
    let mut got = latch.first;
    let Ok(msg) = CString::new("corrupt page") else {
        panic!("cstring");
    };
    // SAFETY: valid stack structs and C string.
    unsafe {
        sift_errlatch_init(&mut latch);
        assert!(!sift_errlatch_peek(&latch));
        sift_err_fill(&mut err1, 1, 7, 9, msg.as_ptr());
        sift_err_fill(&mut err2, 2, 1, 2, msg.as_ptr());
        assert!(sift_errlatch_post(&mut latch, &err1));
        assert!(!sift_errlatch_post(&mut latch, &err2));
        assert!(sift_errlatch_peek(&latch));
        assert!(sift_errlatch_get(&latch, &mut got));
        assert_eq!(got.code, 1);
        assert_eq!(got.arg0, 7);
        assert_eq!(got.arg1, 9);
    }

    // 2. AtomicBound + key codecs
    let bound = CAtomicBound { key: AtomicU64::new(0) };
    // SAFETY: valid stack `CAtomicBound`.
    unsafe {
        sift_bound_init(&bound as *const _ as *mut _, 10);
        assert_eq!(sift_bound_load(&bound), 10);
        sift_bound_raise(&bound as *const _ as *mut _, 5);
        assert_eq!(sift_bound_load(&bound), 10);
        sift_bound_raise(&bound as *const _ as *mut _, 42);
        assert_eq!(sift_bound_load(&bound), 42);
    }
    assert_eq!(sift_bound_i64(sift_bound_key_i64(-12345, true), true), -12345);
    assert_eq!(sift_bound_i64(sift_bound_key_i64(999, false), false), 999);
    assert!(sift_bound_key_f32(-1.5) < sift_bound_key_f32(2.25));
    assert_eq!(sift_bound_f32(sift_bound_key_f32(-3.5)), -3.5);

    // 3. Top-K heap + merge
    #[repr(C, align(64))]
    struct Slab([u8; 65536]);
    let mut slab = Slab([0u8; 65536]);
    let mut arena = CShmArena { base: slab.0.as_mut_ptr(), cap: slab.0.len(), used: 0, high_water: 0 };
    let mut tk1 = CParTopK {
        slot: ptr::null_mut(),
        elem_size: 0,
        k: 0,
        n: 0,
        str_arena: arena,
        better: None,
        store: None,
        ctx: ptr::null(),
    };
    let mut tk2 = tk1;
    // SAFETY: valid aligned arena and stack TopK handles.
    unsafe {
        assert!(sift_par_topk_init(
            &mut tk1,
            &mut arena,
            3,
            size_of::<i64>(),
            0,
            Some(i64_desc_better),
            None,
            ptr::null()
        ));
        assert!(sift_par_topk_init(
            &mut tk2,
            &mut arena,
            3,
            size_of::<i64>(),
            0,
            Some(i64_desc_better),
            None,
            ptr::null()
        ));
        for v in [10i64, 50, 20, 80, 30] {
            assert!(sift_par_topk_offer(&mut tk1, (&v as *const i64).cast()));
        }
        for v in [15i64, 95, 45, 70] {
            assert!(sift_par_topk_offer(&mut tk2, (&v as *const i64).cast()));
        }
        let heaps = [&mut tk1 as *mut CParTopK, &mut tk2 as *mut CParTopK];
        let mut sorted: *const *const c_void = ptr::null();
        let mut n = 0u32;
        assert!(sift_par_topk_merge(heaps.as_ptr(), 2, &mut arena, &mut sorted, &mut n));
        assert_eq!(n, 3);
        let top: Vec<i64> = (0..3).map(|i| *(*sorted.add(i)).cast::<i64>()).collect();
        assert_eq!(top, vec![95, 80, 70]);
    }

    // 4. Radix output + mark/rewind
    let mut r_slab = Slab([0u8; 65536]);
    let mut r_arena = CShmArena { base: r_slab.0.as_mut_ptr(), cap: r_slab.0.len(), used: 0, high_water: 0 };
    let mut rout = CRadixOut {
        arena: ptr::null_mut(),
        block_max: 0,
        st: [sift_pg_runtime::runtime::shm_par::CRadixStream { head: ptr::null_mut(), tail: ptr::null_mut(), nrec: 0 };
            64],
        fill: [0; 64],
        line: [CRadixLine([0; 64]); 64],
    };
    let mut rmark = CRadixMark {
        arena: 0,
        tail: [ptr::null_mut(); 64],
        used: [0; 64],
        nrec: [0; 64],
        fill: [0; 64],
        line: [[0; 64]; 64],
    };
    sift_radix_simd_init();
    // SAFETY: valid aligned radix structs and arena.
    unsafe {
        sift_radix_init(&mut rout, &mut r_arena);
        let p0 = sift_radix_reserve_flush(&mut rout, 3, 64);
        assert!(!p0.is_null());
        ptr::write_bytes(p0.cast::<u8>(), 0xAA, 64);
        sift_radix_mark(&rout, &mut rmark);
        let p1 = sift_radix_reserve_flush(&mut rout, 3, 80);
        assert!(!p1.is_null());
        ptr::write_bytes(p1.cast::<u8>(), 0xBB, 80);
        sift_radix_rewind(&mut rout, &rmark);
        sift_radix_publish();
        let mut collected = Vec::<u8>::new();
        assert!(sift_radix_scan(&rout, 3, Some(collect_radix_bytes), (&mut collected as *mut Vec<u8>).cast()));
        assert_eq!(collected.len(), 64);
        assert!(collected.iter().all(|&b| b == 0xAA));
    }

    // 5. MorselQueue init/claim/drain/theta
    let local = LocalMorselQueue::<62>::default();
    let queue = local.queue();
    assert!(queue.init(&[10, 6, 4], Some(&[100, 60, 40]), 4));
    atomic_raise_u64(queue.topn_theta(), 77);
    assert_eq!(queue.topn_theta().load(Ordering::Relaxed), 77);
    let claimed: u32 = (0..4).filter_map(|p| queue.claim(p)).map(|m| m.n).sum();
    assert_eq!(claimed + queue.drain(), 20);

    // 6. SHM admission ledger
    assert_eq!(sift_rs_admit_limit_bytes(1024), 1024 * 1024);
    assert_eq!(sift_rs_admit_pressure(1000, 700, 50), 0);
    assert_eq!(sift_rs_admit_pressure(1000, 700, 100), 1);
    assert_eq!(sift_rs_admit_pressure(1000, 700, 301), 2);
    let ledger = CAdmitLedger { committed: 0.into(), admit_spills: 0.into(), admit_denials: 0.into() };
    let counts = || [&ledger.committed, &ledger.admit_spills, &ledger.admit_denials].map(|n| n.load(Ordering::Relaxed));
    assert!(sift_rs_admit_take(&ledger, 850, 1000, true));
    assert!(!sift_rs_admit_take(&ledger, 200, 1000, true));
    assert!(!sift_rs_admit_take(&ledger, 200, 1000, false));
    assert_eq!(counts(), [850, 1, 1]);
    assert_eq!(sift_rs_admit_lower(&ledger.committed, 50), 50);
    sift_rs_admit_give(&ledger, 9999);
    assert_eq!(counts(), [0, 1, 1]);
}

#[test]
fn quarantine_registry_spill_fsm_and_qset_cutover() {
    let mut index = vec![0u16; QUAR_HASH_SLOTS];
    let mut nused = 0u16;
    let mut active_count = 0u32;
    let mut overflowed = 0u32;
    let mut generation = 1u64;
    let mut nspill = 0u32;
    let mut spill = [CQuarKey::default(); QUAR_SPILL];
    let mut entries = vec![CQuarEntry::default(); QUAR_ENTRIES];
    let mut local = [CQuarEntry::default(); QUAR_LOCAL];

    let view = CQuarShmView {
        index: index.as_mut_ptr(),
        nused: &mut nused,
        active_count: &mut active_count,
        overflowed: &mut overflowed,
        generation: &mut generation,
        nspill: &mut nspill,
        spill: spill.as_mut_ptr(),
        entry: entries.as_mut_ptr(),
        max_entries: 2,
    };

    let k1 = CQuarKey { db: 5, spc: 1663, rel: 1001 };
    let k2 = CQuarKey { db: 5, spc: 1663, rel: 1002 };
    let k3 = CQuarKey { db: 5, spc: 1663, rel: 1003 };

    // SAFETY: all slices and pointers are owned by this test and live for its duration.
    unsafe {
        let mut r1 =
            CQuarEntry { used: true, file: k1, indexoid: 101, detected_at: 10, detections: 1, ..CQuarEntry::default() };
        let mut r2 =
            CQuarEntry { used: true, file: k2, indexoid: 102, detected_at: 20, detections: 1, ..CQuarEntry::default() };
        let mut r3 =
            CQuarEntry { used: true, file: k3, indexoid: 103, detected_at: 30, detections: 1, ..CQuarEntry::default() };

        // Standby transient read does not confirm!
        let mut r_standby = r1;
        sift_rs_quar_record_local(local.as_mut_ptr(), &mut r_standby, true);
        assert!(!local[0].confirmed);

        // Primary confirms and publishes both k1 & k2; k3 overflows to spill because neither k1 nor k2 is persisted!
        sift_rs_quar_record_local(local.as_mut_ptr(), &mut r1, false);
        sift_rs_quar_record_local(local.as_mut_ptr(), &mut r2, false);
        sift_rs_quar_record_local(local.as_mut_ptr(), &mut r3, false);
        assert!(sift_rs_quar_publish(&view, local.as_mut_ptr(), false));
        assert_eq!(active_count, 2);
        assert_eq!(overflowed, 1);
        assert!(sift_rs_quar_spill_has(&view, &k3));
        assert!(sift_rs_quar_find(&view, &k1) >= 0);

        // Ask-due retry FSM (10s window) & needs_mark
        assert!(sift_rs_quar_needs_mark(&view, &k1));
        assert!(sift_rs_quar_ask_due(&view, &k1, 1_000_000));
        assert!(!sift_rs_quar_ask_due(&view, &k1, 1_000_000 + QUAR_ASK_RETRY_US - 1));
        assert!(sift_rs_quar_ask_due(&view, &k1, 1_000_000 + QUAR_ASK_RETRY_US));

        // Confirmed backend cache refresh & lookup
        sift_rs_quar_cache_refresh(&view);
        assert_eq!(sift_rs_quar_cache_gen(), generation);
        assert!(sift_rs_quar_cache_has(&k1));
        assert!(sift_rs_quar_cache_has(&k3));

        // Mark k1 persisted and k2 unflaggable -> k1 becomes evictable, so k3 promotes out of spill!
        sift_rs_quar_mark_persisted(&view, &k1, 101, 50, false, 0, ptr::null());
        sift_rs_quar_mark_unflaggable(&view, &k2);
        assert!(!sift_rs_quar_needs_mark(&view, &k1));
        assert!(!sift_rs_quar_needs_mark(&view, &k2));
        assert!(!sift_rs_quar_publish(&view, local.as_mut_ptr(), false));
        assert!(!sift_rs_quar_spill_has(&view, &k3));
        assert!(sift_rs_quar_find(&view, &k3) >= 0);

        // Reap k2
        let gone = [CQuarEntry { file: k2, indexoid: 102, ..CQuarEntry::default() }];
        sift_rs_quar_reap(&view, local.as_mut_ptr(), opt_slice(gone.as_ptr(), 1), 1);
        assert_eq!(sift_rs_quar_find(&view, &k2), -1);
    }

    assert_eq!(sift_rs_quar_guard_decision(false, false, 0), 0);
    assert_eq!(sift_rs_quar_guard_decision(true, false, 0), 1);
    assert_eq!(sift_rs_quar_guard_decision(false, true, 2), 2);
    assert!(sift_rs_quar_warn_due(777, 100_000_000));
    assert!(!sift_rs_quar_warn_due(777, 100_000_000 + 30_000_000));
    assert!(sift_rs_quar_warn_due(777, 100_000_000 + 61_000_000));

    // Format-2 QuarSet hash table + mirror
    let mut rel = [RelFileLocator::default(); 8];
    let mut at = [0u32; 16];
    let mut n = 0u32;
    let l1 = RelFileLocator::new(1663, 5, 42);
    let l2 = RelFileLocator::new(1663, 5, 43);
    // SAFETY: valid test slices.
    unsafe {
        sift_rs_qset_hash_rebuild(opt_slice(rel.as_ptr(), 0), 0, at.as_mut_ptr(), 16);
        assert!(sift_rs_qset_hash_add(rel.as_mut_ptr(), at.as_mut_ptr(), &mut n, 16, &l1));
        assert!(!sift_rs_qset_hash_add(rel.as_mut_ptr(), at.as_mut_ptr(), &mut n, 16, &l1));
        assert!(sift_rs_qset_hash_add(rel.as_mut_ptr(), at.as_mut_ptr(), &mut n, 16, &l2));
        assert_eq!(sift_rs_qset_inline_find(opt_slice(rel.as_ptr(), n as usize), n, &l2), 1);
        sift_rs_qset_mirror_replace(9, opt_slice(rel.as_ptr(), n as usize));
        assert_eq!(sift_rs_qset_mirror_gen(), 9);
        assert_eq!(sift_rs_qset_mirror_count(), 2);
        assert!(sift_rs_qset_mirror_has(&l1));
        assert!(sift_rs_qset_hash_remove(rel.as_mut_ptr(), at.as_mut_ptr(), &mut n, 16, &l1));
        assert_eq!(n, 1);
    }
}
