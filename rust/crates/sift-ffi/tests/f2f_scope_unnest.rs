use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;

use sift_f2_agg::scope::exec::{
    GRAIN_QUARTER, LcAggDescC, LcCellC, LcFilterDescC, SLC_FLT_EQ, TopRowC,
};
use sift_f2_agg::scope::exec_ext::{DistWindowPartsC, ScopeSpanC};
use sift_f2_agg::two_scope::{
    AggAccC, DaySpan, SAGG_AVG, STWO_AGG_FACT_AVG, STWO_PRED_GE, STWO_PRED_LT, ScopeMonthWindowC,
    TwoScopeAccPlanC, USECS_PER_DAY,
};
use sift_f2_agg::unnest::two_stream_exec::{
    build_rollup_dag, is_outer_fixed_type, is_outer_int_type, spine_ht_insert, spine_ht_probe,
};
use sift_pg_f2_scope::scope::exec::core::{
    SiftRsScopeLcTableFoldArgs, SiftScopeDimSetC, sift_f2_scope_dim_set_match,
    sift_rs_scope_bin_band_rows, sift_rs_scope_intersect_keys, sift_rs_scope_lc_dict_find,
    sift_rs_scope_lc_table_drop, sift_rs_scope_lc_table_fold, sift_rs_scope_lc_table_new,
    sift_rs_scope_lc_table_view, sift_rs_scope_sort_dedup_i64, sift_rs_scope_subset_sorted,
    sift_rs_scope_topn_merge, sift_rs_scope_topn_sort, sift_scope_quarter_end,
    sift_scope_quarter_of,
};
use sift_pg_f2_scope::scope::exec::dimensions::{
    sift_f2_scope_window_span, sift_rs_scope_check_int_fk_range, sift_rs_scope_dist_window_split,
};
use sift_pg_f2_scope::scope::exec::two_scope::{
    TwoEmitGroupC, sift_rs_two_scope_build_group_acc, sift_rs_two_scope_intersect_day_spans,
    sift_rs_two_scope_merge_day_spans, sift_rs_two_scope_window_from_days,
};
use sift_pg_f2_scope::scope::unnest::core::{
    SiftRsXtestAddConjArgs, SiftTwoBinPredC, sift_f2_unnest_bin_mask,
    sift_rs_two_stream_trunc_unit_ok, sift_rs_unnest_active_elem_range,
    sift_rs_unnest_find_map_dict, sift_rs_xtest_add_conj, sift_rs_xtest_drop,
    sift_rs_xtest_item_begin, sift_rs_xtest_item_commit, sift_rs_xtest_nactive, sift_rs_xtest_new,
};
use sift_pg_f2_scope::scope::unnest::two::stream_core::sift_rs_two_stream_par_arm_cap;
use sift_pg_f2_scope::scope::unnest::two::stream_core::sift_rs_unnest_dict_scatter_keep;
use sift_pg_f2_storage::storage::cube::core::{
    SiftCI128A8, SiftScopeGroupBinsC, SiftScopeLeafAggC,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

#[test]
fn ffi_two_scope_and_scope_core() {
    let mut sp = [DaySpan { lo: 5, hi: 10 }, DaySpan { lo: 1, hi: 4 }];
    // SAFETY: stack-allocated slice of 2 `DaySpan`s.
    let n = unsafe { sift_rs_two_scope_merge_day_spans(opt_slice_mut(sp.as_mut_ptr(), 2), 2) };
    assert_eq!(n, 1);
    assert_eq!(sp[0], DaySpan { lo: 1, hi: 10 });

    let mut isect = [DaySpan::default(); 4];
    let b = [DaySpan { lo: 8, hi: 20 }];
    // SAFETY: valid stack buffers.
    let ni = unsafe {
        sift_rs_two_scope_intersect_day_spans(
            opt_slice(sp.as_ptr(), n as usize),
            n,
            opt_slice(b.as_ptr(), 1),
            1,
            isect.as_mut_ptr(),
            4,
        )
    };
    assert_eq!(ni, 1);
    assert_eq!(isect[0], DaySpan { lo: 8, hi: 10 });

    let mut w = ScopeMonthWindowC::default();
    // SAFETY: valid stack pointers.
    unsafe {
        sift_rs_two_scope_window_from_days(&DaySpan { lo: 0, hi: 30 }, USECS_PER_DAY, &mut w);
    }
    assert!(w.ranged && !w.empty && w.first == 0 && w.last == 0);

    let g = TwoEmitGroupC {
        neids: 0,
        period_row: 0,
        month_bucket: 0,
        dim_keys: [0; 8],
        cnt: 4,
        avg_leaf: SiftScopeLeafAggC {
            sum_f: 12.0,
            ..SiftScopeLeafAggC::default()
        },
        cnt_leaf: SiftScopeLeafAggC {
            sum: SiftCI128A8::default(),
            ..SiftScopeLeafAggC::default()
        },
        enum_leaf: [SiftScopeLeafAggC::default(); 12],
        has_bins: false,
        avg_bins: SiftScopeGroupBinsC::default(),
        has_minmax: false,
        min_bits: 0,
        max_bits: 0,
    };
    let plan = TwoScopeAccPlanC {
        agg_src: STWO_AGG_FACT_AVG,
        agg_kind: SAGG_AVG,
        bin_mask: 0,
        enum_idx: -1,
    };
    let mut acc = AggAccC::default();
    // SAFETY: valid stack pointers.
    unsafe {
        sift_rs_two_scope_build_group_acc(opt_slice(&plan, 1), 1, &g, opt_slice_mut(&mut acc, 1));
    }
    assert_eq!(acc.n & ((1i64 << 48) - 1), 4);

    assert_eq!(sift_scope_quarter_of(3), 1);
    assert!(sift_scope_quarter_end(0) > 0);
    let mut vals = [10i64, 2, 10, 5];
    // SAFETY: valid stack array.
    let nu = unsafe { sift_rs_scope_sort_dedup_i64(opt_slice_mut(vals.as_mut_ptr(), 4), 4) };
    assert_eq!(nu, 3);
    let set = SiftScopeDimSetC {
        vals: vals.as_mut_ptr(),
        n: nu,
        has_null: false,
        missing: false,
        empty: false,
    };
    let mut inexact = false;
    // SAFETY: valid `SiftScopeDimSetC` and `inexact`.
    assert!(unsafe { sift_f2_scope_dim_set_match(&set, false, 0, 5, &mut inexact) });
    assert!(!inexact);
    // SAFETY: valid 5-element array.
    let bb = unsafe { sift_rs_scope_bin_band_rows([1, 2, 3, 4, 5].as_ptr(), 7, 0x21) };
    assert_eq!(bb, 8);
    // SAFETY: valid sorted slices.
    assert!(unsafe {
        sift_rs_scope_subset_sorted(
            opt_slice([2, 10].as_ptr(), 2),
            opt_slice(vals.as_ptr(), nu as usize),
        )
    });
    let mut out_k = [0i64; 3];
    // SAFETY: valid slices.
    let nk = unsafe {
        sift_rs_scope_intersect_keys(
            opt_slice([1, 2, 5].as_ptr(), 3),
            3,
            opt_slice(vals.as_ptr(), (nu as u32) as usize),
            nu as u32,
            out_k.as_mut_ptr(),
            ptr::null_mut(),
        )
    };
    assert_eq!((nk, out_k[0], out_k[1]), (2, 2, 5));

    // List cube FFI
    let offs = [0u32, 2, 5];
    let data = b"abxyz";
    // SAFETY: valid slices.
    let found = unsafe {
        sift_rs_scope_lc_dict_find(
            2,
            opt_slice(offs.as_ptr(), 2 + 1),
            data.as_ptr(),
            opt_slice(b"xyz".as_ptr(), 3),
        )
    };
    assert_eq!(found, 1);
    let tab = sift_rs_scope_lc_table_new(1);
    let cell = LcCellC {
        group_idx: 0,
        pad: [0; 3],
        month: 0,
        str_id: [1, -1, -1],
        elem_count: 5,
        val_count: [0, 0],
        val_sum: [0.0, 0.0],
        val_min: [0.0, 0.0],
        val_max: [0.0, 0.0],
    };
    let flt = LcFilterDescC {
        str_idx: 0,
        op: SLC_FLT_EQ,
        is_where: true,
        target_id: 1,
    };
    let agg = LcAggDescC {
        kind: 0,
        attno: 0,
        fclause: 0,
    };
    let gs = [0u8];
    // SAFETY: valid handle and slices.
    unsafe {
        sift_rs_scope_lc_table_fold(SiftRsScopeLcTableFoldArgs {
            ptr: tab,
            scope_key: 7,
            cells: opt_slice(&cell, 1),
            ncells: 1,
            lc_group_idx: 0,
            ranged: false,
            first_month: 0,
            last_month: 0,
            by_key: true,
            by_month: false,
            grain: 0,
            group_strs: gs.as_ptr(),
            ngroup_strs: 1,
            filters: &flt,
            nfilters: 1,
            agg_descs: opt_slice(&agg, 1),
        });
        let mut kp = ptr::null();
        let mut ap = ptr::null();
        assert_eq!(sift_rs_scope_lc_table_view(tab, &mut kp, &mut ap), 1);
        assert_eq!((*kp).scope_key, 7);
        assert_eq!((*ap).cnt, 5);
        sift_rs_scope_lc_table_drop(tab);
    }

    // Top-N FFI
    let mut rows = [
        TopRowC {
            time: 5,
            tie: 0,
            key: 1,
            seq: 0,
            ..TopRowC::default()
        },
        TopRowC {
            time: 20,
            tie: 0,
            key: 1,
            seq: 1,
            ..TopRowC::default()
        },
    ];
    let mut merged = [TopRowC::default(); 2];
    // SAFETY: valid stack slices.
    unsafe {
        sift_rs_scope_topn_sort(rows.as_mut_ptr(), 2, false);
        let ptrs = [rows.as_ptr()];
        let lens = [2i32];
        let got = sift_rs_scope_topn_merge(
            opt_slice(ptrs.as_ptr(), 1),
            opt_slice(lens.as_ptr(), 1),
            1,
            2,
            false,
            false,
            merged.as_mut_ptr(),
        );
        assert_eq!((got, merged[0].time, merged[1].time), (2, 20, 5));
    }

    // Scope ext FFI
    // SAFETY: valid window pointer.
    let sp_all = sift_f2_scope_window_span(&ScopeMonthWindowC::default());
    assert_eq!(sp_all, ScopeSpanC::ALL);
    let mut dp = DistWindowPartsC::default();
    // SAFETY: valid pointers.
    assert!(unsafe {
        sift_rs_scope_dist_window_split(true, ptr::null(), GRAIN_QUARTER, 0, &mut dp)
    });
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
    let act = sift_f2_agg::unnest::exec::drop_failed_mask(
        &mut held, &failed, &raised, &mut bs, &mut heap, 2,
    );
    assert_eq!((act, bs[0]), (1, 0b01));
    // SAFETY: valid string pointer.
    assert!(unsafe { sift_rs_two_stream_trunc_unit_ok(opt_slice(b"week".as_ptr(), 4), 4) });
    let mut at = 0u32;
    // SAFETY: valid slices.
    assert!(unsafe {
        sift_rs_unnest_find_map_dict([3, 7].as_ptr(), [0b11u64].as_ptr(), 0, 2, 7, &mut at)
    });
    assert_eq!(at, 1);
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: valid slices.
    assert!(unsafe {
        sift_rs_unnest_active_elem_range(
            [0b1u64].as_ptr(),
            ptr::null(),
            [0, 4].as_ptr(),
            1,
            &mut lo,
            &mut hi,
        )
    });
    assert_eq!((lo, hi), (0, 4));

    let xt = sift_rs_xtest_new(1).cast();
    // SAFETY: valid handle.
    unsafe {
        sift_rs_xtest_item_begin(xt, 0, 0, 1);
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
        sift_rs_xtest_item_commit(xt, 0, true);
        assert_eq!(sift_rs_xtest_nactive(xt), 1);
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
    assert_eq!(
        (dag.nroots, dag.nchildren, &dag.rollup_parent[..2]),
        (1, 1, &[-1, 0][..])
    );
    let mut bk = [0u64; 1];
    // SAFETY: valid slices.
    unsafe {
        sift_rs_unnest_dict_scatter_keep(
            [0, 1].as_ptr(),
            ptr::null(),
            2,
            [0b10u64].as_ptr(),
            0,
            2,
            bk.as_mut_ptr(),
        );
    }
    assert_eq!(bk[0], 0b10);
}
