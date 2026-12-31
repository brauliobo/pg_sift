//! Dead rows and the index entries that point to them.

use super::pace_pay;
use crate::am::vac::sift_tbl_vacuum_tid_limit;
use crate::host::{sift_f2_step_budget, sift_maint_step_can_write_est};
use core::ffi::c_int;
use sift_abi::pg::BLCKSZ;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::vacuum::{DeadRowSet, VacuumIndexes, VacuumPhase, VacuumProgress};
use sift_table_am::cache_util_engine::F2OrphanBatch;
use sift_table_am::ddl_vac_engine::F2VacDeadBatch;
use sift_table_am::vm_sweep::VmOrphanPrep;

const ROW_BYTES: u64 = size_of::<u64>() as u64;
const MIN_ROWS: u64 = 1024;

pub const fn row_id(block: u32, offset: u16) -> u64 {
    (block as u64) << 16 | offset as u64
}

/// Collects dead rows until they fill their memory, then removes them from the indexes.
#[derive(Debug)]
pub struct DeadRows<'a> {
    pending: F2VacDeadBatch,
    pub indexes: VacuumIndexes<'a>,
    max_bytes: u64,
}

impl<'a> DeadRows<'a> {
    pub fn new(indexes: VacuumIndexes<'a>, max_bytes: u64) -> Self {
        Self { pending: F2VacDeadBatch::default(), indexes, max_bytes }
    }

    pub const fn removed(&self) -> u64 {
        self.pending.total_dead
    }

    pub const fn rounds(&self) -> i32 {
        self.pending.batches
    }

    /// The rows that the write budget of this maintenance step still allows.
    fn limit(&self) -> u64 {
        sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), self.indexes.len() as c_int)
    }

    /// Half of the memory holds the rows, the other half the form in which the indexes look them up.
    fn room(&self) -> u64 {
        let in_memory = (self.max_bytes / 2).min(MAX_ALLOC_SIZE as u64) / ROW_BYTES;
        in_memory.max(MIN_ROWS).min(self.limit())
    }

    /// Asks whether this step may write what removing `rows` can cost, and notes that work is left if not.
    fn may_remove(&self, rows: u64) -> bool {
        let cost = 2 * BLCKSZ as u64 * self.indexes.len() as u64;
        sift_maint_step_can_write_est(sift_f2_step_budget(), rows * cost, false)
    }

    pub fn add(&mut self, mut rows: &[u64], progress: &VacuumProgress) -> Result<(), PgError> {
        let mut room = self.room();
        while !rows.is_empty() {
            if room == 0 {
                self.may_remove(1);
                return Ok(());
            }
            rows = &rows[self.pending.push_slice(rows, room as usize)..];
            if !rows.is_empty() {
                if !self.remove(None, progress)? {
                    break;
                }
                room = self.room();
            }
        }
        self.report(progress);
        Ok(())
    }

    fn report(&self, progress: &VacuumProgress) {
        let pending = self.pending.tids.len() as u64;
        progress.dead_rows(self.removed() + pending, pending * ROW_BYTES, self.max_bytes, self.rounds());
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.tids.is_empty()
    }

    /// Removes the pending rows from the indexes, and with them the entries that point to no row at all, which
    /// `orphans` knows. Returns whether nothing was left for later.
    pub fn remove(&mut self, orphans: Option<&VmOrphanPrep>, progress: &VacuumProgress) -> Result<bool, PgError> {
        let (limit, pending) = (self.limit(), self.pending.tids.len() as u64);
        if !self.may_remove(pending) {
            return Ok(false);
        }
        let mut admitted = F2OrphanBatch::new(if limit == u64::MAX { limit } else { limit.saturating_sub(pending) });
        let found = DeadRowSet::new((self.max_bytes / 2) as usize, self.pending.sorted())?;
        let count = self.indexes.len();
        progress.phase(VacuumPhase::VacuumIndexes);
        progress.indexes(0, count);
        for at in 0..count {
            self.indexes.delete_rows(at, &mut |block, offset| {
                found.contains(block, offset)
                    || orphans.is_some_and(|orphans| orphans.sweep.is_reaped(block, offset))
                        && admitted.take(row_id(block, offset))
            })?;
            progress.indexes(at + 1, count);
        }
        self.pending.tids.clear();
        self.report(progress);
        pace_pay()?;
        Ok(!admitted.deferred)
    }
}
