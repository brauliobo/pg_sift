//! Integration tests for live C-ABI FFI exports (`sift-shm`, `sift-quarantine`, `sift-maint`).

use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_base::abi::sift_types::CAdmitLedger;
use std::ffi::CString;

use sift_maint::sched::stamps::CTailCursor;
use sift_maint::sched_abi_types::CMaintCleanStamp;
use sift_pg_runtime::runtime::maint::policy::CStandbyHorizon;
use sift_pg_runtime::runtime::pacer::{CPaceDecision, CPaceLoad};
use sift_pg_runtime::runtime::shm_budget::{
    sift_rs_admit_give, sift_rs_admit_limit_bytes, sift_rs_admit_lower, sift_rs_admit_pressure, sift_rs_admit_take,
};
use sift_pg_runtime::runtime::shm_par::{
    CAtomicBound, CShmErr, CShmErrLatch, sift_bound_f32, sift_bound_i64, sift_bound_init, sift_bound_key_f32,
    sift_bound_key_i64, sift_bound_load, sift_bound_raise, sift_err_fill, sift_errlatch_get, sift_errlatch_init,
    sift_errlatch_peek, sift_errlatch_post,
};
use sift_shm::morsel::{LocalMorselQueue, MorselHead, atomic_raise_u64};

#[test]
fn abi_struct_sizes_and_offsets_match_c_headers() {
    assert_eq!(
        (size_of::<MorselHead>(), offset_of!(MorselHead, topn_theta), MorselHead::size_for(0)),
        (4360, 4352, 4364)
    );
    assert_eq!(size_of::<CTailCursor>(), 48);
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

#[test]
fn shm_par_errlatch_bound_morsel_and_budget() {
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

    // 3. MorselQueue init/claim/drain/theta
    let local = LocalMorselQueue::<62>::default();
    let queue = local.queue();
    assert!(queue.init(&[10, 6, 4], Some(&[100, 60, 40]), 4));
    atomic_raise_u64(queue.topn_theta(), 77);
    assert_eq!(queue.topn_theta().load(Ordering::Relaxed), 77);
    let claimed: u32 = (0..4).filter_map(|p| queue.claim(p)).map(|m| m.n).sum();
    assert_eq!(claimed + queue.drain(), 20);

    // 4. SHM admission ledger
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
