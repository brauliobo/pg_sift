//! C-ABI mirrors for `SiftCostInputs` and `SiftAggAggPrice` (`src/agg/ext.h`).

use crate::model::CostInputs;

/// C-ABI mirror of `SiftCostInputs` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCostInputs {
    pub g_eff: f64,
    pub b_dec: f64,
    pub b_io: f64,
    pub n_groups: f64,
    pub f_join: f64,
    pub r_bw_cpu: f64,
    pub f_cold: f64,
    pub n_ship: f64,
    pub qual_row: f64,
}

impl From<SiftCostInputs> for CostInputs {
    fn from(i: SiftCostInputs) -> Self {
        Self {
            g_eff: i.g_eff,
            b_dec: i.b_dec,
            b_io: i.b_io,
            n_groups: i.n_groups,
            f_join: i.f_join,
            r_bw_cpu: i.r_bw_cpu,
            f_cold: i.f_cold,
            n_ship: i.n_ship,
            qual_row: i.qual_row,
        }
    }
}

/// C-ABI mirror of `SiftAggAggPrice` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggAggPrice {
    pub inp: SiftCostInputs,
    pub selectivity: f64,
    pub open: f64,
    pub rows_in_units: f64,
    pub budget_rows: f64,
    pub granule_rows: f64,
    pub answered: f64,
    pub range_prune: f64,
}
