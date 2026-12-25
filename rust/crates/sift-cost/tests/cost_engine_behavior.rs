//! Behavioral and parity tests for `sift-cost`.

use sift_cost::{
    CARD_TRUST_THRESHOLD, CSTAT_HAS_HIST, CSTAT_HAS_MCV, CSTAT_HAS_MSTATS, CSTAT_HAS_NDV,
    CSTAT_HAS_RANGE, CTE_COST_FUZZ, CardJoint, CardMcv, CardPartition, CardPred, CardPredKind,
    CardQuery, CardScopeRoot, CardStatsView, CardZone, ColCardStats, CostInputs, HybridDir,
    HybridEst, PartitionLeafPrice, PeriodRange, PlanCostSummary, SIFT_HYB_WIN, SIFT_L2_EST_BYTES,
    SIFT_LLC_EST_BYTES, SIFT_LLC_MISS_FACTOR, SampleGranule, StarColClass, StarDimCostInput,
    StarJoinMode, StarShape, cache_miss_factor, card_estimate, card_mean, card_ndv, card_ndv_multi,
    card_scope_rows, choose_workers, estimate_cost, group_spill_cost, hybrid_choose,
    hybrid_or_cost, key_skew, lookup_keys_guess, plan_equiv_cost, plan_no_costlier_plain,
    price_partitioned_scan, range_join_period_selectivity, should_trust_estimate, star_pass_cost,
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
    let small = CostInputs {
        g_eff: 2.0,
        b_dec: 16_384.0,
        b_io: 8_192.0,
        n_groups: 10.0,
        ..CostInputs::default()
    };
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
fn card_est_four_step_pipeline_and_confidence_gating() {
    let col0 = ColCardStats {
        col: 0,
        flags: CSTAT_HAS_RANGE | CSTAT_HAS_NDV | CSTAT_HAS_HIST | CSTAT_HAS_MCV | CSTAT_HAS_MSTATS,
        total_rows: 100_000,
        null_rows: 0,
        ndv_est: 1000.0,
        avg_comp_bytes_row: 4.0,
        avg_dec_bytes_row: 8.0,
        min_i64: 0,
        max_i64: 999,
        hist_bounds: (0..=16).map(|i| (i * 62).min(999)).collect(),
        mcvs: vec![CardMcv {
            val_or_hash: 42,
            freq: 0.25,
            flags: 0,
        }],
        ..ColCardStats::default()
    };
    let col1 = ColCardStats {
        col: 1,
        flags: CSTAT_HAS_RANGE | CSTAT_HAS_NDV | CSTAT_HAS_MSTATS,
        total_rows: 100_000,
        null_rows: 0,
        ndv_est: 10.0,
        avg_comp_bytes_row: 4.0,
        avg_dec_bytes_row: 8.0,
        min_i64: 0,
        max_i64: 9,
        ..ColCardStats::default()
    };

    // 4 partitions spanning [0..249], [250..499], [500..749], [750..999]
    let parts = vec![
        CardPartition {
            rows: 25_000,
            lo: 0,
            hi: 249,
        },
        CardPartition {
            rows: 25_000,
            lo: 250,
            hi: 499,
        },
        CardPartition {
            rows: 25_000,
            lo: 500,
            hi: 749,
        },
        CardPartition {
            rows: 25_000,
            lo: 750,
            hi: 999,
        },
    ];
    let sample = vec![
        SampleGranule {
            part_idx: 0,
            nrows: 8192,
            weight: 1.0,
            tid_min: 0,
            tid_max: 0,
        },
        SampleGranule {
            part_idx: 1,
            nrows: 8192,
            weight: 1.0,
            tid_min: 0,
            tid_max: 0,
        },
        SampleGranule {
            part_idx: 2,
            nrows: 8192,
            weight: 1.0,
            tid_min: 0,
            tid_max: 0,
        },
        SampleGranule {
            part_idx: 3,
            nrows: 8192,
            weight: 1.0,
            tid_min: 0,
            tid_max: 0,
        },
    ];
    let sample_zones = vec![
        // col 0 zones
        CardZone {
            min: 0,
            max: 249,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 250,
            max: 499,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 500,
            max: 749,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 750,
            max: 999,
            nnull: 0,
            flags: 0,
        },
        // col 1 zones
        CardZone {
            min: 0,
            max: 9,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 0,
            max: 9,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 0,
            max: 9,
            nnull: 0,
            flags: 0,
        },
        CardZone {
            min: 0,
            max: 9,
            nnull: 0,
            flags: 0,
        },
    ];

    let view = CardStatsView {
        total_live_rows: 100_000,
        total_granules: 16,
        total_bytes: 1_600_000,
        nfiles: 4,
        has_l0: false,
        rows_from_pg: false,
        cols: vec![col0.clone(), col1],
        parts,
        sample,
        sample_zones,
        scope: vec![
            CardScopeRoot {
                key: 1,
                nrows: 1_200,
            },
            CardScopeRoot {
                key: 2,
                nrows: 3_400,
            },
        ],
        scope_total_rows: 4_600,
        joints: vec![CardJoint {
            col_a: 0,
            col_b: 1,
            ndv_est: 1_000.0,
        }],
    };

    // 1. MCV hit on col 0 = 42 with partition window [0..249]
    let q_mcv = CardQuery {
        preds: vec![CardPred {
            kind: CardPredKind::Eq,
            col: 0,
            vals: vec![42],
            ..CardPred::default()
        }],
        has_window: true,
        win_lo: 0,
        win_hi: 249,
        ..CardQuery::default()
    };
    let est = card_estimate(&view, &q_mcv);
    assert!(est.confidence >= CARD_TRUST_THRESHOLD);
    assert!(should_trust_estimate(&est, false, false));
    assert!(!should_trust_estimate(&est, true, false));
    assert!(est.est_rows > 1_000.0 && est.est_rows <= 25_000.0);
    assert!(est.g_eff <= 4.1);

    // 2. Out-of-range exact zero
    let q_zero = CardQuery {
        preds: vec![CardPred {
            kind: CardPredKind::Eq,
            col: 0,
            vals: vec![5000],
            ..CardPred::default()
        }],
        ..CardQuery::default()
    };
    let est_zero = card_estimate(&view, &q_zero);
    assert!(est_zero.exact_zero);
    assert_eq!(est_zero.est_rows, 1.0);

    // 3. Unknown column falls below 0.5 confidence trust threshold
    let q_low = CardQuery {
        preds: vec![CardPred {
            kind: CardPredKind::Eq,
            col: 99,
            vals: vec![7],
            ..CardPred::default()
        }],
        ..CardQuery::default()
    };
    let est_low = card_estimate(&view, &q_low);
    assert!(est_low.confidence < CARD_TRUST_THRESHOLD);
    assert!(!should_trust_estimate(&est_low, false, false));

    // 4. Mean, Yao NDV, multi-key damping, and exact scope root rows
    let Some(mean) = card_mean(&col0) else {
        panic!("expected mean");
    };
    assert!(mean > 400.0 && mean < 600.0);
    let yao = card_ndv(1000.0, 100_000.0, 1_000.0);
    assert!(yao > 600.0 && yao < 660.0);
    let multi = card_ndv_multi(&[100.0, 16.0], 50_000.0, 0.0);
    assert!((multi - 100.0 * 16.0_f64.powf(0.75)).abs() < 1e-6);
    assert_eq!(card_scope_rows(&view, &[1, 2]), (4_600.0, true));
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
    let params = PgCostParams {
        work_mem_bytes: 64 * 1024,
        hash_mem_multiplier: 1.0,
        ..PgCostParams::default()
    };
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
        PlanCostSummary {
            cost: PathCost::new(10.0, 200.0),
            equiv_total: Some(150.0),
        },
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

    // Range-join period selectivity
    let date_stats = ColCardStats {
        col: 0,
        flags: CSTAT_HAS_RANGE,
        total_rows: 100_000,
        min_i64: 0,
        max_i64: 99,
        ..ColCardStats::default()
    };
    let periods = [PeriodRange::closed(0, 24), PeriodRange::closed(50, 74)];
    let sel_plain = range_join_period_selectivity(&date_stats, &periods, 1.0, false);
    assert!((sel_plain - 0.25).abs() < 0.01);
    let sel_implied = range_join_period_selectivity(&date_stats, &periods, 0.5, true);
    assert!((sel_implied - 0.5).abs() < 0.01);

    // Star pass cost (dense dim vs hash dim)
    let star_dim = StarDimCostInput {
        shape: StarShape {
            mode: StarJoinMode::Inner,
            key_classes: vec![StarColClass::Int],
            pay_classes: vec![StarColClass::Int],
            pay_widths: vec![8],
            budget_bytes: 16 * 1024 * 1024,
            has_residual_on: false,
        },
        rows: 500.0,
        width: 16.0,
        span: Some(1000.0),
        child_cost: 20.0,
    };
    let Some(star_res) = star_pass_cost(&[star_dim], 100_000.0, 500.0, &params) else {
        panic!("expected valid star pass result");
    };
    assert_eq!(star_res.total_passes, 1);
    assert!(star_res.probe_cost > 0.0);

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
    let standard_wins = HybridEst {
        sel_bm25: 0.0005,
        postings: 200.0,
        ..bm25_first_est
    };
    assert_eq!(hybrid_choose(&standard_wins).dir, HybridDir::None);
    assert!(hybrid_or_cost(&bm25_first_est) > 0.0);
}
