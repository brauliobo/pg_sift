//! Behavioral and parity tests for `sift-cost`.

use sift_cost::{
    CTE_COST_FUZZ, CostInputs, HybridDir, HybridEst, PartitionLeafPrice, PlanCostSummary, SIFT_HYB_WIN,
    SIFT_L2_EST_BYTES, SIFT_LLC_EST_BYTES, SIFT_LLC_MISS_FACTOR, cache_miss_factor, choose_workers, estimate_cost,
    group_spill_cost, hybrid_choose, hybrid_or_cost, key_skew, lookup_keys_guess, plan_equiv_cost,
    plan_no_costlier_plain, price_partitioned_scan,
};
use sift_plan_ir::{PathCost, PgColStatIr, PgCostParams};

#[test]
fn l2_llc_cache_scaling_and_worker_selection() {
    assert!((cache_miss_factor(64.0 * 1024.0) - 1.0).abs() < 1e-9);
    assert!((cache_miss_factor(SIFT_L2_EST_BYTES) - 1.0).abs() < 1e-9);
    assert!((cache_miss_factor(SIFT_LLC_EST_BYTES) - SIFT_LLC_MISS_FACTOR).abs() < 1e-9);
    assert!((cache_miss_factor(64.0 * 1024.0 * 1024.0) - SIFT_LLC_MISS_FACTOR).abs() < 1e-9);
    let mid = cache_miss_factor(2.0 * 1024.0 * 1024.0);
    assert!(mid > 1.0 && mid < SIFT_LLC_MISS_FACTOR);

    let params = PgCostParams::default();
    let small = CostInputs { g_eff: 2.0, b_dec: 16_384.0, b_io: 8_192.0, n_groups: 10.0, ..CostInputs::default() };
    let small_choice = choose_workers(&small, &params, 0.5, false, false, 100.0, 4);
    assert_eq!(small_choice.workers, 0);

    let big = CostInputs {
        g_eff: 5_000.0,
        b_dec: 5_000.0 * 8192.0 * 24.0,
        b_io: 5_000.0 * 8192.0 * 12.0,
        n_groups: 500.0,
        f_cold: 0.5,
        ..CostInputs::default()
    };
    let serial = estimate_cost(&big, &params, 0.5, false, false, 100.0, 0);
    let par_choice = choose_workers(&big, &params, 0.5, false, false, 100.0, 4);
    assert_eq!(par_choice.workers, 4);
    assert!(par_choice.total < serial.total * 0.85);
}

#[test]
fn skew_spill_equiv_cost_range_join_star_and_hybrid_flip() {
    // Key skew: 50% hot value on 100 distinct -> skew > 25
    let skewed = PgColStatIr {
        attno: 1,
        is_default: false,
        is_unique: false,
        null_frac: 0.0,
        ndistinct: 100.0,
        correlation: 0.9,
        avg_width: 8,
        mcv_freqs: vec![0.5],
        ..PgColStatIr::default()
    };
    assert!(key_skew(&skewed) > 25.0);
    let guess = lookup_keys_guess(Some(&skewed), 4.0, false, None);
    assert!((guess - 5.0).abs() < 1e-6); // sqrt(100 * 4) / 4 = 5.0

    // Spill costing with 1.75x headroom
    let params = PgCostParams { work_mem_bytes: 64 * 1024, hash_mem_multiplier: 1.0, ..PgCostParams::default() };
    let spill_fit = group_spill_cost(1, 1, 10.0, 100_000.0, &params);
    assert_eq!(spill_fit.spill_cost, 0.0);
    let spill_over = group_spill_cost(2, 2, 10_000.0, 100_000.0, &params);
    assert!(spill_over.spill_cost > 0.0);
    assert!(spill_over.spilled_rows > 0.0);

    // plan_equiv_cost + 1.01 fuzz
    let eq_c = plan_equiv_cost(200.0, 50.0, 100.0, 1.0);
    assert!((eq_c - 150.0).abs() < 1e-9);
    let (wins, eff) = plan_no_costlier_plain(
        PathCost::new(10.0, 151.0),
        PlanCostSummary { cost: PathCost::new(10.0, 200.0), equiv_total: Some(150.0) },
        CTE_COST_FUZZ,
    );
    assert!(wins);
    assert!((eff - 150.0).abs() < 1e-9);

    // Partitioned template pricing (> 8 alike leaves)
    let leaves: Vec<PartitionLeafPrice> = (0..12)
        .map(|i| PartitionLeafPrice {
            fixed: 100.0,
            open: 100.0,
            run: 250.0 + (i as f64) * 10.0,
            emit: 10.0,
            alone: 100.0,
            rows: 10_000.0,
            tuples: 10_000.0 + (i as f64) * 500.0,
        })
        .collect();
    let pp = price_partitioned_scan(&leaves, true, None, &params);
    assert!(pp.used_template);
    assert!(pp.total > 0.0);

    // Col <-> BM25 hybrid direction flip
    let col_first_est = HybridEst {
        rows: 200_000.0,
        granules: 25.0,
        col_granules: 1.0,
        sel_col: 0.001,
        sel_bm25: 0.3,
        postings: 60_000.0,
        has_col_quals: true,
        covered: true,
        agg_mode: true,
        ..HybridEst::default()
    };
    let d_a = hybrid_choose(&col_first_est);
    assert_eq!(d_a.dir, HybridDir::ColToBm25);
    assert!(d_a.costs.col_to_bm25 < d_a.costs.standard * SIFT_HYB_WIN);

    let bm25_first_est = HybridEst {
        rows: 200_000.0,
        granules: 25.0,
        col_granules: 25.0,
        sel_col: 0.6,
        sel_bm25: 0.08,
        postings: 20_000.0,
        has_col_quals: true,
        covered: true,
        agg_mode: true,
        ..HybridEst::default()
    };
    let d_b = hybrid_choose(&bm25_first_est);
    assert_eq!(d_b.dir, HybridDir::Bm25ToCol);
    assert!(d_b.costs.bm25_to_col < d_b.costs.standard * SIFT_HYB_WIN);

    // Tiny BM25 hit set -> standard plan beats both hybrid directions
    let standard_wins = HybridEst { sel_bm25: 0.0005, postings: 200.0, ..bm25_first_est };
    assert_eq!(hybrid_choose(&standard_wins).dir, HybridDir::None);
    assert!(hybrid_or_cost(&bm25_first_est) > 0.0);
}
