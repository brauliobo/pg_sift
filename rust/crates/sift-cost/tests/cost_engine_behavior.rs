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

#[test]
fn hybrid_chooser_gates_budgets_probe_and_host() {
    use sift_cost::{HybridCosts, HybridHost, hybrid_beats};

    let base = |sel_col, sel_bm25, col_granules, limit, has_col_quals, covered, heap_fetch| HybridEst {
        host: HybridHost::Col,
        rows: 1e7,
        granules: 1220.0,
        col_granules,
        heap_fetch,
        row_fetch: heap_fetch,
        sel_col,
        sel_bm25,
        postings: 0.0,
        limit,
        hit_budget: 0.0,
        ranked: limit > 0.0,
        has_col_quals,
        covered,
        sel_acl: 1.0,
        has_residual: false,
        agg_mode: false,
        reads_score: false,
        probeable: false,
        probe_rows: 0.0,
        bm25_dict_cost: 0.0,
        allvisfrac: 1.0,
        heap_blocks: 0.0,
        wide_scan: false,
    };

    let d = hybrid_choose(&base(1e-4, 0.3, 12.0, 10.0, true, true, 1.0));
    assert_eq!(d.dir, HybridDir::ColToBm25);
    assert!(d.costs.col_to_bm25 < d.costs.bm25_to_col && d.costs.col_to_bm25 < d.costs.standard);

    let d = hybrid_choose(&base(0.2, 1e-4, 1220.0, 0.0, true, true, 64.0));
    assert_eq!(d.dir, HybridDir::Bm25ToCol);
    assert!(d.costs.bm25_to_col < d.costs.col_to_bm25 && d.costs.bm25_to_col < d.costs.standard);

    let d = hybrid_choose(&base(1.0, 1e-5, 1220.0, 0.0, false, true, 0.01));
    assert_eq!(d.dir, HybridDir::None);
    assert_eq!(d.costs.col_to_bm25, f64::MAX);
    assert!(d.costs.bm25_to_col >= d.costs.standard);

    let d = hybrid_choose(&base(1.0, 1e-3, 1220.0, 0.0, false, false, 1.0));
    assert_eq!(d.dir, HybridDir::None);
    assert_eq!((d.costs.col_to_bm25, d.costs.bm25_to_col), (f64::MAX, f64::MAX));

    let mut e = base(1.0, 1e-3, 1220.0, 0.0, false, true, 16.0);
    assert_eq!(hybrid_choose(&e).dir, HybridDir::None);
    e.agg_mode = true;
    e.allvisfrac = 1.0;
    e.reads_score = true;
    let d = hybrid_choose(&e);
    assert_eq!(d.dir, HybridDir::Bm25ToCol);
    assert_eq!(d.costs.col_to_bm25, f64::MAX);
    e.hit_budget = 1e4 * 64.0 - 1.0;
    assert_eq!(hybrid_choose(&e).costs.bm25_to_col, f64::MAX);

    let mut e = base(0.2, 1e-4, 1220.0, 0.0, true, true, 64.0);
    e.reads_score = true;
    e.hit_budget = 1e3 * 64.0 - 1.0;
    let d = hybrid_choose(&e);
    assert_ne!(d.dir, HybridDir::Bm25ToCol);
    assert_eq!(d.costs.bm25_to_col, f64::MAX);
    e.limit = 10.0;
    e.ranked = true;
    let d = hybrid_choose(&e);
    assert!(d.dir != HybridDir::None || d.costs.bm25_to_col < f64::MAX);

    let mut e = base(0.1, 0.05, 25.0, 0.0, true, true, 0.135);
    e.rows = 2e5;
    e.granules = 25.0;
    e.reads_score = true;
    e.hit_budget = 262_144.0;
    let d = hybrid_choose(&e);
    assert_eq!(d.dir, HybridDir::ColToBm25);
    assert_eq!(d.costs.bm25_to_col, f64::MAX);
    e.hit_budget = 0.0;
    let d = hybrid_choose(&e);
    assert!(d.dir != HybridDir::None && d.costs.bm25_to_col < f64::MAX);

    let mut e = base(2e-5, 0.5, 2.0, 10.0, true, true, 1.0);
    e.host = HybridHost::Table;
    let d = hybrid_choose(&e);
    assert_eq!(d.dir, HybridDir::ColToBm25);
    assert!(d.costs.col_to_bm25 < d.costs.bm25_to_col);

    let mut e = base(4e-6, 0.5, 3.0, 0.0, true, true, 0.01);
    e.agg_mode = true;
    e.reads_score = true;
    assert_eq!(hybrid_choose(&e).dir, HybridDir::ColToBm25);
    e.probeable = true;
    e.probe_rows = 40.0;
    let d = hybrid_choose(&e);
    assert_eq!(d.dir, HybridDir::None);
    assert!(d.costs.standard < 100.0 && d.costs.standard < d.costs.col_to_bm25 + 8.0);
    e.probe_rows = 1e6;
    let d = hybrid_choose(&e);
    assert_eq!(d.dir, HybridDir::ColToBm25);
    assert!(d.costs.standard > d.costs.col_to_bm25);

    assert!(hybrid_beats(0.0, &HybridCosts { col_to_bm25: f64::MAX, bm25_to_col: f64::MAX, standard: 100.0 }));
    assert!(hybrid_beats(3.5, &HybridCosts { col_to_bm25: f64::MAX, bm25_to_col: f64::MAX, standard: 4.0 }));
    assert!(!hybrid_beats(3.7, &HybridCosts { col_to_bm25: f64::MAX, bm25_to_col: f64::MAX, standard: 4.0 }));
}
