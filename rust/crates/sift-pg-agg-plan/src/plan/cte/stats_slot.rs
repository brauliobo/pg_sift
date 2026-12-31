use crate::plan::cte::adaptive_keys::probe_once_stats_hook_rs;
use crate::plan::cte::leaf::{FD_VSD_REL, fd_set_ptr};
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::pb::exports::planner_entry;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;

/// Where a statistics hook puts its answer. PostgreSQL may pass it uninitialized (BRIN costs do), so it cannot be read.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct StatsSlot(*mut PgNode);

impl StatsSlot {
    pub const NONE: Self = Self(ptr::null_mut());

    pub fn is_none(self) -> bool {
        self.0.is_null()
    }

    /// Answers with the statistics of a column, for the planner relation `rel`.
    pub(crate) fn answer(self, rel: *mut PgNode, rte: *mut PgNode, attnum: i16) -> Result<(), SiftError> {
        fd_set_ptr(self.0, FD_VSD_REL, rel);
        pg::attribute_statistics(rte, self.0, i64::from(attnum))
    }

    /// Lets an earlier hook answer first.
    pub(crate) fn ask(
        self,
        hook: *mut PgNode,
        root: *mut PgNode,
        rte: *mut PgNode,
        attnum: i16,
    ) -> Result<bool, SiftError> {
        expressions::relation_stats(hook, root, rte, i64::from(attnum) as u64, self.0).map(|answered| answered != 0)
    }
}

/// `get_relation_stats_hook` while a query with a CTE is planned.
///
/// # Safety
/// PostgreSQL passes a live planner state, its range-table entry, and a writable, possibly uninitialized result.
pub unsafe extern "C" fn probe_once_relation_stats(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut PgNode,
    attnum: i16,
    stats: *mut PgNode,
) -> bool {
    #[cfg(feature = "testing")]
    let rel = poison::set(stats);
    let answered = planner_entry(|| {
        // SAFETY: PostgreSQL passes live `PlannerInfo` and `RangeTblEntry` pointers to `get_relation_stats_hook`.
        let (root_r, rte_r) = unsafe {
            (
                sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(rte.cast()),
            )
        };
        probe_once_stats_hook_rs(root_r, rte_r, attnum, StatsSlot(stats))
    });
    #[cfg(feature = "testing")]
    if !answered {
        poison::clear(stats, rel);
    }
    answered
}

/// Test builds put an invalid address where PostgreSQL may leave garbage: a hook that reads it crashes every time.
#[cfg(feature = "testing")]
mod poison {
    use super::{FD_VSD_REL, PgNode, fd_set_ptr};
    use crate::plan::cte::leaf::fd_ptr;
    use core::ptr;

    const UNINITIALIZED: usize = 0x7f7f_7f7f_7f7f;

    pub(super) fn set(stats: *mut PgNode) -> *mut PgNode {
        if stats.is_null() {
            return ptr::null_mut();
        }
        let rel = fd_ptr(stats, FD_VSD_REL);
        fd_set_ptr(stats, FD_VSD_REL, ptr::without_provenance_mut::<PgNode>(UNINITIALIZED));
        rel
    }

    pub(super) fn clear(stats: *mut PgNode, rel: *mut PgNode) {
        if !stats.is_null() {
            fd_set_ptr(stats, FD_VSD_REL, rel);
        }
    }
}
