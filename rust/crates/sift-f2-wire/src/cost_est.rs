//! Extended Format 2 scan cost model, constant-IN locality run counter, point
//! lookup costing, native order checks, and per-backend part-stats ring cache
//! (`src/col/f2/cost.c`).

use crate::scan_cost::{ScanCostIn, prune_share, scan_cost, scattered_in_hit};

const GRANULE_ROWS: f64 = 8192.0;
const RETURN_ROW_FACTOR: f64 = 3.0;
const COST_PART_CACHE_SLOTS: usize = 32;

const KEY_DESC: u8 = 1;
const KEY_NULLS_FIRST: u8 = 2;
const INDOPTION_DESC: i16 = 0x0001;
const INDOPTION_NULLS_FIRST: i16 = 0x0002;

const COLT_BOOL: u8 = 1;
const COLT_INT2: u8 = 2;
const COLT_INT4: u8 = 3;
const COLT_INT8: u8 = 4;
const COLT_DATE: u8 = 10;
const COLT_TIMESTAMP: u8 = 11;
const COLT_TIMESTAMPTZ: u8 = 12;
const COLK_SCALAR: u8 = 1;
const COLD_LOSSY: u16 = 0x0001;
const COLD_DERIVED: u16 = 0x0020 | 0x0040;
const CELL_INT: i32 = 1;

/// Counts distinct granule runs spanned by a constant integer/date/timestamp IN list
/// (`const_in_runs` in `src/col/f2/cost.c`). Sorts `vals` in place.
pub fn const_in_runs(
    vals: &mut [i64],
    min_i64: i64,
    max_i64: i64,
    parts_surv: f64,
    total_granules: f64,
) -> f64 {
    let nv = vals.len();
    if nv <= 1 {
        return nv as f64;
    }
    vals.sort_unstable();
    let gran_span = ((max_i64 as f64) - (min_i64 as f64) + 1.0)
        / (total_granules / parts_surv.max(1.0)).max(1.0);
    let mut runs = 1i32;
    for i in 1..nv {
        if (vals[i] as f64) - (vals[i - 1] as f64) >= gran_span {
            runs += 1;
        }
    }
    f64::from(runs)
}

/// Bounds scattered IN list granule hit rate by locality runs and Yao hit rate
/// (`scattered_in_mark` tail arithmetic in `src/col/f2/cost.c`).
pub fn scattered_in_mark_bound(
    f_mark: f64,
    max_runs: f64,
    parts_surv: f64,
    total_granules: f64,
) -> f64 {
    let hit = scattered_in_hit(f_mark);
    let sorted_cap = (max_runs * parts_surv.max(1.0)) / total_granules.max(1.0) + f_mark;
    f_mark.max(hit.min(sorted_cap))
}

/// Computes `parts_surv` for `sift_f2_amcostestimate` given partition stats and `f_time`.
pub fn estimate_parts_surv(
    rows: f64,
    f_time: f64,
    nparts: u64,
    uncompacted: u64,
    tails: u64,
    has_epoch: bool,
) -> (f64, f64) {
    let np = nparts as f64;
    let nt = tails as f64;
    let total_units = (np + nt).max(1.0);
    let compacted = (np - (uncompacted as f64)).max(0.0);
    let disjoint_units = if has_epoch { compacted } else { 0.0 };
    let overlap_units = (if has_epoch { uncompacted as f64 } else { np }) + nt;
    let rows_per_unit = rows / total_units;
    let p_overlap = if f_time >= 1.0 {
        1.0
    } else if f_time <= 0.0 {
        0.0
    } else {
        -(rows_per_unit * (-f_time).ln_1p()).exp_m1()
    };
    let parts_surv = (disjoint_units * f_time + overlap_units * p_overlap)
        .ceil()
        .max(1.0);
    (parts_surv, total_units)
}

