//! Dead rows and the index entries that point to them.

use super::pace_pay;
use crate::am::vac::sift_tbl_vacuum_tid_limit;
use crate::host::{sift_f2_step_budget, sift_maint_step_can_write_est};
use crate::types::CSiftMaintWindow;
use core::ffi::c_int;
use sift_abi::pg::BLCKSZ;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::vacuum::{DeadRowSet, VacuumIndexes, VacuumPhase, VacuumProgress, VacuumRel};
use sift_table_am::cache_util_engine::F2OrphanBatch;
use sift_table_am::ddl_vac_engine::F2VacDeadBatch;
use sift_table_am::vm_sweep::VmOrphanPrep;

/// Proof that no index has an entry of a dead row that may be dropped.
#[derive(Clone, Copy, Debug)]
pub struct EntriesGone(());

/// What VACUUM does with the rows that no transaction can see any more.
#[derive(Clone, Copy, Debug)]
pub enum DeadRowRule {
    /// An index may still have their entries, which would lead to other rows once the row ids are used again.
    Keep,
    Drop(EntriesGone),
}

impl DeadRowRule {
    pub const fn keeps(self) -> bool {
        matches!(self, Self::Keep)
    }

    /// The rule for a rewrite that does not look at the indexes.
    pub fn without_indexes(rel: VacuumRel<'_>) -> Self {
        if rel.stats().has_indexes { Self::Keep } else { Self::Drop(EntriesGone(())) }
    }

    /// The rule that the leader of a parallel VACUUM wrote into the window.
    pub const fn of_window(window: &CSiftMaintWindow) -> Self {
        if window.keep_dead { Self::Keep } else { Self::Drop(EntriesGone(())) }
    }
}

/// The partitions whose old deletes were all found.
#[derive(Debug, Default)]
struct Searched {
    words: Vec<u64>,
    count: i32,
}

impl Searched {
    fn add(&mut self, at: i32) {
        let (word, bit) = (at as usize / 64, 1 << (at % 64));
        self.words.resize(self.words.len().max(word + 1), 0);
        self.count += i32::from(self.words[word] & bit == 0);
        self.words[word] |= bit;
    }

    fn has(&self, at: i32) -> bool {
        self.words.get(at as usize / 64).is_some_and(|word| word & 1 << (at % 64) != 0)
    }
}

const ROW_BYTES: u64 = size_of::<u64>() as u64;
const VAC_MIN_ROWS: u64 = 1024;

pub const fn row_id(block: u32, offset: u16) -> u64 {
    (block as u64) << 16 | offset as u64
}

/// Collects dead rows until they fill their memory, then removes them from the indexes.
#[derive(Debug)]
pub struct VacuumRows<'a> {
    pending: F2VacDeadBatch,
    pub indexes: VacuumIndexes<'a>,
    max_bytes: u64,
    /// The rule if the indexes do not matter, or if this VACUUM skips them.
    fixed: Option<DeadRowRule>,
    partitions: i32,
    searched: Searched,
    /// Whether rows were found whose entries had to stay.
    left: bool,
}

impl<'a> VacuumRows<'a> {
    pub fn new(
        rel: VacuumRel<'_>,
        indexes: VacuumIndexes<'a>,
        skip_indexes: bool,
        partitions: i32,
        max_bytes: u64,
    ) -> Self {
        let rule = DeadRowRule::without_indexes(rel);
        let fixed = (skip_indexes || !rule.keeps()).then_some(rule);
        let (pending, searched) = (F2VacDeadBatch::default(), Searched::default());
        Self { pending, indexes, max_bytes, fixed, partitions, searched, left: false }
    }

    /// Notes that every old delete of a partition was found.
    pub fn searched(&mut self, at: i32) {
        self.searched.add(at);
    }

    fn rule_if(&self, searched: bool) -> DeadRowRule {
        self.fixed.unwrap_or(if searched && !self.left && !self.has_pending() {
            DeadRowRule::Drop(EntriesGone(()))
        } else {
            DeadRowRule::Keep
        })
    }

    pub fn rule(&self, at: i32) -> DeadRowRule {
        self.rule_if(self.searched.has(at))
    }

    /// The rule for what may touch every partition.
    pub fn rule_for_all(&self) -> DeadRowRule {
        self.rule_if(self.searched.count == self.partitions)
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
        in_memory.max(VAC_MIN_ROWS).min(self.limit())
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
                self.left = true;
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
            self.left = true;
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
