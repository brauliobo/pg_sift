//! Five-input SiftAgg cost model, L2/LLC cache-miss scaling, and parallel worker
//! selection (`src/agg/cost/model.{h,c}`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_plan_ir::PgCostParams;

pub const SIFT_DIRECT_MAX: f64 = 65_536.0;
pub const SIFT_L2_EST_BYTES: f64 = 512.0 * 1024.0;
pub const SIFT_LLC_EST_BYTES: f64 = 16.0 * 1024.0 * 1024.0;
pub const SIFT_LLC_MISS_FACTOR: f64 = 2.5;
pub const SIFT_PAR_EFFICIENCY: f64 = 0.85;
pub const SIFT_PAR_MIN_GAIN: f64 = 0.15;

pub const SIFT_OPEN_OPS: f64 = 40_000.0;
pub const SIFT_OPEN_MAP_OPS: f64 = 20_000.0;
pub const SIFT_CACHED_OPEN_OPS: f64 = 7_000.0;
pub const SIFT_OPEN_PART_OPS: f64 = 7_000.0;
pub const SIFT_OPEN_F2_PART_OPS: f64 = 1_000.0;
pub const SIFT_SCOPE_PAGE_OPS: f64 = 200.0;
pub const SIFT_TABLE_FETCH_OPS: f64 = 32.0;
pub const SIFT_TABLE_VET_OPS: f64 = 8.0;

pub const SIFT_PG_PATTERN_OPS: f64 = 12.0;
pub const SIFT_PG_ARRAY_MATCH_OPS: f64 = 9.0;
pub const SIFT_IN_LEVEL_OPS: f64 = 2.3;
pub const SIFT_IN_BITMAP_SPAN: f64 = 262_144.0;
pub const SIFT_ARRAY_INTERN_OPS: f64 = 45.0;
pub const SIFT_ARRAY_IMAGE_ROW_OPS: f64 = 3.0;
pub const SIFT_RANGE_IMAGE_ROW_OPS: f64 = 6.0;
pub const SIFT_GEN_STATE_OPS: f64 = 3.5;
pub const SIFT_DISTINCT_ROW_OPS: f64 = 3.0;

pub const SIFT_STAR_PROBE_OPS: f64 = 1.0;
pub const SIFT_STAR_DENSE_PROBE_OPS: f64 = 0.5;
pub const SIFT_STAR_LOAD_OPS: f64 = 2.0;
pub const SIFT_STAR_DENSE_LOAD_OPS: f64 = 1.0;

pub const SIFT_INDEX_DESCENT_OPS: f64 = 27.0;
pub const SIFT_HEAP_VISIT_OPS: f64 = 7.0;
pub const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
pub const SIFT_COLLATE_CMP_OPS: f64 = 3.0;

pub const SIFT_COST_R_BW_CPU: f64 = 12.0;
pub const SIFT_IMAGE_INFLATE: f64 = 9.0;

/// Five-input analytical scan cost descriptor (`SiftCostInputs`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct CostInputs {
    /// Surviving granules after zone-map and primary-index pruning.
    pub g_eff: f64,
    /// Bytes decoded from referenced columns over surviving granules.
    pub b_dec: f64,
    /// On-disk storage bytes over surviving granules.
    pub b_io: f64,
    /// Estimated output groups (`>= 1`).
    pub n_groups: f64,
    /// Star-schema lookup fanout (`>= 1`).
    pub f_join: f64,
    /// `cpu_operator_cost` units per 64 bytes decoded (default [`SIFT_COST_R_BW_CPU`]).
    pub r_bw_cpu: f64,
    /// Cold-page fraction not resident in shared_buffers or OS page cache.
    pub f_cold: f64,
    /// Worker-shipped records when larger than `n_groups` (e.g., `COUNT(DISTINCT)`).
    pub n_ship: f64,
    /// Per-decoded-row residual qual evaluation cost (in PG cost units).
    pub qual_row: f64,
}

impl Default for CostInputs {
    fn default() -> Self {
        Self {
            g_eff: 1.0,
            b_dec: 0.0,
            b_io: 0.0,
            n_groups: 1.0,
            f_join: 1.0,
            r_bw_cpu: SIFT_COST_R_BW_CPU,
            f_cold: 0.0,
            n_ship: 0.0,
            qual_row: 0.0,
        }
    }
}

