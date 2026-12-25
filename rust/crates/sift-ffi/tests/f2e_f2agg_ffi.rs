#![cfg(feature = "host-pg")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{c_char, c_void};
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_rs::f2_part_l0_ffi::zone_verdict::{
    SiftColPred, SiftColValUnion, SiftColValue, ZoneVerdict,
};
use sift_rs::f2e_f2agg_ffi::map_preagg_month_day::sift_agg_map_month_day_split_ok;
use sift_rs::f2e_f2agg_ffi::preagg_dist::{
    DIST_SRC_DIM, DIST_SRC_LIST, DIST_SRC_NONE, DIST_SRC_ZONE_CONST, sift_agg_preagg_dist_score,
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_month_pred_verdict,
};
use sift_rs::f2e_f2agg_ffi::preagg_elem::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_dist, sift_agg_preagg_find_meas,
    sift_agg_preagg_fn_map, sift_agg_preagg_fn_ok,
};
use sift_rs::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftPreaggCubeDesc, CSiftPreaggMonthDaySplit, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
    sift_agg_preagg_cube_has_month_dim, sift_agg_preagg_cube_is_day_for_leaf,
    sift_agg_preagg_cube_is_month_for_leaf, sift_agg_preagg_full_month_days,
    sift_agg_preagg_split_month_day,
};
use sift_rs::f2e_f2agg_ffi::pred::sift_f2_str_cmp;
use sift_rs::f2e_f2agg_ffi::pred_ext::{SIFT_LIKE_NO, SIFT_LIKE_YES, sift_f2_iprefix_test};
use sift_rs::f2e_f2agg_ffi::scan_chunk_filter::{
    sift_f2_cfilt_apply_res, sift_f2_colview_decoded_bytes,
};
use sift_rs::f2e_f2agg_ffi::scan_verdict::{sift_f2_scan_few_rows, sift_f2_scan_rows_to};
use sift_rs::f2e_f2agg_ffi::store_prune::{
    CSiftStoreTimeWindow, sift_store_gen_skipped, sift_store_time_may_hold,
};
use sift_rs::f2e_f2agg_ffi::unit_zones::{
    sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let layout = Layout::from_size_align(bytes.max(1), align.max(8)).unwrap();
    // SAFETY: valid non-zero layout.
    let p = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    p.cast::<c_void>()
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_free(p: *mut c_void) {
    if !p.is_null() {
        // Test stub: allocations are tiny; leaking avoids needing size tracking here.
        let _ = dealloc as unsafe fn(*mut u8, Layout);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_realloc(
    _ptr: *mut c_void,
    tracker: *mut HostMemTracker,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    sift_host_alloc(core::ptr::null_mut(), tracker, new_bytes, 8, true, err)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

#[test]
fn store_prune_and_pred_ext_basics() {
    let w = CSiftStoreTimeWindow {
        r#use: true,
        lo: 100,
        hi: 200,
    };
    // SAFETY: `w` is a valid stack struct.
    unsafe {
        assert!(sift_store_time_may_hold(&w, true, 150, 250, false));
        assert!(!sift_store_time_may_hold(&w, true, 201, 300, false));
        assert!(sift_store_time_may_hold(&w, true, 201, 300, true));
    }
    let gens = [10u64, 20, 42, 99];
    // SAFETY: `gens` has 4 sorted entries.
    unsafe {
        assert!(sift_store_gen_skipped(gens.as_ptr(), 4, 42));
        assert!(!sift_store_gen_skipped(gens.as_ptr(), 4, 43));
    }

    let s = b"HelloWorld";
    let pat = b"hello";
    // SAFETY: valid slices.
    unsafe {
        assert_eq!(
            sift_f2_iprefix_test(
                s.as_ptr().cast::<c_char>(),
                s.len() as u32,
                pat.as_ptr(),
                pat.len() as u32,
                false,
                false,
            ),
            SIFT_LIKE_YES
        );
        assert_eq!(
            sift_f2_iprefix_test(
                s.as_ptr().cast::<c_char>(),
                s.len() as u32,
                pat.as_ptr(),
                pat.len() as u32,
                true,
                false,
            ),
            SIFT_LIKE_NO
        );
    }
}

#[test]
fn str_cmp_and_bitmap_helpers() {
    // SAFETY: valid byte slices.
    unsafe {
        assert_eq!(
            sift_f2_str_cmp(b"abc".as_ptr().cast(), 3, b"abd".as_ptr().cast(), 3),
            -1
        );
        assert_eq!(
            sift_f2_str_cmp(b"abc".as_ptr().cast(), 3, b"abc".as_ptr().cast(), 3),
            0
        );
    }

    let bits = [0b1010_0001u64, 0u64];
    // SAFETY: `bits` covers 128 bits.
    unsafe {
        assert!(sift_f2_scan_few_rows(bits.as_ptr(), 128));
        assert_eq!(sift_f2_scan_rows_to(bits.as_ptr(), 128), 8);
    }

    let mut active = [u64::MAX; 128];
    let mut mask = [0b1101u64; 128];
    let mut nactive = 0u32;
    let mut decided = false;
    // SAFETY: valid buffers.
    unsafe {
        assert!(sift_f2_cfilt_apply_res(
            2,
            mask.as_mut_ptr(),
            ptr::null(),
            false,
            4,
            active.as_mut_ptr(),
            &mut nactive,
            &mut decided,
        ));
    }
    assert_eq!(nactive, 3);
    assert!(decided);

    let cv = sift_rs::f2e_f2agg_ffi::pred::CColView {
        kind: 1,
        i: ptr::null(),
        f: ptr::null(),
        s: ptr::null(),
        slen: ptr::null(),
        isnull: ptr::null(),
        tag: ptr::null(),
        keyp: ptr::null(),
        xpay: ptr::null(),
        xplen: ptr::null(),
        dcode: ptr::null(),
        dict: ptr::null(),
    };
    // SAFETY: `cv` is valid.
    let decoded_bytes = unsafe { sift_f2_colview_decoded_bytes(&cv, 10, ptr::null(), 0) };
    assert_eq!(decoded_bytes, 90);
}

#[test]
fn preagg_cube_calendar_and_unit_zone_helpers() {
    let mut cd = CSiftPreaggCubeDesc {
        ndims: 2,
        nmeasures: 1,
        ndistinct: 1,
        flags: 0,
        gran_dir_off: 0,
        cells_off: 0,
        dim_leaf: [0; SIFT_PREAGG_MAX_DIMS],
        dim_kind: [0; SIFT_PREAGG_MAX_DIMS],
        meas_kind: [0; SIFT_PREAGG_MAX_MEAS],
        meas_leaf: [0; SIFT_PREAGG_MAX_MEAS],
        dist_leaf: [0; SIFT_PREAGG_MAX_DIST],
        max_groups_per_gran: 0,
        bin_meas: 0,
        nsketches: 0,
        enum_leaf: 0,
        bin_cut: [0.0; 2],
    };
    cd.dim_leaf[0] = 3;
    cd.dim_kind[0] = SIFT_PDIM_MONTH;
    cd.dim_leaf[1] = 5;
    cd.dim_kind[1] = SIFT_PDIM_DICT32;
    cd.meas_leaf[0] = 7;
    cd.dist_leaf[0] = 9;

    assert!(sift_agg_preagg_fn_map(7));
    assert!(sift_agg_preagg_fn_ok(3));
    assert!(!sift_agg_preagg_fn_ok(0));

    // SAFETY: `cd` is valid.
    unsafe {
        assert_eq!(sift_agg_preagg_find_dim(&cd, 5), 1);
        assert_eq!(
            sift_agg_preagg_find_dim_kind(&cd, 5, u32::from(SIFT_PDIM_DICT32)),
            1
        );
        assert_eq!(
            sift_agg_preagg_find_dim_kind(&cd, 5, u32::from(SIFT_PDIM_INT64)),
            -1
        );
        assert_eq!(sift_agg_preagg_find_meas(&cd, 7), 0);
        assert_eq!(sift_agg_preagg_find_dist(&cd, 9), 0);
        assert!(sift_agg_preagg_cube_has_month_dim(&cd));
        assert!(sift_agg_preagg_cube_is_month_for_leaf(&cd, 3));
        assert!(!sift_agg_preagg_cube_is_day_for_leaf(&cd, 3));
    }

    let modes = [
        DIST_SRC_NONE,
        DIST_SRC_DIM,
        DIST_SRC_LIST,
        DIST_SRC_ZONE_CONST,
    ];
    // SAFETY: `modes` has 4 entries.
    let score = unsafe { sift_agg_preagg_dist_score(modes.as_ptr(), 4) };
    assert_eq!(score, 30);

    // 2024-01-15 .. 2024-04-10 (days since 2000-01-01: 8780 .. 8866)
    let mut split = CSiftPreaggMonthDaySplit::default();
    // SAFETY: `split` is valid.
    unsafe {
        assert!(sift_agg_preagg_split_month_day(8780, 8866, &mut split));
        assert!(split.has_interior);
        assert_eq!(split.nboundary, 2);
        assert!(sift_agg_map_month_day_split_ok(&split));
    }
    assert_eq!(sift_agg_preagg_full_month_days(8780, 8866), 60);

    let val = SiftColValue {
        v: SiftColValUnion { i: 8800 },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    let pred = SiftColPred {
        col: 3,
        op: 6, // GE
        nvals: 1,
        vals: &val,
        collid: 0,
        exc_pass: false,
    };
    // SAFETY: `pred` is valid.
    let mv = unsafe { sift_agg_preagg_month_pred_verdict(&pred, 290) };
    assert_eq!(mv, ZoneVerdict::ZAll);

    let z = sift_rs::f2_part_l0_ffi::zone_verdict::SiftZone {
        min_bits: 10u64,
        max_bits: 20u64,
        nnull: 1,
        flags: 0,
    };
    // SAFETY: `z` is valid.
    let mut uz = unsafe { sift_rs_unit_zone_from_granule(&z, 100, false) };
    assert!(uz.exact && uz.vals && uz.min == 10 && uz.max == 20 && uz.nnull == 1);
    // SAFETY: `uz` is valid.
    unsafe { sift_rs_unit_zone_apply_patch(&mut uz, 1 << 1, 50) };
    assert!(uz.exact && uz.loose == 1 && uz.lmin == 50 && uz.lmax == 50);
}
