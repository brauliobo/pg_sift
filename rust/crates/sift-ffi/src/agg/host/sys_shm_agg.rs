//! `sift-ffi` targets of the aggregate planner's host table: sys shm agg.

use sift_pg_agg_plan::hooks::SysShmAggHooks;

pub const SYS_SHM_AGG: SysShmAggHooks = SysShmAggHooks {
    call_join: crate::sys::shm::agg_join::call_join,
    invoke_ext: crate::sys::shm::agg_join::invoke_ext,
    cb_mutate_pair_var: crate::sys::shm::agg_join::ext_b::cb_mutate_pair_var,
    cb_mutate_unnulled: crate::sys::shm::agg_join::ext_b::cb_mutate_unnulled,
    cb_mutate_strip_covered: crate::sys::shm::agg_join::ext_c::cb_mutate_strip_covered,
    cb_mutate_subst_values: crate::sys::shm::agg_join::ext_c::cb_mutate_subst_values,
    cb_walk_subplan_may_vary: crate::sys::shm::agg_join::ext_c::cb_walk_subplan_may_vary,
    cb_mutate_subst_vars: crate::sys::shm::agg_join::ext_dg::cb_mutate_subst_vars,
    cb_mutate_pgexpr_fact_var: crate::sys::shm::agg_join::ext_ro::cb_mutate_pgexpr_fact_var,
};
