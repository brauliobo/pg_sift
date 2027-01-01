#![cfg(all(feature = "host-pg", feature = "testing"))]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ptr;
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_agg::scan::fill::{CAggScan, sift_f2_agg_dict_leaves};

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_host_alloc(
    _: *mut HostMemCtx,
    _: *mut HostMemTracker,
    _: usize,
    _: usize,
    _: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    unsafe { (*err).set(SiftStatus::ErrOom, "scan allocation failed", "", "") };
    ptr::null_mut()
}

// Dropping a scan deletes the contexts it owns; these scans own none.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sift_guard(
    _: unsafe extern "C-unwind" fn(*mut u8),
    _: *mut u8,
    _: *mut SiftErrBuf,
) -> SiftStatus {
    std::process::abort();
}

#[test]
fn failed_scan_allocation_is_not_an_empty_leaf_list() {
    let spec = FromZeros::new_zeroed();
    let mut slot = Box::new_uninit();
    let mut stats = FromZeros::new_zeroed();
    let scan = unsafe { CAggScan::init_at(&mut slot, &spec, Some(ptr::NonNull::from(&mut stats))) }.unwrap();
    let leaves = sift_f2_agg_dict_leaves(scan);
    assert_eq!(leaves, Err(SiftError::oom("scan allocation failed", "")));
}

#[test]
fn scan_attributes_use_one_based_numbers_and_skip_uninitialized_slot_zero() {
    let schema = sift_pg_f2_agg::scan::fill::ScanSchema::new(None, &[0, 3, 7]);
    for (attno, leaf) in [(-1, None), (0, None), (1, Some(0)), (2, Some(3)), (3, Some(7)), (4, None)] {
        assert_eq!(schema.first_leaf(attno), leaf);
    }
}

#[test]
fn rescan_keys_compare_arguments_only_for_value_searches() {
    use sift_pg_f2_agg::consts::SK_SEARCHNOTNULL;
    use sift_pg_f2_agg::scan::am_exec::same_key;
    use sift_pg_f2_storage::storage::abi::consts::{SK_ISNULL, SK_SEARCHNULL};
    use sift_pg_sys::pg::{FmgrInfo, ScanKeyData};
    let mut key = ScanKeyData {
        sk_flags: 0,
        sk_attno: 1,
        sk_strategy: 3,
        sk_subtype: 0,
        sk_collation: 0,
        sk_argument: 7,
        sk_func: FmgrInfo {
            fn_addr: None,
            fn_oid: 1,
            fn_nargs: 2,
            fn_strict: true,
            fn_retset: false,
            fn_stats: 0,
            fn_extra: ptr::null_mut(),
            fn_mcxt: ptr::null_mut(),
            fn_expr: ptr::null_mut(),
        },
    };
    for flags in [0, SK_ISNULL, SK_SEARCHNULL, SK_SEARCHNOTNULL] {
        key.sk_flags = flags;
        assert!(same_key(&key, &key));
        assert_eq!(same_key(&key, &ScanKeyData { sk_argument: 8, ..key }), flags != 0);
        assert!(!same_key(&key, &ScanKeyData { sk_attno: 2, ..key }));
        assert!(!same_key(&key, &ScanKeyData { sk_flags: flags ^ SK_ISNULL, ..key }));
    }
}
