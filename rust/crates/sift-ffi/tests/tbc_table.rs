use core::ffi::CStr;
use core::sync::atomic::AtomicU64;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

use sift_pg_core::sys::shm::bm25_cache::sift_rs_hitspill_decode;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_hitspill_encode;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_bytes;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_drop_file;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_evict_one;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_has;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_insert_pin;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_oldest;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_ready;
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_unpin;
use sift_pg_core::sys::shm::bm25_cache::{
    SiftRsSegcacheLookupPinArgs, sift_rs_segcache_lookup_pin,
};
use sift_pg_core::sys::shm::bm25_eval_par::{
    CEstimate, SiftRsEvalLeafProbArgs, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob,
    sift_rs_par_estimate, sift_rs_par_morsel_size, sift_rs_par_next_range, sift_rs_par_next_task,
    sift_rs_par_next_units, sift_rs_par_units_claimed,
};
use sift_pg_core::sys::shm::bm25_runs::{
    CRunSample, CSegReadPlan, CTermCut, runs_choose_cuts, sift_rs_merge_term_bytes,
    sift_rs_run_file_fmt, sift_rs_seg_postings, sift_rs_seg_read_plan_add,
    sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_add;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_cur;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_pending_len;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_remove;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_swap_cur;
use sift_pg_core::sys::shm::tbl_vac_runs::{CVacKey, sift_rs_vac_key_cmp};
use sift_pg_runtime::shm::lease::sift_lease_slot_count;
use sift_pg_runtime::shm::maint::db::sift_maint_mode;
use sift_pg_runtime::shm::maint::jobs::sift_maint_aged_score;
use sift_pg_runtime::shm::maint::jobs::sift_maint_job_name;
use sift_pg_runtime::shm::maint::jobs::sift_maint_kind_of_name;
use sift_pg_runtime::shm::maint::jobs::sift_maint_kind_tier;
use sift_pg_runtime::shm::maint::jobs::sift_maint_phase_name;
use sift_pg_runtime::shm::maint::jobs::sift_maint_score;
use sift_pg_runtime::shm::maint::snapshot::sift_maint_outcome_name;
use sift_pg_runtime::shm::maint::snapshot::sift_maint_skip_name;
use sift_pg_runtime::shm::maint::types::SIFT_MAINT_MODE_DYNAMIC;
use sift_pg_runtime::shm::maint::types::SIFT_MAINT_MODE_LAUNCHER;
use sift_pg_runtime::shm::maint::types::SIFT_MAINT_MODE_LOCAL;
use sift_pg_runtime::shm::maint::types::SIFT_MAINT_MODE_OFF;
use sift_pg_runtime::shm::maint::types::SIFT_MK_COMPACT_PART;
use sift_pg_runtime::shm::maint::types::SIFT_MK_N;
use sift_pg_runtime::shm::maint::types::SIFT_MK_QUARANTINE_MARK;
use sift_pg_runtime::shm::maint::types::SIFT_MK_SLAB_FLUSH;
use sift_pg_runtime::shm::maint::types::SIFT_MK_TAIL_SHRINK;
use sift_pg_runtime::shm::maint::types::SIFT_TIER_P0;
use sift_pg_runtime::shm::maint::types::SIFT_TIER_P1;
use sift_pg_runtime::shm::maint::types::SIFT_TIER_P2;
use sift_pg_runtime::shm::maint::types::SIFT_TIER_P3;
use sift_pg_runtime::shm::tbl_vm_lease::sift_rs_vm_fractions;
use sift_shm::RelFileLocator;

#[test]
fn maint_jobs_names_tiers_and_aging() {
    assert_eq!(sift_maint_kind_tier(SIFT_MK_QUARANTINE_MARK), SIFT_TIER_P0);
    assert_eq!(sift_maint_kind_tier(SIFT_MK_SLAB_FLUSH), SIFT_TIER_P0);
    assert_eq!(sift_maint_kind_tier(SIFT_MK_COMPACT_PART), SIFT_TIER_P1);
    assert_eq!(sift_maint_kind_tier(SIFT_MK_TAIL_SHRINK), SIFT_TIER_P3);

    // SAFETY: `sift_maint_job_name` returns static NUL-terminated C string.
    let name = unsafe { CStr::from_ptr(sift_maint_job_name(SIFT_MK_COMPACT_PART, SIFT_TIER_P1)) };
    assert_eq!(name.to_str().ok(), Some("compact_l1"));
    // SAFETY: valid C string literals.
    unsafe {
        assert_eq!(
            sift_maint_kind_of_name(c"compact_l1".as_ptr()),
            SIFT_MK_COMPACT_PART
        );
        assert_eq!(
            sift_maint_kind_of_name(c"does_not_exist".as_ptr()),
            SIFT_MK_N
        );
    }

    // SAFETY: static C strings.
    unsafe {
        assert_eq!(
            CStr::from_ptr(sift_maint_phase_name(0)).to_str().ok(),
            Some("queued")
        );
        assert_eq!(
            CStr::from_ptr(sift_maint_skip_name(0)).to_str().ok(),
            Some("none")
        );
        assert_eq!(
            CStr::from_ptr(sift_maint_outcome_name(0)).to_str().ok(),
            Some("done")
        );
    }

    assert_eq!(sift_maint_score(SIFT_TIER_P0, 0), 10000);
    assert_eq!(sift_maint_score(SIFT_TIER_P0, 99999), 29999);
    assert_eq!(sift_maint_score(SIFT_TIER_P2, 100), 300);
    // P0 never ages; P2 ages by 1000 per minute capped at 9999.
    assert_eq!(
        sift_maint_aged_score(10000, SIFT_TIER_P0, 0, 120_000_000),
        10000
    );
    assert_eq!(
        sift_maint_aged_score(200, SIFT_TIER_P2, 0, 120_000_000),
        2200
    );
    assert_eq!(
        sift_maint_aged_score(200, SIFT_TIER_P2, 0, 60_000_000_000),
        9999
    );

    assert_eq!(sift_maint_mode(false, true, true, 4), SIFT_MAINT_MODE_OFF);
    assert_eq!(
        sift_maint_mode(true, false, false, 4),
        SIFT_MAINT_MODE_LOCAL
    );
    assert_eq!(
        sift_maint_mode(true, false, true, 4),
        SIFT_MAINT_MODE_DYNAMIC
    );
    assert_eq!(
        sift_maint_mode(true, true, true, 4),
        SIFT_MAINT_MODE_LAUNCHER
    );
}

#[test]
fn shm_lease_slot_scaling() {
    assert_eq!(sift_lease_slot_count(100), 4096);
    assert_eq!(sift_lease_slot_count(256), 4096);
    assert_eq!(sift_lease_slot_count(512), 8192);
    assert_eq!(sift_lease_slot_count(4096), 32768);
}

#[test]
fn bm25_runs_cuts_plan_and_shrink() {
    let t0 = b"apple";
    let t1 = b"banana";
    let t2 = b"cherry";
    let t3 = b"date";
    let mut samples = [
        CRunSample {
            off: 0,
            vol: 1000,
            len: t3.len() as i32,
            term: t3.as_ptr(),
        },
        CRunSample {
            off: 0,
            vol: 1000,
            len: t0.len() as i32,
            term: t0.as_ptr(),
        },
        CRunSample {
            off: 0,
            vol: 1000,
            len: t2.len() as i32,
            term: t2.as_ptr(),
        },
        CRunSample {
            off: 0,
            vol: 1000,
            len: t1.len() as i32,
            term: t1.as_ptr(),
        },
    ];
    let mut cuts = [CTermCut {
        len: 0,
        term: [0; 255],
    }; 4];
    // SAFETY: arrays have exact lengths passed.
    let ncuts = unsafe {
        runs_choose_cuts(
            opt_slice_mut(samples.as_mut_ptr(), 4),
            4,
            500,
            3,
            cuts.as_mut_ptr(),
        )
    };
    assert_eq!(ncuts, 2);
    assert_eq!(&cuts[0].term[..cuts[0].len as usize], b"cherry");
    assert_eq!(&cuts[1].term[..cuts[1].len as usize], b"date");

    let mut plan = CSegReadPlan {
        edges: [0; 512],
        nedges: 0,
        depth: 0,
        inputs: 0,
    };
    // SAFETY: `plan` is valid.
    {
        sift_rs_seg_read_plan_add(&mut plan, 0, 10, 1024);
        sift_rs_seg_read_plan_add(&mut plan, 5, 15, 1024);
        sift_rs_seg_read_plan_add(&mut plan, 20, 30, 1024);
        assert_eq!(plan.depth, 2);
        assert!(sift_rs_seg_read_plan_fits(&plan, 1_048_576, 4096, 8192));
    }

    let docs = [10u64, 20, 30, 40];
    // SAFETY: `docs` has 4 elements.
    let work = unsafe { sift_rs_shrink_work_docs(opt_slice(docs.as_ptr(), 4), 4, 2, 2) };
    assert_eq!(work, 30 + 60);
    assert_eq!(sift_rs_seg_postings(1000, 0), 100);
    assert_eq!(sift_rs_merge_term_bytes(8192, 0), 1024);

    let mut fname = [0i8; 32];
    // SAFETY: 32-byte writable buffer.
    unsafe {
        sift_rs_run_file_fmt(3, 7, fname.as_mut_ptr(), fname.len());
        assert_eq!(
            CStr::from_ptr(fname.as_ptr()).to_str().ok(),
            Some("sift-run-3-7")
        );
    }
}

#[test]
fn bm25_eval_par_and_pg_caches() {
    assert_eq!(sift_rs_par_morsel_size(100, 4), 6);
    assert_eq!(sift_rs_par_estimate(128, 32, 3), 256);
    let next = AtomicU64::new(0);
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: valid pointers.
    unsafe {
        assert!(sift_rs_par_next_range(&next, 4, 10, &mut lo, &mut hi));
        assert_eq!((lo, hi), (0, 4));
        assert!(sift_rs_par_next_range(&next, 4, 10, &mut lo, &mut hi));
        assert_eq!((lo, hi), (4, 8));
        assert!(sift_rs_par_next_range(&next, 4, 10, &mut lo, &mut hi));
        assert_eq!((lo, hi), (8, 10));
        assert!(!sift_rs_par_next_range(&next, 4, 10, &mut lo, &mut hi));
    }
    let next_u = AtomicU64::new(0);
    let mut ulo = 0i64;
    let mut uhi = 0i64;
    let mut task = 0i64;
    // SAFETY: valid pointers.
    unsafe {
        assert!(sift_rs_par_next_units(&next_u, 2, 10, &mut ulo, &mut uhi));
        assert_eq!(sift_rs_par_units_claimed(&next_u, 2, 10), uhi);
        let next_t = AtomicU64::new(0);
        assert!(sift_rs_par_next_task(&next_t, 1, &mut task));
        assert_eq!(task, 0);
        assert!(!sift_rs_par_next_task(&next_t, 1, &mut task));
    }

    let mut est = CEstimate::default();
    let nterms = [2i32];
    let ldfs = [10u32, 20u32];
    // SAFETY: valid slices.
    let p = unsafe {
        sift_rs_eval_leaf_prob(SiftRsEvalLeafProbArgs {
            ndocs: 100.0,
            seg_nterms: opt_slice(nterms.as_ptr(), 1),
            _nsegs: 1,
            ldfs: ldfs.as_ptr(),
            tail_none: 1.0,
            tail_postings: 0.0,
            tail_terms: 0.0,
            est: &mut est,
        })
    };
    assert!((p - (1.0 - 0.9 * 0.8)).abs() < 1e-9);
    assert_eq!(est.postings, 30.0);

    let sf = [10u64, 30];
    let wf = [10u64, 10];
    let mut avgs = [0.0f32; 2];
    // SAFETY: valid slices of length 2.
    assert!(unsafe {
        sift_rs_eval_field_avgs(2, 2, 2, sf.as_ptr(), wf.as_ptr(), avgs.as_mut_ptr())
    });
    assert!((avgs[0] - 5.0).abs() < 1e-6);
    assert!((avgs[1] - 10.0).abs() < 1e-6);

    // HitSpill big-endian round-trip and descending score order.
    let mut b1 = [0u8; 20];
    let mut b2 = [0u8; 20];
    // SAFETY: 20-byte buffers.
    unsafe {
        sift_rs_hitspill_encode(10, 20, 3.25, b1.as_mut_ptr());
        sift_rs_hitspill_encode(10, 20, 1.50, b2.as_mut_ptr());
        assert!(b1 < b2);
        let (mut k, mut r, mut s) = (0u64, 0u64, 0.0f32);
        sift_rs_hitspill_decode(b1.as_ptr(), &mut k, &mut r, &mut s);
        assert_eq!((k, r, s), (10, 20, 3.25));
    }

    // SegCache insert/pin/unpin/evict/drop_file lifecycle.
    let loc = RelFileLocator {
        spc_oid: 1663,
        db_oid: 5,
        rel_number: 99999,
    };
    let mut dummy = 42u64;
    let obj_ptr = (&mut dummy as *mut u64).cast();
    // SAFETY: `loc` is valid and `obj_ptr` is not freed by our dummy callback.
    unsafe {
        let h = sift_rs_segcache_insert_pin(&loc, 7, 1, 128, 1, obj_ptr, 100);
        assert!(h > 0);
        assert_eq!(sift_rs_segcache_bytes(), 128);
        assert!(!sift_rs_segcache_has(&loc, 7, 1, 128, 1));
        sift_rs_segcache_ready(h);
        assert!(sift_rs_segcache_has(&loc, 7, 1, 128, 1));
        let mut out_o = core::ptr::null_mut();
        let mut out_r = false;
        assert_eq!(
            sift_rs_segcache_lookup_pin(SiftRsSegcacheLookupPinArgs {
                loc: &loc,
                generation: 7,
                id: 1,
                size: 128,
                kind: 1,
                tick: 101,
                out_obj: &mut out_o,
                out_ready: &mut out_r
            }),
            h
        );
        assert!(out_r);
        assert_eq!(out_o, obj_ptr);
        assert!(sift_rs_segcache_unpin(h, 102).is_null());
        assert!(sift_rs_segcache_unpin(h, 103).is_null());
        assert_eq!(sift_rs_segcache_oldest(), 103);
        assert_eq!(sift_rs_segcache_evict_one(), obj_ptr);
        assert_eq!(sift_rs_segcache_bytes(), 0);
        unsafe fn nop_free(_: *mut core::ffi::c_void) {}
        sift_rs_segcache_drop_file(&loc, nop_free);
    }
}

#[test]
fn table_f2_vac_runs_vm_fractions_and_col_ioss() {
    let k1 = CVacKey {
        xid: 10,
        generation: 1,
        part_xid: 10,
        part_gen: 1,
        lo: [1; 40],
    };
    let k2 = CVacKey {
        xid: 10,
        generation: 1,
        part_xid: 10,
        part_gen: 2,
        lo: [2; 40],
    };
    // SAFETY: valid `CVacKey` pointers.
    unsafe {
        assert_eq!(sift_rs_vac_key_cmp(false, &k1, &k2), -1);
        assert_eq!(sift_rs_vac_key_cmp(true, &k1, &k2), -1);
    }

    let (mut av, mut af, mut frac) = (0u32, 0u32, 0.0f64);
    // SAFETY: valid output pointers.
    unsafe {
        sift_rs_vm_fractions(100, 200, 100, 50, &mut av, &mut af, &mut frac);
    }
    assert_eq!(av, 50);
    assert_eq!(af, 25);
    assert!((frac - 0.5).abs() < 1e-9);

    let mut dummy = 1u8;
    let p = (&mut dummy as *mut u8).cast();
    sift_rs_ioss_add(p);
    assert_eq!(sift_rs_ioss_pending_len(), 1);
    assert!(sift_rs_ioss_swap_cur(p).is_null());
    assert_eq!(sift_rs_ioss_cur(), p);
    assert_eq!(sift_rs_ioss_swap_cur(core::ptr::null_mut()), p);
    sift_rs_ioss_remove(p);
    assert_eq!(sift_rs_ioss_pending_len(), 0);
}
