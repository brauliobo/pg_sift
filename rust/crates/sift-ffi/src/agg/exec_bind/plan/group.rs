use sift_pg_agg_exec::host::PlanGroupHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_GROUP: PlanGroupHooks = PlanGroupHooks {
    sift_rs_tiered_add_slow: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_add_slow,
    sift_rs_tiered_bytes: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_bytes,
    sift_rs_tiered_create: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_create,
    sift_rs_tiered_drain_collect: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_drain_collect,
    sift_rs_tiered_drop: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_drop,
    sift_tiered_finalize: crate::agg::plan::group::distinct_tiered::sift_tiered_finalize,
    sift_du64_dedup_slice: crate::agg::plan::group::distinct_u64::sift_du64_dedup_slice,
    sift_du64_rehash: crate::agg::plan::group::distinct_u64::sift_du64_rehash,
    sift_du64g_dedup_bucket: crate::agg::plan::group::distinct_u64::sift_du64g_dedup_bucket,
    sift_du64g_rehash: crate::agg::plan::group::distinct_u64::sift_du64g_rehash,
    sift_rs_du64_add: crate::agg::plan::group::distinct_u64::sift_rs_du64_add,
    sift_rs_du64_bytes: crate::agg::plan::group::distinct_u64::sift_rs_du64_bytes,
    sift_rs_du64_bytes_after: crate::agg::plan::group::distinct_u64::sift_rs_du64_bytes_after,
    sift_rs_du64_count: crate::agg::plan::group::distinct_u64::sift_rs_du64_count,
    sift_rs_du64_create: crate::agg::plan::group::distinct_u64::sift_rs_du64_create,
    sift_rs_du64_drop: crate::agg::plan::group::distinct_u64::sift_rs_du64_drop,
    sift_rs_du64_iter_next: crate::agg::plan::group::distinct_u64::sift_rs_du64_iter_next,
    #[cfg(feature = "host-pg")]
    group_group_hash: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::group::driver::group_group_hash(a0, a1.cast(), a2, a3)
    },
    #[cfg(feature = "host-pg")]
    nan_rule: crate::agg::plan::group::driver::nan_rule,
    #[cfg(feature = "host-pg")]
    sift_rs_group_fold_row: crate::agg::plan::group::driver::sift_rs_group_fold_row,
    #[cfg(feature = "host-pg")]
    sift_rs_group_merge_acc: crate::agg::plan::group::driver::sift_rs_group_merge_acc,
    #[cfg(feature = "host-pg")]
    sift_rs_group_update_set: crate::agg::plan::group::driver::sift_rs_group_update_set,
    sift_rs_du64g_add_batch: crate::agg::plan::group::du64_grouped::sift_rs_du64g_add_batch,
    sift_rs_du64g_bytes: crate::agg::plan::group::du64_grouped::sift_rs_du64g_bytes,
    sift_rs_du64g_create: crate::agg::plan::group::du64_grouped::sift_rs_du64g_create,
    sift_rs_du64g_drop: crate::agg::plan::group::du64_grouped::sift_rs_du64g_drop,
    sift_rs_du64g_groups_next: crate::agg::plan::group::du64_grouped::sift_rs_du64g_groups_next,
    sift_rs_du64g_groups_prepare: crate::agg::plan::group::du64_grouped::sift_rs_du64g_groups_prepare,
    sift_rs_du64g_pairs_next: crate::agg::plan::group::du64_grouped::sift_rs_du64g_pairs_next,
    sift_rs_du64g_pairs_prepare: crate::agg::plan::group::du64_grouped::sift_rs_du64g_pairs_prepare,
    sift_rs_du64g_set_budget: crate::agg::plan::group::du64_grouped::sift_rs_du64g_set_budget,
    #[cfg(feature = "host-pg")]
    sift_genkey_bytes: |a0| unsafe {
        crate::agg::plan::group::generic_keys::sift_genkey_bytes(PgRef::from_raw(a0.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_bytes: |a0| unsafe { crate::agg::plan::group::genkeys::sift_agg_genkeys_bytes(&*a0.cast()) },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_equal: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_equal(&*a0.cast(), a1, &mut *a2, &mut *a3)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_get: |a0, a1, a2| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_get(&mut *a0.cast(), a1, &mut *a2)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_hash: |a0, a1, a2| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_hash(&*a0.cast(), a1, a2)
    },
    #[cfg(feature = "host-pg")]
    genkeys_sift_agg_genkeys_is: |a0, a1| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_is(a0.cast(), a1)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_put: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_put(&*a0.cast(), a1, a2, &mut *a3)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_reset: |a0| unsafe { crate::agg::plan::group::genkeys::sift_agg_genkeys_reset(&mut *a0.cast()) },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_resolve: |a0, a1, a2, a3| unsafe {
        use crate::agg::plan::group::genkeys::{RsAggGenKeys, sift_agg_genkeys_resolve};
        use sift_pg_base::guard::{opt_slice, opt_slice_mut};
        let g = &*a0.cast::<RsAggGenKeys>();
        sift_agg_genkeys_resolve(g, opt_slice_mut(a1, g.key_count()), opt_slice(a2, g.key_count()), a3)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_genkeys_vec_hash: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::group::genkeys::sift_agg_genkeys_vec_hash(&*a0.cast(), a1, &*a2, a3)
    },
    #[cfg(feature = "host-pg")]
    group_grouped_slots: crate::agg::plan::group::node::group_grouped_slots,
    #[cfg(feature = "host-pg")]
    group_merge_acc: crate::agg::plan::group::node::group_merge_acc,
    #[cfg(feature = "host-pg")]
    group_presize_set: crate::agg::plan::group::node::group_presize_set,
    #[cfg(feature = "host-pg")]
    sift_agg_group_finish: crate::agg::plan::group::node::sift_agg_group_finish,
    #[cfg(feature = "host-pg")]
    sift_agg_group_free: crate::agg::plan::group::node::sift_agg_group_free,
    #[cfg(feature = "host-pg")]
    sift_agg_group_may_overflow: crate::agg::plan::group::node::sift_agg_group_may_overflow,
    #[cfg(feature = "host-pg")]
    sift_agg_group_new: crate::agg::plan::group::node::sift_agg_group_new,
    #[cfg(feature = "host-pg")]
    sift_agg_group_new_within: crate::agg::plan::group::node::sift_agg_group_new_within,
    #[cfg(feature = "host-pg")]
    sift_agg_group_next: crate::agg::plan::group::node::sift_agg_group_next,
    #[cfg(feature = "host-pg")]
    sift_agg_group_scan_sink: |a0, a1, a2| unsafe {
        crate::agg::plan::group::node::sift_agg_group_scan_sink(a0, a1, PgRef::from_raw(a2.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_group_update: crate::agg::plan::group::node::sift_agg_group_update,
    #[cfg(feature = "host-pg")]
    sift_rs_build_batch_sel_mask: crate::agg::plan::group::root::sift_rs_build_batch_sel_mask,
    #[cfg(feature = "host-pg")]
    sift_rs_stats_index_advice: crate::agg::plan::group::root::sift_rs_stats_index_advice,
    #[cfg(feature = "host-pg")]
    sift_rs_stats_miss_get: |idx,
                             rel_out,
                             table_out,
                             fixable_out,
                             index_only_out,
                             scans_out,
                             units_out,
                             slug_buf,
                             slug_cap,
                             advice_buf,
                             advice_cap| unsafe {
        crate::agg::plan::group::root::sift_rs_stats_miss_get(crate::agg::plan::group::root::SiftRsStatsMissGetArgs {
            idx,
            rel_out,
            table_out,
            fixable_out,
            index_only_out,
            scans_out,
            units_out,
            slug_buf,
            slug_cap,
            advice_buf,
            advice_cap,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_stats_misses_count: crate::agg::plan::group::root::sift_rs_stats_misses_count,
    #[cfg(feature = "host-pg")]
    sift_rs_stats_misses_reset: crate::agg::plan::group::root::sift_rs_stats_misses_reset,
    #[cfg(feature = "host-pg")]
    sift_rs_stats_misses_sorted_order: crate::agg::plan::group::root::sift_rs_stats_misses_sorted_order,
    #[cfg(feature = "host-pg")]
    sift_rs_stats_rollup_miss: crate::agg::plan::group::root::sift_rs_stats_rollup_miss,
};
