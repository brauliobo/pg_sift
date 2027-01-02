#![cfg(feature = "host-pg")]

use core::ptr;
use sift_cost::{card_real_pred_bound, key_top_excess, lookup_keys_guess};
use sift_pg_agg_abi::core_expr_str::{CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::core_vexpr_kern::CVexprFail;
use sift_pg_agg_abi::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec, CSiftVecParts, SVEC_I64};
use sift_pg_agg_plan::plan::expr::{compile, numeric, vector};
use sift_pg_base::zero::FromZeros;
mod common;
use sift_plan_ir::PgColStatIr;

use sift_pg_agg_plan::plan::abi::ir::SiftRsPgCostParams;
use sift_pg_agg_plan::plan::cost::pricing::{
    SiftRsF6AggScanCostArgs, SiftRsF6GroupSpillCostArgs, sift_rs_f6_agg_scan_cost, sift_rs_f6_block_share,
    sift_rs_f6_card_modulo_groups, sift_rs_f6_card_mstats_pg_fresh, sift_rs_f6_card_rel_should_apply,
    sift_rs_f6_card_shape_prune_factor, sift_rs_f6_clause_share, sift_rs_f6_dim_size_exceeds_fact,
    sift_rs_f6_group_spill_cost, sift_rs_f6_in_test_ops, sift_rs_f6_key_pg_ndv, sift_rs_f6_key_skew,
    sift_rs_f6_lookups_guess, sift_rs_f6_parts_open_cost, sift_rs_f6_preagg_scale, sift_rs_f6_tid_share,
    sift_rs_f6_two_shared_savings,
};
use sift_pg_agg_plan::plan::cte::decisions::{sift_rs_f6_marker_join_reason, sift_rs_f6_scope_shape_reason};
use sift_pg_agg_plan::plan::hybrid::sel::{SiftGranuleSelComposeArgs, sift_granule_sel_compose};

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
    let sav = sift_rs_f6_two_shared_savings(&owns);
    assert!((sav - 225.0).abs() < 1e-9);

    let mcv = [0.4f32, 0.2f32];
    // SAFETY: `mcv` has 2 valid elements.
    let skew = sift_rs_f6_key_skew(100.0, 0.0, &mcv);
    assert!(skew > 1.0);
    let stat = PgColStatIr { ndistinct: 100.0, mcv_freqs: vec![0.4, 0.2], ..PgColStatIr::default() };
    assert!(key_top_excess(&stat, 2.0, 0.02) > 0.5);
    assert!(key_top_excess(&PgColStatIr { mcv_freqs: Vec::new(), ..stat }, 2.0, 0.02).abs() < 1e-9);

    let stat = PgColStatIr { ndistinct: 10_000.0, ..PgColStatIr::default() };
    let g = lookup_keys_guess(Some(&stat), 10.0, false, None);
    assert!(g > 1.0);
    let atts = [1i16, 1i16, 2i16];
    let per_dim = [2.0, 5.0, 3.0];
    let comb = sift_rs_f6_lookups_guess(&atts, &per_dim, 3, 1000.0, 10.0);
    assert!((comb - 15.0).abs() < 1e-9);

    assert!(sift_rs_f6_clause_share(0.1, 1.0, 8192.0) < 0.11);
    let mins = [1u64 << 16, 10u64 << 16];
    let maxs = [5u64 << 16, 20u64 << 16];
    let ts = sift_rs_f6_tid_share(&mins, &maxs, 2, 2 << 16, 4 << 16);
    assert!((ts - 0.5).abs() < 1e-9);
    assert!(sift_rs_f6_block_share(100.0, 0, 10 << 16, false, 8192.0) > 0.0);
    assert!((sift_rs_f6_in_test_ops(16.0, true, 0, 1000, 0.1, 10.0) - 1.0).abs() < 1e-9);
    assert!(sift_rs_f6_parts_open_cost(10.0, 4.0, 100_000.0, 8192.0, 0.0025) > 10.0);
    assert!((sift_rs_f6_preagg_scale(0.5, 100.0, 1000.0) - 0.55).abs() < 1e-9);
    assert!(sift_rs_f6_dim_size_exceeds_fact(500.0, 50_000.0, 100.0, 10_000.0, true));

    assert_eq!(card_real_pred_bound(2.5, 1, false), Some((2, 2, false)));
    assert!(sift_rs_f6_card_rel_should_apply(0.9, false, 10_000.0, 1, 1000.0, 100.0));
    assert!(!sift_rs_f6_card_rel_should_apply(0.9, false, 10_000.0, 1, 1000.0, 1000.0));
    assert!((sift_rs_f6_card_shape_prune_factor(0.1, 0.05, 100.0) - 0.15).abs() < 1e-9);
    assert!((sift_rs_f6_card_modulo_groups(100.0, 1000.0, true, 0, 4) - 4.0).abs() < 1e-9);
    let d_est = [100.0, 200.0];
    let pg_est = [110.0, 190.0];
    assert!(sift_rs_f6_card_mstats_pg_fresh(10_000.0, 10_000, &d_est, &pg_est, 2));
}

