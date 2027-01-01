#![cfg(feature = "host-pg")]

use core::ffi::CStr;
use sift_pg_base::guard::opt_slice;

use sift_pg_core::sys::shm::bm25_eval_par::{CEstimate, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob};
use sift_pg_core::sys::shm::bm25_runs::{
    CSegReadPlan, RunSample, runs_choose_cuts, sift_rs_merge_term_bytes, sift_rs_run_file_fmt, sift_rs_seg_postings,
    sift_rs_seg_read_plan_add, sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_add;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_cur;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_pending_len;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_remove;
use sift_pg_core::sys::shm::col_track::sift_rs_ioss_swap_cur;
use sift_pg_runtime::shm::lease::sift_lease_slot_count;
use sift_pg_runtime::shm::tbl_vm_lease::sift_rs_vm_fractions;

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
        RunSample { off: 0, vol: 1000, term: t3 },
        RunSample { off: 0, vol: 1000, term: t0 },
        RunSample { off: 0, vol: 1000, term: t2 },
        RunSample { off: 0, vol: 1000, term: t1 },
    ];
    let cuts = runs_choose_cuts(&mut samples, 500, 3);
    assert_eq!(cuts.len(), 2);
    assert_eq!(&cuts[0].term[..cuts[0].len as usize], b"cherry");
    assert_eq!(&cuts[1].term[..cuts[1].len as usize], b"date");

    let mut plan = CSegReadPlan { edges: [0; 512], nedges: 0, depth: 0, inputs: 0 };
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

    let fname = sift_rs_run_file_fmt(3, 7);
    assert_eq!(CStr::from_bytes_until_nul(&fname).unwrap(), c"sift-run-3-7");
}

#[test]
fn bm25_leaf_estimates_and_pg_caches() {
    let mut est = CEstimate::default();
    let p = sift_rs_eval_leaf_prob(100.0, [[10, 20]], 1.0, 0.0, 0.0, &mut est);
    assert!((p - (1.0 - 0.9 * 0.8)).abs() < 1e-9);
    assert_eq!(est.postings, 30.0);

    let sf = [10u64, 30];
    let wf = [10u64, 10];
    let (scored, avgs) = sift_rs_eval_field_avgs(2, 2, &sf, &wf);
    assert!(scored);
    assert!((avgs[0] - 5.0).abs() < 1e-6);
    assert!((avgs[1] - 10.0).abs() < 1e-6);
}

#[test]
fn table_f2_vm_fractions_and_col_ioss() {
    let (mut av, mut af, mut frac) = (0u32, 0u32, 0.0f64);
    sift_rs_vm_fractions(100, 200, 100, 50, &mut av, &mut af, &mut frac);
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
