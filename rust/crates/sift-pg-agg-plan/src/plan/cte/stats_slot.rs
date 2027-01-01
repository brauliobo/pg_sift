use crate::plan::cte::adaptive_keys::probe_once_stats_hook_rs;
use crate::plan::cte::leaf::{FD_VSD_REL, fd_set_ptr};
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::pb::exports::planner_entry;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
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
        fd_set_ptr(out, FD_VSD_REL, rel.as_ptr());
        pg::attribute_statistics(crate::pg::opt_abi(Some(rte)), unsafe { PgRef::from_raw(out) }, i64::from(attnum))
    }

    /// Lets an earlier hook answer first.
    pub(crate) fn ask(
        &self,
        hook: NonNull<core::ffi::c_void>,
        root: Option<PgRef<'_, pg_sys::PlannerInfo>>,
        rte: PgRef<'_, pg_sys::RangeTblEntry>,
        attnum: i16,
    ) -> Result<bool, SiftError> {
        let root_p: *mut PgNode = root.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
        expressions::relation_stats(
            hook.as_ptr().cast(),
            root_p,
            rte.as_ptr().cast(),
            i64::from(attnum) as u64,
            self.0.as_ptr().cast(),
        )
        .map(|answered| answered != 0)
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
    #[cfg(feature = "testing")]
    let (slot, saved) = {
        let slot = crate::plan::cte::leaf::fd_addr(stats, FD_VSD_REL).cast::<MaybeUninit<*mut pg_sys::RelOptInfo>>();
        let poison = ptr::without_provenance_mut(0x7f7f_7f7f_7f7f);
        // SAFETY: preserve the field as uninitialized storage, including when PostgreSQL never wrote it.
        (slot, unsafe { slot.replace(MaybeUninit::new(poison)) })
    };
    let answered = planner_entry(|| {
        let (root_r, rte_r) = unsafe { (PgRef::from_raw(root.cast()), PgRef::from_raw(rte.cast())) };
        probe_once_stats_hook_rs(root_r, rte_r, attnum, StatsSlot(out))
    });
    #[cfg(feature = "testing")]
    if !answered {
        unsafe { slot.write(saved) };
    }
    answered
}
