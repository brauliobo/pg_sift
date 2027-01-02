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

#[derive(Clone, Copy)]
struct SimOp {
    pass: f64,
    ns: f64,
}

fn build_pipe() -> CAdaptivePipeline {
    let mut p = CAdaptivePipeline::default();
    p.init();
    p.add(0, 0, SPSTAGE_SKIP_INDEX, 0);
    p.add(1, 1, 2, 0);
    p.add(2, 2, 4, 0);
    p.add(3, 3, 1, 0);
    p.add(4, 4, 3, 1);
    p.start();
    p
}

fn run_granule(p: &mut CAdaptivePipeline, sim: &[SimOp; 5]) -> (usize, bool) {
    let order: Vec<u16> = p.active_order().to_vec();
    let mut rows = 2048.0f64;
    let mut seen_group = 0u8;
    let mut bad = 0usize;
    for slot in order {
        let op = p.ops[slot as usize];
        let (r_in, r_out) = (rows as u32, (rows * sim[slot as usize].pass) as u32);
        if op.stage != SPSTAGE_SKIP_INDEX {
            if op.barrier_group < seen_group {
                bad += 1;
            }
            seen_group = op.barrier_group;
        }
        p.record(slot, r_in, r_out, sim[slot as usize].ns * f64::from(r_in), 0.0);
        rows = f64::from(r_out);
    }
    (bad, rows >= 1.0)
}

fn run_granules(p: &mut CAdaptivePipeline, sim: &[SimOp; 5], count: usize) -> usize {
    let mut bad = 0;
    for _ in 0..count {
        let (b, survived) = run_granule(p, sim);
        bad += b;
        p.granule_done(survived);
    }
    bad
}

#[test]
fn adaptive_pipeline_respects_barriers_hysteresis_drift_and_exploration() {
    let sim = [
        SimOp { pass: 0.9, ns: 2.0 },
        SimOp { pass: 0.9, ns: 40.0 },
        SimOp { pass: 0.02, ns: 8.0 },
        SimOp { pass: 0.95, ns: 12.0 },
        SimOp { pass: 0.01, ns: 1.0 },
    ];
    let near = [
        SimOp { pass: 0.9, ns: 2.0 },
        SimOp { pass: 0.5, ns: 10.0 },
        SimOp { pass: 0.5, ns: 10.5 },
        SimOp { pass: 0.5, ns: 11.0 },
        SimOp { pass: 0.5, ns: 1.0 },
    ];
    let drift = [
        SimOp { pass: 0.9, ns: 2.0 },
        SimOp { pass: 0.02, ns: 8.0 },
        SimOp { pass: 0.9, ns: 40.0 },
        SimOp { pass: 0.95, ns: 12.0 },
        SimOp { pass: 0.5, ns: 1.0 },
    ];

    let mut p = build_pipe();
    assert_eq!(run_granules(&mut p, &sim, 200), 0);
    assert_eq!((p.order[0], p.order[1], p.order[4], p.reorders), (0, 2, 4, 1));

    let mut p = build_pipe();
    assert_eq!(run_granules(&mut p, &near, 400), 0);
    assert_eq!(p.reorders, 0);

    let mut p = build_pipe();
    assert_eq!(run_granules(&mut p, &drift, 100) + run_granules(&mut p, &sim, 300), 0);
    assert_eq!(p.order[1], 2);

    let mut p = build_pipe();
    let mut explored = false;
    for _ in 0..(2 * SIFT_APIPE_EXPLORE_GRAN + 1) {
        let (bad, survived) = run_granule(&mut p, &sim);
        assert_eq!(bad, 0);
        p.granule_done(survived);
        explored |= p.active_order()[1] != p.order[1];
    }
    assert!(explored);

    let mut p = build_pipe();
    for _ in 0..30 {
        p.granule_done(false);
    }
    assert!(!p.is_dense());
}