#[test]
fn granule_sel_and_rules_ffi_parity() {
    let live = [0b1011u64];
    let scope = [0b1111u64];
    let mut out_live = [0u64];
    let sel = sift_granule_sel_compose(SiftGranuleSelComposeArgs {
        nrows: 64,
        live: Some(&live),
        maybe: None,
        scope_mask: Some(&scope),
        text_mask: None,
        snapshot_exact: true,
        derived_ok: true,
        out_live: Some(&mut out_live),
    });
    assert_eq!(sel.kind, 2); // SPARSE_SELECTED
    assert_eq!(sel.nselected, 3);
    assert_eq!(&sel.offsets[..3], &[0, 1, 3]);
    assert_eq!(out_live[0], 0b1011);
}

#[test]
fn cte_gsets_scope_star_unnest_ffi_parity() {
    // SAFETY: static C strings returned by Rust.
    let mr = sift_rs_f6_marker_join_reason(false, false);
    assert_eq!(mr.to_str().unwrap_or(""), "disabled");
    // SAFETY: static C string returned by Rust.
    let sr = sift_rs_f6_scope_shape_reason(6);
    assert_eq!(sr.to_str().unwrap_or(""), "the table of keys is joined to another table");
}

fn misaligned_output(storage: &mut [u64; 5]) -> CSiftVxOut {
    CSiftVxOut {
        vec: CSiftVec::empty_typed(SVEC_I64),
        data: storage.as_mut_ptr().cast::<u8>().wrapping_add(1),
        valid: [0; sift_vec::VEC_WORDS],
        nan: [0; sift_vec::VEC_WORDS],
    }
}

#[test]
fn numeric_rejects_invalid_output() {
    let mut storage = [0u64; 5];
    let mut out = misaligned_output(&mut storage);
    let mut sel = CSiftBatchSel::new_zeroed();
    sel.n_raw = 1;
    let dr = CSiftAggDerive::new_zeroed();
    // SAFETY: no active rows or operands, so no lane of the output buffer is accessed.
    let result = unsafe { numeric::sift_rs_vn_derive(&dr, &[], None, 0, &sel, &mut out) };
    assert!(result.is_err());
    assert_eq!(out.vec.ty(), SVEC_I64);
}

#[test]
fn eval_rejects_invalid_output() {
    let mut storage = [0u64; 5];
    let mut out = misaligned_output(&mut storage);
    let mut sel = CSiftBatchSel::new_zeroed();
    sel.n_raw = 1;
    // SAFETY: the zeroed C expression has no native result, pointers or active arguments.
    let expr: CSiftAggPgExpr = unsafe { common::zeroed() };
    assert!(compile::pgexpr_derive_end(&expr, &sel, true, &mut out).is_err());
    assert_eq!(out.vec.ty(), SVEC_I64);
}

#[test]
fn vector_rejects_invalid_bitmap() {
    let mut lane = 42i64;
    let mut words = [0u64; 2];
    let buf = words.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
    let fail = CVexprFail { row: 0, kind: 0, at: 0, host: ptr::null_mut() };
    // SAFETY: the one-row vector borrows lane. Zero rows request no bitmap reads or writes.
    unsafe {
        let mut v = CSiftVec::from_parts(CSiftVecParts {
            data: ptr::from_mut(&mut lane).cast(),
            len: 1,
            r#type: SVEC_I64,
            all_valid: true,
            dense: true,
            ..CSiftVecParts::default()
        })
        .expect("valid source");
        let invalid = CSiftVecParts { valid: buf, all_valid: false, ..v.parts() };
        assert!(vector::sift_rs_vx_drop_dead(&mut v, invalid, &fail, 0).is_err());
        assert!(v.all_valid);
        let valid = CSiftVecParts { valid: words.as_mut_ptr(), ..invalid };
        vector::sift_rs_vx_drop_dead(&mut v, valid, &CVexprFail { row: 1, ..fail }, 1).expect("live row");
        assert_eq!(words[0], 1);
        vector::sift_rs_vx_drop_dead(&mut v, valid, &fail, 1).expect("in-place mask");
        assert_eq!(words[0], 0);
        assert_eq!(lane, 42);
    }
}

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

// A non-native expression never consults the PostgreSQL type catalog.
#[unsafe(no_mangle)]
extern "C" fn sift_ast_base_type(_id: u32, _out: *mut u64, _err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus {
    std::process::abort()
}
