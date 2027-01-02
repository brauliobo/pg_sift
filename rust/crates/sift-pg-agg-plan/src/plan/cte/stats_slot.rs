use crate::plan::cte::adaptive_keys::probe_once_stats_hook_rs;

use crate::plan::host::pg;
use crate::plan::pb::exports::planner_entry;
use core::mem::MaybeUninit;
use core::ptr::NonNull;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as pg_sys;

/// Where a statistics hook puts its answer. PostgreSQL may pass it uninitialized (BRIN costs do), so it cannot be read.
#[derive(Debug)]
pub(super) struct StatsSlot(NonNull<MaybeUninit<pg_sys::VariableStatData>>);

impl StatsSlot {
    pub(super) fn identity(&self) -> NonNull<MaybeUninit<pg_sys::VariableStatData>> {
        self.0
    }

    /// Answers with the statistics of a column, for the planner relation `rel`.
    pub(crate) fn answer(
        self,
        rel: NonNull<pg_sys::RelOptInfo>,
        rte: PgRef<'_, pg_sys::RangeTblEntry>,
        attnum: i16,
    ) -> Result<(), SiftError> {
        let out = self.0.as_ptr().cast::<PgNode>();
        unsafe {
            core::ptr::addr_of_mut!((*out.cast::<pg_sys::VariableStatData>()).rel).write(rel.as_ptr());
            pg::attribute_statistics(crate::pg::opt_abi(Some(rte)), PgRef::from_raw(out), i64::from(attnum))
        }
    }

    /// Lets an earlier hook answer first.
    pub(crate) fn ask(
        &self,
        hook: pg::RelationStatsHook,
        root: Option<PgRef<'_, pg_sys::PlannerInfo>>,
        rte: PgRef<'_, pg_sys::RangeTblEntry>,
        attnum: i16,
    ) -> Result<bool, SiftError> {
        let root_p: *mut PgNode = root.as_ptr().cast();
        unsafe {
            sift_pg_base::pg::pg_try_call(|| hook(root_p.cast(), rte.as_ptr().cast(), attnum, self.0.as_ptr().cast()))
        }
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
    let Some(out) = NonNull::new(stats.cast()) else { return false };
    unsafe {
        #[cfg(feature = "testing")]
        let (slot, saved) = {
            let slot = core::ptr::addr_of_mut!((*stats.cast::<pg_sys::VariableStatData>()).rel)
                .cast::<MaybeUninit<*mut pg_sys::RelOptInfo>>();
            let poison = core::ptr::without_provenance_mut(0x7f7f_7f7f_7f7f);
            // SAFETY: preserve the field as uninitialized storage, including when PostgreSQL never wrote it.
            (slot, slot.replace(MaybeUninit::new(poison)))
        };
        let answered = planner_entry(|| {
            let (root_r, rte_r) = (PgRef::from_raw(root.cast()), PgRef::from_raw(rte.cast()));
            probe_once_stats_hook_rs(root_r, rte_r, attnum, StatsSlot(out))
        });
        #[cfg(feature = "testing")]
        if !answered {
            slot.write(saved);
        }
        answered
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
