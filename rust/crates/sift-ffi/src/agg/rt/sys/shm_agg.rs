use crate::sys::shm::agg_join;
use crate::sys::shm::agg_join::exports;
use sift_pg_agg_plan::hooks::SysShmAggHooks;
pub const SYS_SHM_AGG: SysShmAggHooks = SysShmAggHooks {
    join_rels_have_index: |a0, a1| exports::join_rels_have_index(a0.cast(), a1.cast()),
    invoke_ext: |a0, a1, a2, a3, a4, a5, a6, a7| unsafe {
        agg_join::invoke_ext(a0, a1.cast(), a2, a3, a4, a5, a6, a7)
    },
};
