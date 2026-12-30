use core::ffi::c_int;

use crate::plan::consts::{
    SIFT_PAR_MIN_GRANULES_PER_W_COST as SIFT_PAR_MIN_GRANULES_PER_W,
    SIFT_RADIX_MAX_WORKERS_INT as SIFT_RADIX_MAX_WORKERS,
};

pub use sift_cost::par_path_cost::{
    SiftRsParParallelMsArgs, SiftRsParPickWorkersArgs, sift_rs_par_gather_rows,
    sift_rs_par_parallel_ms, sift_rs_par_participants, sift_rs_par_threads_share,
    sift_rs_par_total_cost,
};

pub fn sift_rs_par_pick_workers(args: SiftRsParPickWorkersArgs) -> c_int {
    sift_cost::par_path_cost::sift_rs_par_pick_workers_with_cap(args, SIFT_RADIX_MAX_WORKERS)
}

pub fn sift_rs_par_granule_worker_budget(
    rel_parallel_workers: c_int,
    rows: f64,
    per_granule: f64,
    granule_rows_const: f64,
    rel_tuples: f64,
    par_setup_cost: f64,
    leader_participation: bool,
) -> f64 {
    sift_cost::par_path_cost::sift_rs_par_granule_worker_budget_with_min(
        rel_parallel_workers,
        rows,
        per_granule,
        granule_rows_const,
        rel_tuples,
        par_setup_cost,
        leader_participation,
        SIFT_PAR_MIN_GRANULES_PER_W,
    )
}
