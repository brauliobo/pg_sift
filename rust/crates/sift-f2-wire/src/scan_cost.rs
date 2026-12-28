//! The arithmetic of what a scan of a format 2 index costs, in the cost
//! parameters of the server (`src/col/f2/cost_model.h`).

use crate::cost_est::GRANULE_ROWS;
const TID_OPEN_OPS: f64 = 32000.0;
const IOS_OPEN_OPS: f64 = 40000.0;
const OPEN_OPS: f64 = 7000.0;
const REST_OPS: f64 = 1.0;
const ROW_OPS: f64 = 10.0;

/// `SiftScanCostIn`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ScanCostIn {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub shared_buffers: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub block_size: f64,
    pub total_rows: f64,
    pub total_bytes: f64,
    pub total_granules: f64,
    pub parts_surv: f64,
    pub f_prune: f64,
    pub sel: f64,
    pub filt_ops: f64,
    pub n_rest: i32,
    pub filt_share: f64,
    pub rest_share: f64,
    pub sel_lead: f64,
    pub io_reuse: f64,
    pub index_only: bool,
    pub rescan: bool,
}

/// `SiftScanCost`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ScanCost {
    pub startup: f64,
    pub total: f64,
    pub bytes_read: f64,
    pub rows_read: f64,
}

/// The probability a granule holds a row of a scattered list of selectivity `sel`.
pub fn scattered_in_hit(sel: f64) -> f64 {
    let s = sel.clamp(0.0, 1.0);
    if s <= 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        -(GRANULE_ROWS * (-s).ln_1p()).exp_m1()
    }
}

/// The share of the granules left by the window and the key marks, never below one.
pub fn prune_share(rows_surv: f64, total_rows: f64, f_mark: f64, total_granules: f64) -> f64 {
    let floor = 1.0 / total_granules.max(1.0);
    let window = if total_rows > 0.0 {
        rows_surv / total_rows
    } else {
        1.0
    };
    window.min(f_mark).max(floor).min(1.0)
}

pub fn scan_cost(c: &ScanCostIn) -> ScanCost {
    let per_granule = if c.total_granules > 0.0 {
        c.total_bytes / c.total_granules
    } else {
        0.0
    };
    let n_rest = f64::from(c.n_rest);
    let rest = if c.n_rest > 0 {
        c.sel_lead * c.rest_share
    } else {
        0.0
    };
    let floor = c.total_bytes.min(c.parts_surv.max(1.0) * per_granule) * c.filt_share;
    let bytes = (c.total_bytes * c.f_prune * (c.filt_share + rest)).max(floor);
    let rows = c.total_rows * c.f_prune;
    let open = if c.index_only {
        IOS_OPEN_OPS
    } else {
        TID_OPEN_OPS
    };
    let pages = (bytes / c.block_size) * c.io_reuse;
    let rpc = c.random_page_cost.max(c.seq_page_cost);
    let io = if c.shared_buffers > 0.0 && pages > c.shared_buffers {
        c.shared_buffers * c.seq_page_cost + (pages - c.shared_buffers) * rpc
    } else {
        pages * c.seq_page_cost
    };
    let startup = c.cpu_operator_cost
        * ((if c.rescan { 0.0 } else { open }) + OPEN_OPS * c.parts_surv.max(1.0));
    ScanCost {
        startup,
        total: startup
            + io
            + c.cpu_operator_cost * rows * (c.filt_ops + REST_OPS * c.sel_lead * n_rest)
            + c.cpu_index_tuple_cost * c.total_rows * c.sel * ROW_OPS,
        bytes_read: bytes,
        rows_read: rows.max(c.total_rows.min(GRANULE_ROWS)),
    }
}
