#![cfg(feature = "host-pg")]

use sift_pg_base::guard::opt_slice;

use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::{STWO_PRED_GE, STWO_PRED_LT, ScopeMonthWindowC};
use sift_f2_agg::unnest::exec::XTestEngine;
use sift_f2_agg::unnest::two_stream_exec::{
    build_rollup_dag, is_outer_fixed_type, is_outer_int_type, par_arm_cap, spine_ht_insert, spine_ht_probe,
};
use sift_pg_f2_scope::scope::exec::dimensions::sift_f2_scope_window_span;
use sift_pg_f2_scope::scope::unnest::core::{
    SiftRsXtestAddConjArgs, SiftTwoBinPredC, sift_f2_unnest_bin_mask, sift_rs_two_stream_trunc_unit_ok,
    sift_rs_xtest_add_conj, sift_rs_xtest_drop, sift_rs_xtest_item_begin, sift_rs_xtest_item_commit,
    sift_rs_xtest_nactive, sift_rs_xtest_new,
};

#[test]
fn scope_window_spans() {
    let sp_all = sift_f2_scope_window_span(&ScopeMonthWindowC::default());
    assert_eq!(sp_all, ScopeSpanC::ALL);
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
    assert_eq!(par_arm_cap(1_000_000, 2, 64, 512), 512);
    let mut ht = [0u32; 8];
    let jk = [42i64];
    let jv = [1u32];
    spine_ht_insert(&mut ht, 7, &jk, 1, 0);
    assert_eq!(spine_ht_probe(&ht, 7, &jk, &jv, 1, &jk, 1), 0);
    let dag = build_rollup_dag(&[0b11, 0b01], &[0, 0]);
    assert_eq!((dag.nroots, dag.nchildren, &dag.rollup_parent[..2]), (1, 1, &[-1, 0][..]));
}

#[test]
fn workers_read_the_keys_of_their_own_granule() {
    use sift_pg_f2_scope::scope::unnest::par::DictCopy;
    use std::sync::Arc;

    let offsets = [0u32, 2, 4];
    let mut bytes = *b"k1k2";
    let mut copies = DictCopy::default();
    let (first, again) = (copies.copy_of(7, &offsets, &bytes), copies.copy_of(7, &offsets, &bytes));
    assert!(Arc::ptr_eq(&first, &again));
    bytes.copy_from_slice(b"m1m2");
    let next = copies.copy_of(8, &offsets, &bytes);
    assert_eq!((next.text(0), next.text(1)), (&b"m1"[..], &b"m2"[..]));
    assert_eq!((first.text(0), first.text(1)), (&b"k1"[..], &b"k2"[..]));
}
