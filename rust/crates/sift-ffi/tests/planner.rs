use core::ffi::CStr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

use sift_pg_agg_plan::plan::abi::ir::SiftRsPgCostParams;
use sift_pg_agg_plan::plan::cost::pricing::{
    SiftRsF6AggScanCostArgs, SiftRsF6GroupSpillCostArgs, sift_rs_f6_agg_scan_cost,
    sift_rs_f6_block_share, sift_rs_f6_card_modulo_groups, sift_rs_f6_card_mstats_pg_fresh,
    sift_rs_f6_card_real_pred_bound, sift_rs_f6_card_rel_should_apply,
    sift_rs_f6_card_shape_prune_factor, sift_rs_f6_clause_share, sift_rs_f6_dim_size_exceeds_fact,
    sift_rs_f6_group_spill_cost, sift_rs_f6_in_test_ops, sift_rs_f6_key_pg_ndv,
    sift_rs_f6_key_skew, sift_rs_f6_key_top_excess, sift_rs_f6_lookup_keys_guess,
    sift_rs_f6_lookups_guess, sift_rs_f6_parts_open_cost, sift_rs_f6_preagg_scale,
    sift_rs_f6_tid_share, sift_rs_f6_two_shared_savings,
};
use sift_pg_agg_plan::plan::cte::decisions::{
    SiftRsArithBound, SiftRsF6BinBandFinalizeArgs, sift_rs_f6_advice_trunc_unit,
    sift_rs_f6_agg_members_again, sift_rs_f6_arith_binop, sift_rs_f6_arith_const_bound,
    sift_rs_f6_bin_band_arm_eff, sift_rs_f6_bin_band_finalize, sift_rs_f6_bin_band_remainder,
    sift_rs_f6_cte_alt_agg_ok, sift_rs_f6_cte_alt_order_ok, sift_rs_f6_cte_lateral_beats,
    sift_rs_f6_int_width_max_abs, sift_rs_f6_marker_join_reason, sift_rs_f6_scope_shape_reason,
    sift_rs_f6_semi_rel_too_small, sift_rs_f6_series_cost, sift_rs_f6_star_fit_int_keys,
    sift_rs_f6_star_fit_int_ranges, sift_rs_f6_truth_apply_op, sift_rs_f6_truth_passes_mask,
};
use sift_pg_agg_plan::plan::hybrid::sel::{
    SiftGranuleSelC, SiftGranuleSelComposeArgs, sift_granule_sel_compose,
};
use sift_pg_agg_plan::plan::ir::rules::{
    SiftRsF6RewriteApplyRoleArgs, SiftRsF6StepRunsGroupArgs, sift_rs_f6_agg_kind_from_name,
    sift_rs_f6_agg_kind_takes, sift_rs_f6_arm_cost_within_fuzz, sift_rs_f6_bin_step_gcd,
    sift_rs_f6_calendar_values_count, sift_rs_f6_const_key_all_sets_have,
    sift_rs_f6_const_key_same_set_presence, sift_rs_f6_cut_decode, sift_rs_f6_cut_encode,
    sift_rs_f6_fuse_finalize_spans, sift_rs_f6_fuse_narrow_bound, sift_rs_f6_hybrid_par_scale,
    sift_rs_f6_hybrid_par_shape_ok, sift_rs_f6_json_float_to_int, sift_rs_f6_memo_ring_oldest_idx,
    sift_rs_f6_path_cost_at_k, sift_rs_f6_plan_arm_from_name, sift_rs_f6_refusal_cat_name,
    sift_rs_f6_rewrite_apply_role, sift_rs_f6_rewrite_pass_at, sift_rs_f6_step_runs_group,
    sift_rs_f6_step_unit_lookup, sift_rs_f6_text_qual_op, sift_rs_f6_tid_column_first,
    sift_rs_f6_tid_narrow,
};

