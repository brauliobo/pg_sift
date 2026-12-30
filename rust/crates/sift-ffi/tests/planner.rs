#![cfg(feature = "host-pg")]

use core::ffi::CStr;
use sift_pg_base::guard::opt_slice;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

use sift_pg_agg_plan::plan::abi::ir::SiftRsPgCostParams;
use sift_pg_agg_plan::plan::cost::pricing::{
    SiftRsF6AggScanCostArgs, SiftRsF6GroupSpillCostArgs, sift_rs_f6_agg_scan_cost, sift_rs_f6_block_share,
    sift_rs_f6_card_modulo_groups, sift_rs_f6_card_mstats_pg_fresh, sift_rs_f6_card_real_pred_bound,
    sift_rs_f6_card_rel_should_apply, sift_rs_f6_card_shape_prune_factor, sift_rs_f6_clause_share,
    sift_rs_f6_dim_size_exceeds_fact, sift_rs_f6_group_spill_cost, sift_rs_f6_in_test_ops, sift_rs_f6_key_pg_ndv,
    sift_rs_f6_key_skew, sift_rs_f6_key_top_excess, sift_rs_f6_lookup_keys_guess, sift_rs_f6_lookups_guess,
    sift_rs_f6_parts_open_cost, sift_rs_f6_preagg_scale, sift_rs_f6_tid_share, sift_rs_f6_two_shared_savings,
};
use sift_pg_agg_plan::plan::cte::decisions::{sift_rs_f6_marker_join_reason, sift_rs_f6_scope_shape_reason};
use sift_pg_agg_plan::plan::hybrid::sel::{SiftGranuleSelC, SiftGranuleSelComposeArgs, sift_granule_sel_compose};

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
        sift_rs_f6_lookups_guess(opt_slice(atts.as_ptr(), 3), opt_slice(per_dim.as_ptr(), 3), 3, 1000.0, 10.0)
    };
    assert!((comb - 15.0).abs() < 1e-9);

    assert!(sift_rs_f6_clause_share(0.1, 1.0, 8192.0) < 0.11);
    let mins = [1u64 << 16, 10u64 << 16];
    let maxs = [5u64 << 16, 20u64 << 16];
    // SAFETY: both slices have 2 elements.
    let ts =
        unsafe { sift_rs_f6_tid_share(opt_slice(mins.as_ptr(), 2), opt_slice(maxs.as_ptr(), 2), 2, 2 << 16, 4 << 16) };
    assert!((ts - 0.5).abs() < 1e-9);
    assert!(sift_rs_f6_block_share(100.0, 0, 10 << 16, false, 8192.0) > 0.0);
    assert!((sift_rs_f6_in_test_ops(16.0, true, 0, 1000, 0.1, 10.0) - 1.0).abs() < 1e-9);
    assert!(sift_rs_f6_parts_open_cost(10.0, 4.0, 100_000.0, 8192.0, 0.0025) > 10.0);
    assert!((sift_rs_f6_preagg_scale(0.5, 100.0, 1000.0) - 0.55).abs() < 1e-9);
    assert!(sift_rs_f6_dim_size_exceeds_fact(500.0, 50_000.0, 100.0, 10_000.0, true));

    let mut adj = 0u8;
    let mut bnd = 0i64;
    let mut flp = true;
    // SAFETY: stack out pointers are valid.
    let ok = unsafe { sift_rs_f6_card_real_pred_bound(2.5, 1, false, &mut adj, &mut bnd, &mut flp) };
    assert!(ok && adj == 2 && bnd == 2 && !flp);
    assert!(sift_rs_f6_card_rel_should_apply(0.9, false, 10_000.0, 1, 1000.0, 100.0));
    assert!(!sift_rs_f6_card_rel_should_apply(0.9, false, 10_000.0, 1, 1000.0, 1000.0));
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
}

#[test]
fn cte_gsets_scope_star_unnest_ffi_parity() {
    // SAFETY: static C strings returned by Rust.
    let mr = unsafe { CStr::from_ptr(sift_rs_f6_marker_join_reason(false, false)) };
    assert_eq!(mr.to_str().unwrap_or(""), "disabled");
    // SAFETY: static C string returned by Rust.
    let sr = unsafe { CStr::from_ptr(sift_rs_f6_scope_shape_reason(6)) };
    assert_eq!(sr.to_str().unwrap_or(""), "the table of keys is joined to another table");
}
