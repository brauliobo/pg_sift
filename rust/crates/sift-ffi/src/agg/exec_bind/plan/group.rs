#[cfg(feature = "host-pg")]
use crate::agg::plan::group::root;
use crate::agg::plan::group::{distinct_tiered as tiered, distinct_u64 as distinct, du64_grouped as grouped};
#[cfg(feature = "host-pg")]
use crate::agg::plan::{
    group::driver,
    node::{rs_out, rs_void},
};
use sift_pg_agg_exec::host::PlanGroupHooks;
#[cfg_attr(not(feature = "host-pg"), allow(unused_unsafe))]
pub const PLAN_GROUP: PlanGroupHooks = unsafe {
    PlanGroupHooks {
        sift_rs_tiered_add_slow: tiered::add_slow,
        sift_rs_tiered_bytes: |set| set.map_or(0, |s| s.0.bytes()),
        sift_rs_tiered_create: |budget| Box::into_raw(tiered::sift_rs_tiered_create(budget)),
        sift_rs_tiered_drain_collect: tiered::drain_collect,
        sift_rs_tiered_drop: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_drop,
        sift_tiered_finalize: |acc| {
            if let Some(a) = acc {
                tiered::tiered_finalize(a)
            }
        },
        sift_du64_dedup_slice: distinct::sift_du64_dedup_slice,
        sift_du64_rehash: distinct::sift_du64_rehash,
        sift_du64g_dedup_bucket: distinct::sift_du64g_dedup_bucket,
        sift_du64g_rehash: distinct::sift_du64g_rehash,
        sift_rs_du64_add: |d, values| d.map_or(0, |set| set.0.add_batch(values)),
        sift_rs_du64_bytes: |set| set.map_or(0, |s| s.0.bytes()),
        sift_rs_du64_bytes_after: |d, n| d.map_or(0, |set| set.0.bytes_after(n)),
        sift_rs_du64_count: |set| set.map_or(0, |s| s.0.count()),
        sift_rs_du64_create: |budget| Box::into_raw(distinct::sift_rs_du64_create(budget)),
        sift_rs_du64_drop: crate::agg::plan::group::distinct_u64::sift_rs_du64_drop,
        sift_rs_du64_iter_next: |d, cursor| d.and_then(|d| d.0.iter_next(cursor)),
        #[cfg(feature = "host-pg")]
        group_group_hash: driver::group_group_hash,
        #[cfg(feature = "host-pg")]
        nan_rule: crate::agg::plan::group::driver::nan_rule,
        #[cfg(feature = "host-pg")]
        sift_rs_group_fold_row: driver::fold::fold_row_inner,
        #[cfg(feature = "host-pg")]
        sift_rs_group_merge_acc: driver::group_merge_acc_run,
        #[cfg(feature = "host-pg")]
        sift_rs_group_update_set: driver::group_update_set_run,
        sift_rs_du64g_add_batch: grouped::add_batch,
        sift_rs_du64g_bytes: |set| set.map_or(0, |s| s.0.bytes()),
        sift_rs_du64g_create: |budget, cap| Box::into_raw(grouped::sift_rs_du64g_create(budget, cap)),
        sift_rs_du64g_drop: crate::agg::plan::group::du64_grouped::sift_rs_du64g_drop,
        sift_rs_du64g_groups_next: |set, cursor| set.and_then(|d| d.0.groups_next(cursor)),
        sift_rs_du64g_groups_prepare: grouped::prepare_groups,
        sift_rs_du64g_pairs_next: |set, cursor| set.and_then(|d| d.0.pairs_next(cursor)),
        sift_rs_du64g_pairs_prepare: grouped::prepare_pairs,
        sift_rs_du64g_set_budget: |d, n| {
            if let Some(d) = d {
                d.0.set_budget(n)
            }
        },
        #[cfg(feature = "host-pg")]
        sift_genkey_bytes: crate::agg::plan::group::generic_keys::sift_genkey_bytes,
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_bytes: |a0| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_bytes(&*core::ptr::from_ref(a0).cast())
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_equal: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_equal(&*core::ptr::from_ref(a0).cast(), a1, || {
                let (left, a) = crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a2)?)?;
                *a2 = (*a2).add(left);
                let (right, b) = crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a3)?)?;
                *a3 = (*a3).add(right);
                Ok((a as usize, b as usize))
            })
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_get: |a0, a1, a2| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_get(&mut *core::ptr::from_mut(a0).cast(), a1, || {
                let (next, value) =
                    crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a2)?)?;
                Ok((value as usize, move || *a2 = (*a2).add(next)))
            })
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_hash: |a0, a1, a2| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_hash(&*core::ptr::from_ref(a0).cast(), a1, a2)
        },
        #[cfg(feature = "host-pg")]
        genkeys_sift_agg_genkeys_is: |a0, a1| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_is(core::ptr::from_ref(a0).cast(), a1)
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_put: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_put(&*core::ptr::from_ref(a0).cast(), a1, a2, a3)
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_reset: |a0| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_reset(&mut *core::ptr::from_mut(a0).cast())
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_resolve: |a0, a1, a2, a3| {
            use crate::agg::plan::group::genkeys::{RsAggGenKeys, sift_agg_genkeys_resolve};
            let g = &*core::ptr::from_ref(a0).cast::<RsAggGenKeys>();
            let nv = a1.len().min(g.key_count());
            let ni = a2.len().min(g.key_count());
            sift_agg_genkeys_resolve(g, sift_pg_base::guard::opt_slice_mut(a1.as_mut_ptr().cast(), nv), &a2[..ni], a3)
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_vec_hash: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_vec_hash(&*core::ptr::from_ref(a0).cast(), a1, a2, a3)
        },
        #[cfg(feature = "host-pg")]
        group_grouped_slots: |g, set, n, keys| {
            rs_out(|| {
                use sift_pg_agg_exec::spill::rows::GroupHashes;
                Ok(match driver::batch::grouped_slots_inner(g, set, n, keys)? {
                    GroupHashes::Inline => g.hash.as_ptr(),
                    GroupHashes::Wide => g.wb.hash,
                })
            })
        },
        #[cfg(feature = "host-pg")]
        group_merge_acc: |g, a, d, b| rs_void(|| driver::group_merge_acc_run(g, a, d, b)),
        #[cfg(feature = "host-pg")]
        group_presize_set: |g, set| rs_void(|| driver::batch::presize_set_inner(g, set)),
        #[cfg(feature = "host-pg")]
        sift_agg_group_finish: crate::agg::plan::group::node::sift_agg_group_finish,
        #[cfg(feature = "host-pg")]
        sift_agg_group_free: crate::agg::plan::group::node::sift_agg_group_free,
        #[cfg(feature = "host-pg")]
        sift_agg_group_may_overflow: |g| rs_out(|| driver::lifecycle::group_may_overflow_run(g)),
        #[cfg(feature = "host-pg")]
        sift_agg_group_new: crate::agg::plan::group::node::sift_agg_group_new,
        #[cfg(feature = "host-pg")]
        sift_agg_group_new_within: crate::agg::plan::group::node::sift_agg_group_new_within,
        #[cfg(feature = "host-pg")]
        sift_agg_group_next: crate::agg::plan::group::node::sift_agg_group_next,
        #[cfg(feature = "host-pg")]
        sift_agg_group_scan_sink: |a0, a1, a2| rs_void(|| driver::group_scan_sink_run(a0, a1, a2)),
        #[cfg(feature = "host-pg")]
        sift_agg_group_update: crate::agg::plan::group::node::sift_agg_group_update,
        #[cfg(feature = "host-pg")]
        sift_rs_build_batch_sel_mask: root::build_batch_sel_mask,
        #[cfg(feature = "host-pg")]
        sift_rs_stats_index_advice: root::sift_rs_stats_index_advice,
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
                                 advice_cap| {
            crate::agg::plan::group::root::sift_rs_stats_miss_get(
                crate::agg::plan::group::root::SiftRsStatsMissGetArgs {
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
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_rs_stats_misses_count: crate::agg::plan::group::root::sift_rs_stats_misses_count,
        #[cfg(feature = "host-pg")]
        sift_rs_stats_misses_reset: crate::agg::plan::group::root::sift_rs_stats_misses_reset,
        #[cfg(feature = "host-pg")]
        sift_rs_stats_misses_sorted_order: root::sift_rs_stats_misses_sorted_order,
        #[cfg(feature = "host-pg")]
        sift_rs_stats_rollup_miss: root::sift_rs_stats_rollup_miss,
        #[cfg(feature = "host-pg")]
        group_tables_next: |g, values, isnull| {
            crate::agg::plan::group::node::group_tables_next(
                sift_pg_base::pg::borrow::PgRef::from_raw(g),
                sift_pg_base::pg::borrow::PgRef::from_raw(values),
                sift_pg_base::pg::borrow::PgRef::from_raw(isnull),
            )
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_typid: |g, k| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_typid(
                sift_pg_base::pg::borrow::PgRef::from_raw(g.cast()),
                k,
            )
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_apply: |g, bs, keyvec, insert| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_apply(
                sift_pg_base::pg::borrow::PgRef::from_raw(g.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(bs.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(keyvec.cast()),
                insert,
            )
            .map_or(core::ptr::null(), |r| r.as_ptr().cast())
        },
    }
};