fn default_cost_params() -> SiftRsPgCostParams {
    SiftRsPgCostParams {
        seq_page_cost: 1.0,
        random_page_cost: 4.0,
        cpu_tuple_cost: 0.01,
        cpu_index_tuple_cost: 0.005,
        cpu_operator_cost: 0.0025,
        parallel_setup_cost: 1000.0,
        parallel_tuple_cost: 0.1,
        work_mem_bytes: 4 * 1024 * 1024,
        hash_mem_multiplier: 2.0,
        effective_cache_pages: 524_288.0,
        shared_buffers_pages: 16_384.0,
        max_parallel_workers_per_gather: 2,
        granule_rows: 8192,
        enable_hashagg: true,
        enable_hashjoin: true,
        enable_nestloop: true,
        enable_indexscan: true,
        enable_seqscan: true,
    }
}

#[test]
fn cost_and_cardinality_ffi_parity() {
    let p = default_cost_params();
    let mut need = 0.0;
    // SAFETY: stack pointers are valid for the duration of the call.
    let spill = unsafe {
        sift_rs_f6_group_spill_cost(SiftRsF6GroupSpillCostArgs {
            nkeys: 2,
            naggs: 3,
            slot64_bytes: 24,
            acc_bytes: 32,
            eff_groups: 500_000.0,
            rows: 2_000_000.0,
            budget_bytes: 8_388_608.0,
            params: &p,
            need_bytes_out: &mut need,
        })
    };
    assert!(need > 8_388_608.0);
    assert!(spill > 0.0);

    let mut startup = 0.0;
    let mut total = 0.0;
    // SAFETY: stack pointers are valid.
    unsafe {
        sift_rs_f6_agg_scan_cost(SiftRsF6AggScanCostArgs {
            open: 100.0,
            qual_row: 0.0,
            tuples: 100_000.0,
            rows: 10_000.0,
            pages: 500.0,
            f_prune: 0.25,
            row_frac: 0.0,
            groups: 50.0,
            f_join: 1.0,
            ncols_read: 3,
            natts: 10,
            params: &p,
            startup_out: &mut startup,
            total_out: &mut total,
        });
    }
    assert!(total >= startup && startup >= 100.0);

    assert!((sift_rs_f6_key_pg_ndv(-0.5, 200.0) - 100.0).abs() < 1e-9);
    assert!((sift_rs_f6_key_pg_ndv(50.0, 200.0) - 50.0).abs() < 1e-9);

    let owns = [100.0, 200.0, 300.0];
    // SAFETY: `owns` has 3 valid elements.
    let sav = unsafe { sift_rs_f6_two_shared_savings(owns.as_ptr(), 3) };
    assert!((sav - 225.0).abs() < 1e-9);

    let mcv = [0.4f32, 0.2f32];
    // SAFETY: `mcv` has 2 valid elements.
    let skew = unsafe { sift_rs_f6_key_skew(100.0, 0.0, mcv.as_ptr(), 2) };
    assert!(skew > 1.0);
    // SAFETY: `mcv` has 2 valid elements.
    let exc = unsafe { sift_rs_f6_key_top_excess(100.0, 0.0, mcv.as_ptr(), 2, 2.0, 0.02) };
    assert!(exc > 0.5);

    let g = sift_rs_f6_lookup_keys_guess(true, false, 10_000.0, 10.0, false, false, 0.0);
    assert!(g > 1.0);
    let atts = [1i16, 1i16, 2i16];
    let per_dim = [2.0, 5.0, 3.0];
    // SAFETY: both arrays have 3 elements.
    let comb = unsafe {
        sift_rs_f6_lookups_guess(
            opt_slice(atts.as_ptr(), 3),
            opt_slice(per_dim.as_ptr(), 3),
            3,
            1000.0,
            10.0,
        )
    };
    assert!((comb - 15.0).abs() < 1e-9);

    assert!(sift_rs_f6_clause_share(0.1, 1.0, 8192.0) < 0.11);
    let mins = [1u64 << 16, 10u64 << 16];
    let maxs = [5u64 << 16, 20u64 << 16];
    // SAFETY: both slices have 2 elements.
    let ts = unsafe {
        sift_rs_f6_tid_share(
            opt_slice(mins.as_ptr(), 2),
            opt_slice(maxs.as_ptr(), 2),
            2,
            2 << 16,
            4 << 16,
        )
    };
    assert!((ts - 0.5).abs() < 1e-9);
    assert!(sift_rs_f6_block_share(100.0, 0, 10 << 16, false, 8192.0) > 0.0);
    assert!((sift_rs_f6_in_test_ops(16.0, true, 0, 1000, 0.1, 10.0) - 1.0).abs() < 1e-9);
    assert!(sift_rs_f6_parts_open_cost(10.0, 4.0, 100_000.0, 8192.0, 0.0025) > 10.0);
    assert!((sift_rs_f6_preagg_scale(0.5, 100.0, 1000.0) - 0.55).abs() < 1e-9);
    assert!(sift_rs_f6_dim_size_exceeds_fact(
        500.0, 50_000.0, 100.0, 10_000.0, true
    ));

    let mut adj = 0u8;
    let mut bnd = 0i64;
    let mut flp = true;
    // SAFETY: stack out pointers are valid.
    let ok =
        unsafe { sift_rs_f6_card_real_pred_bound(2.5, 1, false, &mut adj, &mut bnd, &mut flp) };
    assert!(ok && adj == 2 && bnd == 2 && !flp);
    assert!(sift_rs_f6_card_rel_should_apply(
        0.9, false, 10_000.0, 1, 1000.0, 100.0
    ));
    assert!(!sift_rs_f6_card_rel_should_apply(
        0.9, false, 10_000.0, 1, 1000.0, 1000.0
    ));
    assert!((sift_rs_f6_card_shape_prune_factor(0.1, 0.05, 100.0) - 0.15).abs() < 1e-9);
    assert!((sift_rs_f6_card_modulo_groups(100.0, 1000.0, true, 0, 4) - 4.0).abs() < 1e-9);
    let d_est = [100.0, 200.0];
    let pg_est = [110.0, 190.0];
    // SAFETY: both arrays have 2 elements.
    assert!(unsafe {
        sift_rs_f6_card_mstats_pg_fresh(
            10_000.0,
            10_000,
            opt_slice(d_est.as_ptr(), 2),
            opt_slice(pg_est.as_ptr(), 2),
            2,
        )
    });
}

