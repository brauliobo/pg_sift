use sift_cost::abi_inputs::SiftCostInputs;
use sift_cost::model::CostInputs;
use sift_cost::par_path_cost::{
    SiftRsParParallelMsArgs, SiftRsParPickWorkersArgs, sift_rs_par_gather_rows,
    sift_rs_par_granule_worker_budget_with_min, sift_rs_par_parallel_ms, sift_rs_par_participants,
    sift_rs_par_pick_workers_with_cap, sift_rs_par_threads_share, sift_rs_par_total_cost,
};

#[test]
fn par_participants_and_gather_rows() {
    assert!((sift_rs_par_participants(0, true) - 1.0).abs() < 1e-9);
    assert!((sift_rs_par_participants(2, false) - 2.0).abs() < 1e-9);
    assert!((sift_rs_par_participants(2, true) - 2.4).abs() < 1e-9);
    assert!((sift_rs_par_gather_rows(1000.0, 10, 3) - 40.0).abs() < 1e-9);
    assert!((sift_rs_par_gather_rows(20.0, 10, 3) - 20.0).abs() < 1e-9);
    assert!((sift_rs_par_gather_rows(500.0, 0, 3) - 500.0).abs() < 1e-9);
}

#[test]
fn par_pick_workers_and_total_cost() {
    let w = sift_rs_par_pick_workers_with_cap(
        SiftRsParPickWorkersArgs {
            serial_ms: 400.0,
            scan_ms: 350.0,
            rows: 500_000.0,
            groups_raw: 100.0,
            pairs: 0.0,
            nkeys: 1,
            values: false,
            max_by_granules: 8,
            par_setup_cost: 1000.0,
            par_tuple_cost: 0.1,
        },
        256,
    );
    assert!(w > 0 && w <= 8);
    let par_ms = sift_rs_par_parallel_ms(SiftRsParParallelMsArgs {
        scan_ms: 350.0,
        rows: 500_000.0,
        groups_raw: 100.0,
        pairs: 0.0,
        nkeys: 1,
        values: false,
        nworkers: w,
        par_setup_cost: 1000.0,
        par_tuple_cost: 0.1,
    });
    assert!(par_ms < 400.0);
    let total = sift_rs_par_total_cost(1000.0, 100.0, 400.0, par_ms, false);
    assert!(total > 100.0 && total < 1000.0);
    let forced = sift_rs_par_total_cost(1000.0, 100.0, 100.0, 99.0, true);
    assert!((forced - (900.0 * 0.78 + 100.0)).abs() < 1e-6);
    assert!(sift_rs_par_threads_share(80.0, 100.0, 4) < 1.0);
    assert!(
        (sift_rs_par_granule_worker_budget_with_min(
            4, 1000.0, 100.0, 8192.0, 10_000.0, 1000.0, true, 2.0
        ) - 4.0)
            .abs()
            < 1e-9
    );
    let ci: CostInputs = SiftCostInputs {
        g_eff: 10.0,
        n_groups: 42.0,
        ..SiftCostInputs::default()
    }
    .into();
    assert!((ci.g_eff - 10.0).abs() < 1e-9);
    assert!((ci.n_groups - 42.0).abs() < 1e-9);
}
