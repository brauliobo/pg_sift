//! Partition pruning, rescan tracking, and fused cohort arm routing (`source.rs`).
//!
//! Mirrors `src/agg/exec/scan.c`, `src/agg/rescan.h`, and `src/agg/scan_src.h`.

use sift_agg_group::GroupSpec;
use sift_vec::{FilterClause, VecTag};

use crate::step::ChildId;

/// Inclusive-exclusive partition key range bound used for dynamic partition pruning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartitionBound {
    pub min_key: i64,
    pub max_key: i64,
    pub has_nulls: bool,
}

impl PartitionBound {
    pub const fn range(min_key: i64, max_key: i64) -> Self {
        Self {
            min_key,
            max_key,
            has_nulls: false,
        }
    }

    /// Returns `true` if this partition can overlap query range `[qmin, qmax]`.
    #[inline]
    pub const fn overlaps(&self, qmin: i64, qmax: i64) -> bool {
        self.min_key <= qmax && self.max_key >= qmin
    }
}

/// One physical child partition attached to a [`crate::agg_node::SiftAggEngine`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartitionSpec {
    pub child_id: ChildId,
    pub name: String,
    pub bound: Option<PartitionBound>,
}

impl PartitionSpec {
    pub fn new(child_id: ChildId, name: impl Into<String>, bound: Option<PartitionBound>) -> Self {
        Self {
            child_id,
            name: name.into(),
            bound,
        }
    }
}

/// Dynamic partition pruning predicate evaluated on initial scan and on every rescan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartitionPruneRange {
    pub min_key: i64,
    pub max_key: i64,
    pub match_nulls: bool,
}

impl PartitionPruneRange {
    pub const fn new(min_key: i64, max_key: i64) -> Self {
        Self {
            min_key,
            max_key,
            match_nulls: false,
        }
    }

    pub const fn allows(&self, bound: Option<PartitionBound>) -> bool {
        let Some(b) = bound else {
            return true;
        };
        if self.match_nulls && b.has_nulls {
            return true;
        }
        b.overlaps(self.min_key, self.max_key)
    }
}

/// One cohort arm folded in lock-step over a shared scan pass (fused cohort orchestration).
#[derive(Clone, Debug)]
pub struct CohortArmSpec {
    pub arm_id: u16,
    pub label: String,
    /// Optional per-arm pre-filter evaluated on every input batch before folding into this arm.
    pub arm_filter: Option<FilterClause>,
    /// Group aggregation specification for this arm.
    pub group_spec: GroupSpec,
}

impl CohortArmSpec {
    pub fn new(arm_id: u16, label: impl Into<String>, group_spec: GroupSpec) -> Self {
        Self {
            arm_id,
            label: label.into(),
            arm_filter: None,
            group_spec,
        }
    }

    pub fn with_filter(mut self, filter: FilterClause) -> Self {
        self.arm_filter = Some(filter);
        self
    }
}

/// Rescan generation and active partition queue.
#[derive(Clone, Debug, Default)]
pub struct RescanState {
    pub generation: u32,
    pub active_children: Vec<ChildId>,
    pub cursor: usize,
    pub needs_reset: bool,
    pub pruned_count: u64,
}

impl RescanState {
    /// Builds the active child list for a fresh scan or rescan under `prune`.
    pub fn prepare(
        &mut self,
        partitions: &[PartitionSpec],
        prune: Option<PartitionPruneRange>,
        is_rescan: bool,
    ) {
        if is_rescan {
            self.generation = self.generation.saturating_add(1);
        }
        self.active_children.clear();
        self.cursor = 0;
        self.needs_reset = is_rescan;
        self.pruned_count = 0;

        for p in partitions {
            let keep = prune.is_none_or(|pr| pr.allows(p.bound));
            if keep {
                self.active_children.push(p.child_id);
            } else {
                self.pruned_count += 1;
            }
        }
    }

    #[inline]
    pub fn current_child(&self) -> Option<ChildId> {
        self.active_children.get(self.cursor).copied()
    }

    /// Consumes the reset flag for the current child request.
    #[inline]
    pub fn take_reset_flag(&mut self) -> bool {
        let r = self.needs_reset;
        self.needs_reset = false;
        r
    }

    /// Advances to the next active partition when the current child signals EOF.
    pub fn advance_child(&mut self, is_rescan_gen: bool) {
        self.cursor = self.cursor.saturating_add(1);
        self.needs_reset = is_rescan_gen;
    }
}

/// Column schema descriptor for a scan source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSchema {
    pub col_tags: Vec<VecTag>,
}

impl SourceSchema {
    pub const fn new(col_tags: Vec<VecTag>) -> Self {
        Self { col_tags }
    }
}