/// Inputs to the two-pass F2 scan cost estimate (`sift_f2_amcostestimate`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct AmCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub shared_buffers: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub block_size: f64,
    pub rows: f64,
    pub total_bytes: f64,
    pub total_granules: f64,
    pub parts_surv: f64,
    pub total_units: f64,
    pub nparts: f64,
    pub f_time: f64,
    pub f_mark: f64,
    pub sel: f64,
    pub lead_sel: f64,
    pub filt_ops: f64,
    pub in_lists_cost: f64,
    pub loop_count: f64,
    pub io_reuse: f64,
    pub n_filt: i32,
    pub n_rest: i32,
    pub index_ncols: i32,
    pub index_only: bool,
    pub has_pathkeys: bool,
    pub pad: [u8; 2],
}

/// Output of [`compute_am_cost`].
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct AmCostOut {
    pub startup: f64,
    pub total: f64,
    pub bytes_read: f64,
    pub f_prune: f64,
}

/// Evaluates `sift_scan_cost` plus index-only, IN-list, and pathkey merge terms.
pub fn compute_am_cost(p: &AmCostParams) -> AmCostOut {
    let time_ratio = ((p.nparts * p.f_time).ceil().max(1.0) / p.nparts.max(1.0))
        .min(p.parts_surv / p.total_units);
    let f_prune = prune_share(p.rows * time_ratio, p.rows, p.f_mark, p.total_granules);
    let ncols = f64::from(p.index_ncols.max(1));
    let filt_num = if p.n_rest > 0 {
        p.n_filt.max(0)
    } else {
        p.n_filt.max(1)
    };
    let filt_share = (f64::from(filt_num) / ncols).min(1.0);
    let rest_share = (f64::from(p.n_rest) / ncols).min(1.0);
    let input = ScanCostIn {
        seq_page_cost: p.seq_page_cost,
        random_page_cost: p.random_page_cost,
        shared_buffers: p.shared_buffers,
        cpu_operator_cost: p.cpu_operator_cost,
        cpu_index_tuple_cost: p.cpu_index_tuple_cost,
        block_size: p.block_size,
        total_rows: p.rows,
        total_bytes: p.total_bytes,
        total_granules: p.total_granules,
        parts_surv: p.parts_surv,
        f_prune,
        sel: p.sel,
        filt_ops: p.filt_ops,
        n_rest: p.n_rest,
        filt_share,
        rest_share,
        sel_lead: p.lead_sel.max(p.sel),
        io_reuse: p.io_reuse,
        index_only: p.index_only,
        rescan: p.loop_count > 1.0,
    };
    let c = scan_cost(&input);
    let mut total = c.total + p.in_lists_cost * p.rows * f_prune;
    if p.index_only {
        total += p.cpu_index_tuple_cost * RETURN_ROW_FACTOR * (p.sel * p.rows).max(1.0);
    }
    if p.has_pathkeys {
        total += p.cpu_operator_cost * (p.sel * p.rows).max(1.0) * p.nparts.max(2.0).log2();
    }
    AmCostOut {
        startup: c.startup,
        total,
        bytes_read: c.bytes_read,
        f_prune,
    }
}

/// Intermediate point-directory geometry (`point_cost` in `src/col/f2/cost.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PointCostPlan {
    pub read: f64,
    pub directory: f64,
    pub touched: f64,
    pub out_pages: f64,
}

pub fn point_cost_plan(
    tuples: f64,
    sel: f64,
    lookups: i32,
    share: f64,
    pages: f64,
) -> PointCostPlan {
    let granules = (tuples / GRANULE_ROWS).max(1.0);
    let touched = granules.min((tuples * sel).max(1.0));
    let directory = (f64::from(lookups) * 3.0).min(pages);
    let read = directory + touched * (pages / granules) * share;
    PointCostPlan {
        read,
        directory,
        touched,
        out_pages: touched * pages / granules,
    }
}

pub fn point_cost_finish(
    plan: &PointCostPlan,
    io_reuse: f64,
    random_page_cost: f64,
    cpu_operator_cost: f64,
) -> (f64, f64) {
    let total =
        plan.read * random_page_cost * io_reuse + cpu_operator_cost * plan.touched * GRANULE_ROWS;
    let startup = (plan.directory * random_page_cost * io_reuse).min(total);
    (startup, total)
}

