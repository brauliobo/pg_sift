use core::ops::Range;

use sift_alloc::{Budget, BudgetVec, Full};
use sift_f2_l0::l0_stage_algo::{stage_del_run_extent, stage_dels_lower_bound};
use sift_f2_l0::pend_del::{SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED};
use sift_f2_l0::staged::PartRange;

use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::granule::part::write_abi::xid_is_normal;
use crate::f2::storage::l0::ops::CStageDel;

pub(super) fn sort_dels(dels: &mut [CStageDel]) {
    let order = |a: &CStageDel, b: &CStageDel| a._head.cmp(&b._head).then_with(|| a.tid.cmp(&b.tid));
    if !dels.is_sorted_by(|a, b| order(a, b).is_lt()) {
        sift_host::sort::sort_unstable_by(dels, &mut |a, b| order(a, b));
    }
}

/// The deletes of one partition among all, which are sorted.
#[derive(Clone, Debug)]
pub(super) struct DelRun {
    pub range: Range<usize>,
    updates: usize,
}

impl DelRun {
    /// The run that begins at `from`, or wherever the first delete of the partition is.
    pub fn find(dels: &[CStageDel], from: Option<usize>, part: &PartRange) -> Self {
        let first = || stage_dels_lower_bound(dels.len(), &part.key_lo, |at| dels[at]._head);
        let from = from.unwrap_or_else(first);
        let entry = |at: usize| (dels[at]._head, dels[at].is_update);
        let (to, updates) = stage_del_run_extent(dels.len(), from, &part.key_lo, &part.key_hi, entry);
        Self { range: from..to, updates }
    }

    /// How many records it takes to write the run.
    pub fn record_count(&self) -> usize {
        self.range.len() + self.updates
    }

    /// The records of the run. `top` is the transaction that deletes, once it ends.
    pub fn records(
        &self,
        dels: &[CStageDel],
        top: Option<u32>,
        budget: &Budget,
    ) -> Result<BudgetVec<CPendDelRec>, Full> {
        let mut to = BudgetVec::new(budget)?;
        to.reserve_exact(self.record_count())?;
        for del in &dels[self.range.clone()] {
            to.push(CPendDelRec {
                tid: del.tid | if del.is_update { SIFT_PD_TID_UPDATED } else { 0 },
                xmax: top.filter(|_| xid_is_normal(del.xmax)).unwrap_or(del.xmax),
                cmax: del.cmax,
            })?;
            if del.is_update {
                to.push(CPendDelRec { tid: del.succ_tid | SIFT_PD_TID_SUCC, xmax: 0, cmax: 0 })?;
            }
        }
        Ok(to)
    }
}
