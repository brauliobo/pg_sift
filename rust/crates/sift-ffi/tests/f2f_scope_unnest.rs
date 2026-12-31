#![cfg(feature = "host-pg")]

use core::ptr;
use sift_pg_base::guard::opt_slice;

use sift_f2_agg::scope::exec::GRAIN_QUARTER;
use sift_f2_agg::scope::exec_ext::{DistWindowPartsC, ScopeSpanC};
use sift_f2_agg::two_scope::{STWO_PRED_GE, STWO_PRED_LT, ScopeMonthWindowC};
use sift_f2_agg::unnest::exec::XTestEngine;
use sift_f2_agg::unnest::two_stream_exec::{
    build_rollup_dag, is_outer_fixed_type, is_outer_int_type, spine_ht_insert, spine_ht_probe,
};
use sift_pg_f2_scope::scope::exec::dimensions::{
    sift_f2_scope_window_span, sift_rs_scope_check_int_fk_range, sift_rs_scope_dist_window_split,
};
use sift_pg_f2_scope::scope::unnest::core::{
    SiftRsXtestAddConjArgs, SiftTwoBinPredC, sift_f2_unnest_bin_mask, sift_rs_two_stream_trunc_unit_ok,
    sift_rs_unnest_active_elem_range, sift_rs_unnest_find_map_dict, sift_rs_xtest_add_conj, sift_rs_xtest_drop,
    sift_rs_xtest_item_begin, sift_rs_xtest_item_commit, sift_rs_xtest_nactive, sift_rs_xtest_new,
};
use sift_pg_f2_scope::scope::unnest::two::stream_core::sift_rs_two_stream_par_arm_cap;
use sift_pg_f2_scope::scope::unnest::two::stream_core::sift_rs_unnest_dict_scatter_keep;

#[test]
fn scope_window_spans_and_split() {
    // SAFETY: valid window pointer.
    let sp_all = sift_f2_scope_window_span(&ScopeMonthWindowC::default());
    assert_eq!(sp_all, ScopeSpanC::ALL);
    let mut dp = DistWindowPartsC::default();
    // SAFETY: valid pointers.
    assert!(unsafe { sift_rs_scope_dist_window_split(true, ptr::null(), GRAIN_QUARTER, 0, &mut dp) });
    assert!(dp.has_whole && dp.whole_lo == 0 && dp.whole_hi == 2);
    assert!(sift_rs_scope_check_int_fk_range(100, 2));
}

#[test]
fn ffi_unnest_core_and_two_stream() {
    let bp = SiftTwoBinPredC {
        ecol: 0,
        nclauses: 2,
        is_or: false,
        want_nonnull: true,
        op: [STWO_PRED_GE, STWO_PRED_LT, 0, 0],
        val: [2.0, 4.0, 0.0, 0.0],
    };
    let mut mask = 0u8;
    // SAFETY: valid stack pointers.
    assert!(unsafe { sift_f2_unnest_bin_mask([2.0, 4.0].as_ptr(), &bp, 31, &mut mask) });
    assert_eq!(mask, 0x06);

    let mut held = [0b11u64];
    let failed = [0b10u64];
    let raised = [0u64];
    let mut bs = [0b11u64];
    let mut heap = [0u64];
    let act = sift_f2_agg::unnest::exec::drop_failed_mask(&mut held, &failed, &raised, &mut bs, &mut heap, 2);
    assert_eq!((act, bs[0]), (1, 0b01));
    // SAFETY: valid string pointer.
    assert!(unsafe { sift_rs_two_stream_trunc_unit_ok(opt_slice(b"week".as_ptr(), 4), 4) });
    let mut at = 0u32;
    // SAFETY: valid slices.
    assert!(unsafe { sift_rs_unnest_find_map_dict([3, 7].as_ptr(), [0b11u64].as_ptr(), 0, 2, 7, &mut at) });
    assert_eq!(at, 1);
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: valid slices.
    assert!(unsafe {
        sift_rs_unnest_active_elem_range([0b1u64].as_ptr(), ptr::null(), [0, 4].as_ptr(), 1, &mut lo, &mut hi)
    });
    assert_eq!((lo, hi), (0, 4));

    let xt = sift_rs_xtest_new(1).cast::<XTestEngine>();
    // SAFETY: valid handle.
    unsafe {
        sift_rs_xtest_item_begin(xt.as_mut(), 0, 0, 1);
        sift_rs_xtest_add_conj(SiftRsXtestAddConjArgs {
            ptr: xt,
            k: 0,
            part_idx: 0,
            vcol: 0,
            kcol: -1,
            op: 0,
            is_text: true,
            str_val: b"ok".as_ptr(),
            str_len: 2,
            i64_val: 0,
        });
        sift_rs_xtest_item_commit(xt.as_mut(), 0, true);
        assert_eq!(sift_rs_xtest_nactive(xt.as_ref()), 1);
        sift_rs_xtest_drop(xt);
    }

    assert!(is_outer_int_type(23));
    assert!(is_outer_fixed_type(1082));
    assert_eq!(sift_rs_two_stream_par_arm_cap(1_000_000, 2, 64, 512), 512);
    let mut ht = [0u32; 8];
    let jk = [42i64];
    let jv = [1u32];
    spine_ht_insert(&mut ht, 7, &jk, 1, 0);
    assert_eq!(spine_ht_probe(&ht, 7, &jk, &jv, 1, &jk, 1), 0);
    let dag = build_rollup_dag(&[0b11, 0b01], &[0, 0]);
    assert_eq!((dag.nroots, dag.nchildren, &dag.rollup_parent[..2]), (1, 1, &[-1, 0][..]));
    let mut bk = [0u64; 1];
    // SAFETY: valid slices.
    unsafe {
        sift_rs_unnest_dict_scatter_keep([0, 1].as_ptr(), ptr::null(), 2, [0b10u64].as_ptr(), 0, 2, bk.as_mut_ptr());
    }
    assert_eq!(bk[0], 0b10);
}