#[test]
fn granule_sel_and_rules_ffi_parity() {
    let live = [0b1011u64];
    let scope = [0b1111u64];
    let mut out_live = [0u64];
    let mut sel = SiftGranuleSelC {
        kind: 0,
        nrows: 0,
        nselected: 0,
        nexcluded: 0,
        snapshot_exact: false,
        scope_covered: false,
        pred_covered: false,
        text_covered: false,
        derived_covered: false,
        offsets: [0; 64],
    };
    // SAFETY: all buffers cover 1 word (`nrows = 64`).
    unsafe {
        sift_granule_sel_compose(SiftGranuleSelComposeArgs {
            out: &mut sel,
            nrows: 64,
            live: live.as_ptr(),
            maybe: core::ptr::null(),
            scope_mask: scope.as_ptr(),
            text_mask: core::ptr::null(),
            snapshot_exact: true,
            derived_ok: true,
            out_live: out_live.as_mut_ptr(),
        });
    }
    assert_eq!(sel.kind, 2); // SPARSE_SELECTED
    assert_eq!(sel.nselected, 3);
    assert_eq!(&sel.offsets[..3], &[0, 1, 3]);
    assert_eq!(out_live[0], 0b1011);

    // SAFETY: static C string returned by Rust.
    let cat = unsafe { CStr::from_ptr(sift_rs_f6_refusal_cat_name(2)) };
    assert_eq!(cat.to_str().unwrap_or(""), "budget");
    // SAFETY: string literal bytes are valid.
    let arm_id = unsafe { sift_rs_f6_plan_arm_from_name(b"topn".as_ptr(), 4) };
    assert_eq!(arm_id, 2);
    assert!(sift_rs_f6_arm_cost_within_fuzz(100.0, 100.5));

    assert_eq!(sift_rs_f6_tid_column_first(2, false), 4);
    let mut lo = 0u64;
    let mut hi = u64::MAX;
    // SAFETY: stack mutable pointers are valid.
    unsafe {
        sift_rs_f6_tid_narrow(5, 100, &mut lo, &mut hi);
        sift_rs_f6_tid_narrow(2, 200, &mut lo, &mut hi);
    }
    assert_eq!((lo, hi), (100, 200));

    let mut kind = 0u32;
    // SAFETY: string bytes and output pointer are valid.
    assert!(unsafe { sift_rs_f6_agg_kind_from_name(b"count".as_ptr(), 5, true, false, &mut kind) });
    assert_eq!(kind, 0);
    assert!(sift_rs_f6_agg_kind_takes(
        2, 2, false, false, false, false, false
    ));

    let mut us = 0i64;
    let mut len = 0.0f64;
    let mut cyc = 0i32;
    // SAFETY: string bytes and output pointers are valid.
    assert!(unsafe {
        sift_rs_f6_step_unit_lookup(true, b"month".as_ptr(), 5, &mut us, &mut len, &mut cyc)
    });
    assert_eq!(cyc, 12);
    assert_eq!(
        sift_rs_f6_bin_step_gcd(0, 0, 60_000_000, 30_000_000),
        30_000_000
    );
    assert!(
        (sift_rs_f6_calendar_values_count(86_400_000_000.0 * 400.0, len, cyc, 1) - 12.0).abs()
            < 1e-9
    );

    let data = [0i64, 500_000, 1_000_000, 1_500_000];
    let in_mask = [0b1111u64];
    let mut heads_mask = [0u64];
    let mut head_of = [0u16; 4];
    // SAFETY: buffers match `n_raw = 4`.
    let nheads = unsafe {
        sift_rs_f6_step_runs_group(SiftRsF6StepRunsGroupArgs {
            n_raw: 4,
            us: 1_000_000,
            data: data.as_ptr(),
            valid: core::ptr::null(),
            in_mask: in_mask.as_ptr(),
            offsets: core::ptr::null(),
            heads_mask: heads_mask.as_mut_ptr(),
            head_of: head_of.as_mut_ptr(),
        })
    };
    assert_eq!(nheads, 2);
    assert_eq!(head_of, [0, 0, 2, 2]);

    let mut ival = 0i64;
    // SAFETY: stack pointer is valid.
    let f2i = unsafe { sift_rs_f6_json_float_to_int(32, 42.0, &mut ival) };
    assert_eq!(f2i, 0);
    assert_eq!(ival, 42);
    // SAFETY: string bytes are valid.
    let tq_op = unsafe { sift_rs_f6_text_qual_op(b"!~~".as_ptr(), 3) };
    assert_eq!(tq_op, 4);

    let mut pid = 0u8;
    let mut role = 0u8;
    let mut req = 0u8;
    // SAFETY: stack pointers are valid.
    let has_p0 = unsafe { sift_rs_f6_rewrite_pass_at(0, &mut pid, &mut role, &mut req) };
    assert!(has_p0);
    // SAFETY: stack pointers are valid.
    let has_p23 = unsafe { sift_rs_f6_rewrite_pass_at(23, &mut pid, &mut role, &mut req) };
    assert!(!has_p23);
    let (mut rows, mut priced, mut keyed, mut scoped, mut lp) = (false, false, false, false, false);
    // SAFETY: stack pointers are valid.
    unsafe {
        sift_rs_f6_rewrite_apply_role(SiftRsF6RewriteApplyRoleArgs {
            pass_id: 12,
            role: 1,
            scope_keys: 0,
            rows: &mut rows,
            priced: &mut priced,
            keyed: &mut keyed,
            scoped: &mut scoped,
            left_partials: &mut lp,
        });
    }
    assert!(priced && lp);

    let loc = sift_rs_f6_cut_encode(1, 5);
    let mut ck = 0u32;
    let mut cn = 0i32;
    // SAFETY: stack pointers are valid.
    unsafe { sift_rs_f6_cut_decode(loc, &mut ck, &mut cn) };
    assert_eq!((ck, cn), (1, 5));

    assert!(sift_rs_f6_hybrid_par_shape_ok(
        true, true, true, false, true, true
    ));
    let (mut sr, mut ss, mut st) = (0.0, 0.0, 0.0);
    // SAFETY: stack pointers are valid.
    unsafe { sift_rs_f6_hybrid_par_scale(2, true, 240.0, 2400.0, &mut sr, &mut ss, &mut st) };
    assert!((st - 100.0).abs() < 1e-9);

    let mut flo = i64::MIN;
    let mut fhi = i64::MAX;
    // SAFETY: stack pointers are valid.
    let n1 = unsafe { sift_rs_f6_fuse_narrow_bound(4, 10, &mut flo, &mut fhi) };
    // SAFETY: stack pointers are valid.
    let n2 = unsafe { sift_rs_f6_fuse_narrow_bound(1, 20, &mut flo, &mut fhi) };
    assert!(n1 && n2);
    let mut slo = [0i64; 4];
    let mut shi = [0i64; 4];
    // SAFETY: arrays have capacity 4.
    let fn_cnt = unsafe {
        sift_rs_f6_fuse_finalize_spans(false, flo, fhi, slo.as_mut_ptr(), shi.as_mut_ptr(), 0, 4)
    };
    assert_eq!((fn_cnt, slo[0], shi[0]), (1, 10, 20));

    let sm = [0b11u32, 0b01u32];
    // SAFETY: `sm` has 2 elements.
    let all_have = unsafe { sift_rs_f6_const_key_all_sets_have(opt_slice(sm.as_ptr(), 2), 2, 0) };
    // SAFETY: `sm` has 2 elements.
    let same_pres =
        unsafe { sift_rs_f6_const_key_same_set_presence(opt_slice(sm.as_ptr(), 2), 2, 0, 1) };
    assert!(all_have && !same_pres);
    assert!((sift_rs_f6_path_cost_at_k(10.0, 110.0, 100.0, 25.0) - 35.0).abs() < 1e-9);

    let pop = [true, true, false];
    let xact = [true, false, false];
    let ticks = [10u64, 20u64, 5u64];
    // SAFETY: all 3 slices have 3 elements.
    let oldest =
        unsafe { sift_rs_f6_memo_ring_oldest_idx(pop.as_ptr(), xact.as_ptr(), ticks.as_ptr(), 3) };
    assert_eq!(oldest, 1);
}

