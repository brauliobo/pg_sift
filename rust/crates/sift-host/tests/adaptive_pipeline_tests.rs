use sift_host::adaptive_pipeline::{
    CAdaptivePipeline, SIFT_APIPE_EXPLORE_GRAN, SIFT_APIPE_WARMUP_GRAN, SPSTAGE_SKIP_INDEX,
};

#[test]
fn adaptive_pipeline_orders_skip_index_before_scan_and_reorders_by_selectivity() {
    let mut p = CAdaptivePipeline::default();
    p.init();
    assert!(p.is_dense());

    // Add an expensive scan op, a cheap selective scan op, and a skip-index op.
    let s_slow = p.add(10, 1, 2, 0);
    let s_fast = p.add(20, 2, 2, 0);
    let s_skip = p.add(30, 3, SPSTAGE_SKIP_INDEX, 0);
    p.start();

    // Skip index must always precede non-skip ops in the initial order.
    assert_eq!(p.active_order(), &[s_skip, s_slow, s_fast]);

    // Feed observations: s_slow passes 95% of rows (expensive), s_fast passes 5% (very selective).
    for _ in 0..SIFT_APIPE_WARMUP_GRAN {
        p.record(s_slow, 1000, 950, 20_000.0, 0.0);
        p.record(s_fast, 1000, 50, 2_000.0, 0.0);
        p.granule_done(true);
    }

    // After warmup, s_fast should have swapped ahead of s_slow while s_skip stays first.
    assert_eq!(p.active_order(), &[s_skip, s_fast, s_slow]);
    assert!(p.reorders >= 1);
}

#[test]
fn adaptive_pipeline_tracks_survival_density_and_explores() {
    let mut p = CAdaptivePipeline::default();
    p.init();
    let s0 = p.add(1, 0, 1, 0);
    let s1 = p.add(2, 1, 1, 0);
    p.start();
    assert_eq!(p.active_order(), &[s0, s1]);

    for _ in 0..SIFT_APIPE_EXPLORE_GRAN {
        p.granule_done(false);
    }
    assert!(!p.is_dense());
    assert_eq!(p.granules_seen, SIFT_APIPE_EXPLORE_GRAN);
    assert_eq!(p.next_explore_at, SIFT_APIPE_EXPLORE_GRAN * 2);
}
