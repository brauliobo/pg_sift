//! What it costs to read the source of a scope plan.
use crate::hooks::sift_agg_par_shareable;
use crate::ile::keys_src::sift_agg_table_spec_cost;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::expr::compile::spec_serial_why;
use crate::plan::host::snapshot;
use crate::plan::pb::core::sift_agg_cold_share;
use crate::plan::pb::cost::group_spill_cost_rs;
use crate::plan::pb::cost_scan::aggs_row_cost_rs;
use crate::plan::pb::exports::card::sift_agg_index_parts;
use crate::plan::pb::price::parts_open_cost_rs;
use crate::plan::pb::price_bytes::scan_price_rs;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{guard, planner};

const PARALLEL_SCAN: u64 = 1 << 4;

#[derive(Clone, Copy, Debug)]
pub struct SourcePrice {
    pub open: f64,
    pub scan: f64,
    pub fold: f64,
    pub parts: f64,
}

/// The share of `pages` that the cache does not hold.
pub fn cold_share(pages: f64) -> Result<f64, SiftError> {
    Ok(guard(|| sift_agg_cold_share(pages))?)
}

impl ScopePlan<'_> {
    pub fn source_price(&self, groups: f64, rows: f64, folds: bool) -> Result<SourcePrice, SiftError> {
        let (root, rel, spec) =
            (self.root.as_ptr().cast(), self.table().as_ptr().cast(), (&raw const self.scan_spec).cast());
        let (mut open, mut scan, mut parts) = (0.0, 0.0, 0.0);
        if let Some(index) = self.leaf_index {
            let index = index.as_ptr().cast();
            (open, scan) = scan_price_rs(root, rel, index, 0, self.scan_spec.vqual.cast())?;
            // SAFETY: `index` is a live `IndexOptInfo` from the planner.
            parts = unsafe { sift_agg_index_parts(PgRef::from_raw(index)) }?;
        } else {
            let table = self.spec.relid;
            // SAFETY: the nodes are live, and the two prices are locals.
            guard(|| unsafe {
                sift_agg_table_spec_cost(root, rel.cast(), table, spec, groups, &raw mut open, &raw mut scan);
            })?;
        }
        let mut fold = 0.0;
        if folds {
            let mut need = 0.0;
            fold =
                aggs_row_cost_rs(root, spec)? * rows + group_spill_cost_rs(spec.cast(), groups, rows, &raw mut need)?;
        }
        Ok(SourcePrice { open, scan, fold, parts })
    }

    pub fn open_price(&self, parts: f64) -> Result<f64, SiftError> {
        let Some(index) = self.leaf_index else {
            return Ok(0.0);
        };
        parts_open_cost_rs(0.0, self.table().as_ptr().cast(), index.as_ptr().cast(), parts)
    }

    /// Whether a worker can run the scan.
    pub fn scan_moves(&self) -> Result<bool, SiftError> {
        Ok(self.scan_spec.ext.is_null() && spec_serial_why(self.root.as_ptr().cast(), &self.scan_spec)?.is_null())
    }

    /// Whether the plan can run in parallel, and with how many workers of its own.
    pub fn parallel(&self) -> Result<(bool, i32), SiftError> {
        let allowed = self.root.glob().is_some_and(|plans| plans.parallel_mode_ok()) && self.fact.consider_parallel();
        if !allowed || !self.scan_moves()? {
            return Ok((false, 0));
        }
        let settings = snapshot::planner_settings();
        let shares = !self.spec.is_table
            && settings.max_workers as i32 > 0
            && settings.flags & PARALLEL_SCAN != 0
            // SAFETY: the scan of the plan is complete.
            && guard(|| unsafe { sift_agg_par_shareable(ptr::from_ref(&self.scan_spec).cast()) })?;
        let table = self.table();
        Ok((true, if shares { planner::workers(table, table.pages())? } else { 0 }))
    }
}