/// Startup + total cost pair.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct CostPair {
    pub startup: f64,
    pub total: f64,
}

/// Worker choice result.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct WorkerChoice {
    pub workers: i32,
    pub startup: f64,
    pub total: f64,
}

/// Cold-page share not cached in `effective_cache_pages` or `shared_buffers_pages`
/// (`sift_agg_cold_share`).
#[inline]
pub fn cold_share(pages: f64, params: &PgCostParams) -> f64 {
    let p = pages.max(1.0);
    let os_fit = (params.effective_cache_pages / p).min(1.0);
    let buf_fit = (params.shared_buffers_pages / p).min(1.0);
    1.0 - os_fit.max(buf_fit)
}

/// Cache-miss multiplier for a group hash table (`cache_miss_factor`).
///
/// Flat `1.0` up to `512 KiB` (L2), logarithmic ramp across doublings up to
/// `2.5x` at `16 MiB` (LLC).
#[inline]
pub fn cache_miss_factor(table_bytes: f64) -> f64 {
    let clamped = table_bytes.max(SIFT_L2_EST_BYTES);
    let ramp =
        (clamped / SIFT_L2_EST_BYTES).log2() / (SIFT_LLC_EST_BYTES / SIFT_L2_EST_BYTES).log2();
    1.0 + (SIFT_LLC_MISS_FACTOR - 1.0) * ramp.min(1.0)
}

/// Scan operator count in `cpu_operator_cost` units (`sift_agg_scan_ops`).
#[inline]
pub fn scan_ops(
    inputs: &CostInputs,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    granule_rows: f64,
) -> f64 {
    let r_scan = inputs.g_eff * granule_rows;
    let r_sel = r_scan * selectivity * inputs.f_join;
    let decode = inputs.b_dec / 64.0 * inputs.r_bw_cpu;
    if is_preagg {
        decode + inputs.g_eff * 2.0
    } else if is_streaming || inputs.n_groups <= SIFT_DIRECT_MAX {
        decode + r_sel * 0.25
    } else {
        decode + r_sel * 0.5 * cache_miss_factor(inputs.n_groups * 64.0)
    }
}

/// Estimates startup and total cost for `n_workers` (`sift_agg_estimate_cost`).
pub fn estimate_cost(
    inputs: &CostInputs,
    params: &PgCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    n_workers: i32,
) -> CostPair {
    let g_rows = (params.granule_rows.max(1)) as f64;
    let page_cost = params.seq_page_cost.min(params.random_page_cost);
    let mut work = (inputs.b_io / (SIFT_RS_BLCKSZ as f64)) * page_cost * inputs.f_cold
        + scan_ops(inputs, selectivity, is_preagg, is_streaming, g_rows) * params.cpu_operator_cost
        + inputs.g_eff * g_rows * inputs.qual_row;
    let mut emit = inputs.n_groups * params.cpu_tuple_cost;

    if n_workers > 0 {
        work = params.parallel_setup_cost + work / (1.0 + SIFT_PAR_EFFICIENCY * (n_workers as f64));
        emit = inputs.n_groups.max(inputs.n_ship) * params.parallel_tuple_cost;
    }

    let total = fixed_cost + work + emit;
    let startup = fixed_cost
        + if is_streaming {
            work / inputs.n_groups.max(1.0)
        } else {
            work
        };
    CostPair { startup, total }
}

/// Chooses serial (`0`) vs `max_workers` parallel workers (`sift_agg_choose_workers`).
///
/// Parallel execution is selected only if its variable cost beats serial by at
/// least [`SIFT_PAR_MIN_GAIN`] (15%).
pub fn choose_workers(
    inputs: &CostInputs,
    params: &PgCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    max_workers: i32,
) -> WorkerChoice {
    let serial = estimate_cost(inputs, params, selectivity, is_preagg, is_streaming, 0.0, 0);
    if max_workers > 0 {
        let par = estimate_cost(
            inputs,
            params,
            selectivity,
            is_preagg,
            is_streaming,
            0.0,
            max_workers,
        );
        if par.total < serial.total * (1.0 - SIFT_PAR_MIN_GAIN) {
            return WorkerChoice {
                workers: max_workers,
                startup: par.startup + fixed_cost,
                total: par.total + fixed_cost,
            };
        }
    }
    WorkerChoice {
        workers: 0,
        startup: serial.startup + fixed_cost,
        total: serial.total + fixed_cost,
    }
}
