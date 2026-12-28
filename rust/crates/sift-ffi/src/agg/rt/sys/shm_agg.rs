use crate::sys::shm::agg_join;
use crate::sys::shm::agg_join::exports;
use sift_pg_agg_plan::hooks::SysShmAggHooks;
pub const SYS_SHM_AGG: SysShmAggHooks = SysShmAggHooks {
    join_rels_have_index: exports::join_rels_have_index,
    invoke_ext: agg_join::invoke_ext,
};
