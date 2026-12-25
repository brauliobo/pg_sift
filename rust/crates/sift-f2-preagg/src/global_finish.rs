//! How the global rollup of a pre-aggregate follows a refresh.

use sift_f2_wire::caps::SIFT_DERIVED_CONTRIB_NODE;

pub const GLOBAL_GEN: u64 = u64::MAX;

/// Whether a budget-bounded step may keep the published root.
#[must_use]
pub const fn keep_root(missing: bool, invalidated: bool, repacked: i32, deltas: i32) -> bool {
    !missing && !invalidated && repacked == 0 && deltas == 0
}

/// Whether a partial step carries this synthetic record over.
#[must_use]
pub const fn carried_by_partial_step(src_gen: u64, flags: u32, keep_root: bool) -> bool {
    if src_gen == GLOBAL_GEN {
        keep_root
    } else {
        flags & SIFT_DERIVED_CONTRIB_NODE != 0
    }
}

/// Totals of the mergeable records of the refreshed ledger.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftGlobalTally {
    pub total_nrows: u64,
    pub largest: u64,
    pub retained: i32,
    pub added: i32,
}

impl SiftGlobalTally {
    pub fn add(&mut self, nrows: u64, nbytes: u64, member: bool) {
        self.total_nrows += nrows;
        self.largest = self.largest.max(nbytes);
        self.retained += i32::from(member);
        self.added += i32::from(!member);
    }

    /// The prior root still covers every member that stayed.
    #[must_use]
    pub const fn incremental(&self, old_members: i32, repacked: i32, has_prior: bool) -> bool {
        has_prior && self.retained + repacked == old_members
    }

    #[must_use]
    pub const fn step(&self, s: RootState) -> GlobalStep {
        if s.incremental && self.added == 0 && s.deltas == 0 {
            GlobalStep::Reuse
        } else if self.retained + self.added <= 0 {
            GlobalStep::Drop
        } else if !s.incremental
            && s.has_prior
            && self.retained > s.old_members - self.retained
            && !s.merge_only
            && s.deltas == 0
        {
            GlobalStep::SubtractMembers
        } else if s.incremental && s.deltas > 0 {
            GlobalStep::SubtractRows
        } else {
            GlobalStep::Merge
        }
    }

    /// Inputs of the merge that builds the new root.
    #[must_use]
    pub const fn merge_inputs(&self, incremental: bool) -> i32 {
        self.added + if incremental { 1 } else { self.retained }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct RootState {
    pub incremental: bool,
    pub has_prior: bool,
    pub merge_only: bool,
    pub old_members: i32,
    pub deltas: i32,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GlobalStep {
    Drop = 0,
    Reuse = 1,
    SubtractMembers = 2,
    SubtractRows = 3,
    Merge = 4,
}