#[test]
fn cte_gsets_scope_star_unnest_ffi_parity() {
    let mut a = SiftRsArithBound {
        max_abs: 0.0,
        min_nz: 0.0,
        nonzero: false,
    };
    let mut b = a;
    let mut out = a;
    // SAFETY: stack pointers are valid.
    let ok_a = unsafe { sift_rs_f6_arith_const_bound(100.0, &mut a) };
    // SAFETY: stack pointers are valid.
    let ok_b = unsafe { sift_rs_f6_arith_const_bound(4.0, &mut b) };
    // SAFETY: stack pointers are valid.
    let ok_div = unsafe { sift_rs_f6_arith_binop(2, &a, &b, true, &mut out) };
    assert!(ok_a && ok_b && ok_div);
    assert!((out.max_abs - 25.0).abs() < 1e-9);
    assert!((sift_rs_f6_int_width_max_abs(32) - 2_147_483_648.0).abs() < 1e-9);

    // SAFETY: static C string returned by Rust.
    let unit = unsafe { CStr::from_ptr(sift_rs_f6_advice_trunc_unit(-3)) };
    assert_eq!(unit.to_str().unwrap_or(""), "quarter");
    assert!(sift_rs_f6_cte_alt_order_ok(
        false, false, false, 0, false, false
    ));
    assert!(sift_rs_f6_cte_alt_agg_ok(
        true, true, false, false, false, false
    ));
    assert!(sift_rs_f6_cte_lateral_beats(
        true, 0, 0, 50.0, 10.0, 100.0, 1.01
    ));
    assert!(sift_rs_f6_agg_members_again(
        true, true, true, false, false, true, true
    ));

    let src = [-50000i64, 10, 50000];
    let mut dst = [0i64; 3];
    // SAFETY: arrays have 3 elements.
    let fitted = unsafe {
        sift_rs_f6_star_fit_int_keys(
            src.as_ptr(),
            3,
            i16::MIN as i64,
            i16::MAX as i64,
            dst.as_mut_ptr(),
        )
    };
    assert_eq!((fitted, dst[0]), (1, 10));
    let mut rlo = [-100i64, 1000];
    let mut rhi = [100i64, 2000];
    // SAFETY: arrays have 2 elements.
    let nr =
        unsafe { sift_rs_f6_star_fit_int_ranges(rlo.as_mut_ptr(), rhi.as_mut_ptr(), 2, 0, 500) };
    assert_eq!((nr, rlo[0], rhi[0]), (1, 0, 100));

    assert!((sift_rs_f6_series_cost(100.0, 0.0025) - 0.5).abs() < 1e-9);
    assert!(sift_rs_f6_semi_rel_too_small(false, 1.0, 50.0));

    let mut tv = [0u8, 1, 2];
    // SAFETY: `tv` has 3 entries.
    unsafe { sift_rs_f6_truth_apply_op(true, 0, tv.as_mut_ptr()) };
    // SAFETY: `tv` has 3 entries.
    let tv_mask = unsafe { sift_rs_f6_truth_passes_mask(tv.as_ptr()) };
    assert_eq!(tv_mask, 1u32 << 1);

    let mut seen = 0u8;
    // SAFETY: `seen` is valid.
    let eff = unsafe { sift_rs_f6_bin_band_arm_eff(0b000111, false, &mut seen) };
    assert_eq!(
        (eff, seen, sift_rs_f6_bin_band_remainder(false, seen)),
        (0b000111, 0b000111, 0b111000)
    );
    let kinds = [0u32];
    let fclauses = [0i32];
    let attnos = [1i32];
    let mut masks = [0b111u8, 0b111000u8];
    // SAFETY: all slices match lengths.
    assert!(unsafe {
        sift_rs_f6_bin_band_finalize(SiftRsF6BinBandFinalizeArgs {
            nbin_bands: 2,
            bin_qual_meas: 1,
            bin_band_meas: 1,
            bin_qual_mask: 0b000111,
            map_each: false,
            has_dim_usage: false,
            nlookups: 0,
            has_distinct_agg: false,
            has_keys_col: false,
            map_agg_mask: 0,
            agg_kinds: opt_slice(kinds.as_ptr(), 1),
            agg_fclauses: opt_slice(fclauses.as_ptr(), 1),
            agg_attnos: opt_slice(attnos.as_ptr(), 1),
            naggs: 1,
            band_masks: opt_slice_mut(masks.as_mut_ptr(), 2),
        })
    });
    assert_eq!(masks, [0b111, 0]);

    // SAFETY: static C strings returned by Rust.
    let mr = unsafe { CStr::from_ptr(sift_rs_f6_marker_join_reason(false, false)) };
    assert_eq!(mr.to_str().unwrap_or(""), "disabled");
    // SAFETY: static C string returned by Rust.
    let sr = unsafe { CStr::from_ptr(sift_rs_f6_scope_shape_reason(6)) };
    assert_eq!(
        sr.to_str().unwrap_or(""),
        "the table of keys is joined to another table"
    );
}