/// Mirror of `SiftPlanPartStats` (`src/col/f2/cache.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CostPartStats {
    pub nparts: u64,
    pub uncompacted: u64,
    pub tails: u64,
}

#[derive(Copy, Clone, Debug, Default)]
struct CostPartEntry {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    manifest: u64,
    stats: CostPartStats,
    valid: bool,
}

/// 32-slot per-backend ring cache of manifest part counts (`cost_part_count`).
#[derive(Clone, Debug)]
pub struct CostPartCache {
    ring: [CostPartEntry; COST_PART_CACHE_SLOTS],
    next_slot: usize,
}

impl Default for CostPartCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CostPartCache {
    pub const fn new() -> Self {
        Self {
            ring: [CostPartEntry {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
                manifest: 0,
                stats: CostPartStats {
                    nparts: 0,
                    uncompacted: 0,
                    tails: 0,
                },
                valid: false,
            }; COST_PART_CACHE_SLOTS],
            next_slot: 0,
        }
    }

    pub fn get(
        &self,
        spc_oid: u32,
        db_oid: u32,
        rel_number: u32,
        manifest: u64,
    ) -> Option<CostPartStats> {
        for e in &self.ring {
            if e.valid
                && e.manifest == manifest
                && e.spc_oid == spc_oid
                && e.db_oid == db_oid
                && e.rel_number == rel_number
            {
                return Some(e.stats);
            }
        }
        None
    }

    pub fn put(
        &mut self,
        spc_oid: u32,
        db_oid: u32,
        rel_number: u32,
        manifest: u64,
        stats: CostPartStats,
    ) {
        for e in &mut self.ring {
            if e.valid && e.spc_oid == spc_oid && e.db_oid == db_oid && e.rel_number == rel_number {
                e.manifest = manifest;
                e.stats = stats;
                return;
            }
        }
        self.ring[self.next_slot] = CostPartEntry {
            spc_oid,
            db_oid,
            rel_number,
            manifest,
            stats,
            valid: true,
        };
        self.next_slot = (self.next_slot + 1) % COST_PART_CACHE_SLOTS;
    }
}

/// Checks `sift_f2_integer_leaf` (`src/col/f2/cost.c`).
#[inline]
pub const fn is_integer_leaf(
    col_type: u8,
    path_empty: bool,
    lane: u8,
    kind: u8,
    flags: u16,
) -> bool {
    let ok_type = matches!(
        col_type,
        COLT_BOOL
            | COLT_INT2
            | COLT_INT4
            | COLT_INT8
            | COLT_DATE
            | COLT_TIMESTAMP
            | COLT_TIMESTAMPTZ
    );
    ok_type
        && path_empty
        && lane == 0
        && kind == COLK_SCALAR
        && (flags & (COLD_LOSSY | COLD_DERIVED)) == 0
}

/// Column metadata passed to [`native_order_matches`].
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct NativeOrderCol {
    pub attno: i16,
    pub indkey: i16,
    pub indoption: i16,
    pub flags: u16,
    pub cell_kind: i32,
    pub col_type: u8,
    pub lane: u8,
    pub col_kind: u8,
    pub sort_flags: u8,
    pub path_empty: bool,
    pub pad: [u8; 3],
}

/// Validates key columns for `sift_f2_native_order_matches` (`src/col/f2/cost.c`).
pub fn native_order_cols_match(cols: &[NativeOrderCol]) -> bool {
    for (k, c) in cols.iter().enumerate() {
        let want_att = (k + 1) as i16;
        if c.attno != want_att
            || c.indkey == 0
            || c.cell_kind != CELL_INT
            || !is_integer_leaf(c.col_type, c.path_empty, c.lane, c.col_kind, c.flags)
            || ((c.sort_flags & KEY_DESC) != 0) != ((c.indoption & INDOPTION_DESC) != 0)
            || ((c.sort_flags & KEY_NULLS_FIRST) != 0)
                != ((c.indoption & INDOPTION_NULLS_FIRST) != 0)
        {
            return false;
        }
    }
    true
}
