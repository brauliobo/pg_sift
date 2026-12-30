//! Parallel aggregate path cost model (worker count selection, gather rows,
//! granule worker budgets, and total cost scaling).

use core::ffi::c_int;

const PAR_LAUNCH_MS: f64 = 17.0;
const PAR_PER_WORKER_MS: f64 = 1.0;
const PAR_MIN_GAIN: f64 = 0.78;
const PAR_COLD_GROUPS: f64 = 400_000.0;
const PAR_RECORD_NS: f64 = 250.0;
const PAR_COLD_RECORD_NS: f64 = 400.0;
const PAR_VALUE_NS: f64 = 60.0;
const PAR_PAIR_NS: f64 = 40.0;
const SIFT_PAR_EFFICIENCY: f64 = 0.85;
const DEFAULT_PARALLEL_SETUP_COST: f64 = 1000.0;
const DEFAULT_PARALLEL_TUPLE_COST: f64 = 0.1;

pub fn sift_rs_par_participants(nworkers: c_int, leader_participation: bool) -> f64 {
    let nw = f64::from(nworkers);
    let leader = if leader_participation {
        (1.0 - 0.3 * nw).max(0.0)
    } else {
        0.0
    };
    (nw + leader).max(1.0)
}

#[derive(Debug)]
pub struct SiftRsParParallelMsArgs {
    pub scan_ms: f64,
    pub rows: f64,
    pub groups_raw: f64,
    pub pairs: f64,
    pub nkeys: c_int,
    pub values: bool,
    pub nworkers: c_int,
    pub par_setup_cost: f64,
    pub par_tuple_cost: f64,
}

pub fn sift_rs_par_parallel_ms(
    SiftRsParParallelMsArgs {
        scan_ms,
        rows,
        groups_raw,
        pairs,
        nkeys,
        values,
        nworkers,
        par_setup_cost,
        par_tuple_cost,
    }: SiftRsParParallelMsArgs,
) -> f64 {
    let p = f64::from(nworkers + 1);
    let groups = groups_raw.max(1.0);
    let records = if values {
        rows * if nkeys == 0 { 0.3 } else { 1.0 }
    } else {
        p * groups * (1.0 - (-rows / p / groups).exp())
    };
    let launch = (PAR_LAUNCH_MS + PAR_PER_WORKER_MS * f64::from(nworkers)) * par_setup_cost
        / DEFAULT_PARALLEL_SETUP_COST;
    let record_ns = if values {
        PAR_VALUE_NS
    } else if groups_raw >= PAR_COLD_GROUPS {
        PAR_COLD_RECORD_NS
    } else {
        PAR_RECORD_NS
    };
    let hand_over = records * record_ns / 1e6 / p * par_tuple_cost / DEFAULT_PARALLEL_TUPLE_COST;
    launch
        + scan_ms / (1.0 + SIFT_PAR_EFFICIENCY * f64::from(nworkers))
        + hand_over
        + pairs * PAR_PAIR_NS / 1e6
}

#[derive(Debug)]
pub struct SiftRsParPickWorkersArgs {
    pub serial_ms: f64,
    pub scan_ms: f64,
    pub rows: f64,
    pub groups_raw: f64,
    pub pairs: f64,
    pub nkeys: c_int,
    pub values: bool,
    pub max_by_granules: c_int,
    pub par_setup_cost: f64,
    pub par_tuple_cost: f64,
}

pub fn sift_rs_par_pick_workers_with_cap(
    SiftRsParPickWorkersArgs {
        serial_ms,
        scan_ms,
        rows,
        groups_raw,
        pairs,
        nkeys,
        values,
        max_by_granules,
        par_setup_cost,
        par_tuple_cost,
    }: SiftRsParPickWorkersArgs,
    radix_max_workers: c_int,
) -> c_int {
    let cap = max_by_granules.min(radix_max_workers - 1);
    let (mut best_ms, mut best_w) = (serial_ms * PAR_MIN_GAIN, 0);
    for w in 1..=cap {
        let par = sift_rs_par_parallel_ms(SiftRsParParallelMsArgs {
            scan_ms,
            rows,
            groups_raw,
            pairs,
            nkeys,
            values,
            nworkers: w,
            par_setup_cost,
            par_tuple_cost,
        });
        if par < best_ms {
            best_ms = par;
            best_w = w;
        }
    }
    best_w
}

pub fn sift_rs_par_total_cost(
    serial_total: f64,
    once_total: f64,
    serial_ms: f64,
    par_ms: f64,
    forced: bool,
) -> f64 {
    let share = par_ms / serial_ms.max(1e-6);
    let adj = if forced {
        share.min(PAR_MIN_GAIN)
    } else {
        share
    };
    (serial_total - once_total) * adj + once_total
}

pub fn sift_rs_par_gather_rows(groups: f64, topk: u32, nworkers: c_int) -> f64 {
    if topk > 0 {
        groups.min(f64::from(topk) * f64::from(nworkers + 1))
    } else {
        groups
    }
}

pub fn sift_rs_par_threads_share(scan: f64, serial: f64, pool_threads: c_int) -> f64 {
    let eff = 1.0 + SIFT_PAR_EFFICIENCY * f64::from(pool_threads - 1);
    (scan / eff + serial - scan) / serial.max(1e-6)
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_par_granule_worker_budget_with_min(
    rel_parallel_workers: c_int,
    rows: f64,
    per_granule: f64,
    granule_rows_const: f64,
    rel_tuples: f64,
    par_setup_cost: f64,
    leader_participation: bool,
    min_granules_per_w: f64,
) -> f64 {
    if rel_parallel_workers >= 0 {
        return f64::from(rel_parallel_workers);
    }
    let coarse_pruning =
        per_granule > granule_rows_const * min_granules_per_w && rows + per_granule <= rel_tuples;
    if par_setup_cost == 0.0 && !coarse_pruning {
        (rows / per_granule.min(granule_rows_const).max(1.0)).ceil() / min_granules_per_w
    } else {
        (rows / per_granule.max(1.0)).ceil() / min_granules_per_w
            - if leader_participation { 1.0 } else { 0.0 }
    }
}
