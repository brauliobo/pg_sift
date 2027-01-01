#[cfg(feature = "host-pg")]
use crate::agg::plan::group::root;
use crate::agg::plan::{
    common::{c_slice, c_slice_mut, req_mut},
    group::{distinct_tiered as tiered, distinct_u64 as distinct, du64_grouped as grouped},
};
#[cfg(feature = "host-pg")]
use crate::agg::plan::{
    group::driver,
    node::{rs_out, rs_void},
};
use sift_pg_agg_exec::host::PlanGroupHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_GROUP: PlanGroupHooks = unsafe {
    PlanGroupHooks {
        sift_rs_tiered_add_slow: |ts, flat, budget, acc, gid, val, stats| {
            acc.as_mut()
                .map_or(0, |a| tiered::add_slow(ts.as_mut(), flat.as_mut(), budget, a, gid, val, stats.as_mut()))
        },
        sift_rs_tiered_bytes: |set| set.as_ref().map_or(0, |s| s.0.bytes()),
        sift_rs_tiered_create: |budget| Box::into_raw(tiered::sift_rs_tiered_create(budget)),
        sift_rs_tiered_drain_collect: |ts, acc, out, n| {
            acc.as_mut().map_or(0, |a| tiered::drain_collect(ts.as_mut(), a, c_slice_mut(out, n as usize)))
        },
        sift_rs_tiered_drop: crate::agg::plan::group::distinct_tiered::sift_rs_tiered_drop,
        sift_tiered_finalize: |acc| {
            if let Some(a) = acc.as_mut() {
                tiered::tiered_finalize(a)
            }
        },
        sift_du64_dedup_slice: |dst, cap, src, n| {
            distinct::sift_du64_dedup_slice(c_slice_mut(dst, cap as usize), c_slice(src, n as usize))
        },
        sift_du64_rehash: |dst, cap, src, n| {
            distinct::sift_du64_rehash(c_slice_mut(dst, cap as usize), c_slice(src, n as usize))
        },
        sift_du64g_dedup_bucket: |dst, cap, src, n| {
            distinct::sift_du64g_dedup_bucket(c_slice_mut(dst, cap as usize), c_slice_mut(src, n as usize))
        },
        sift_du64g_rehash: |dst, cap, src, n| {
            distinct::sift_du64g_rehash(c_slice_mut(dst, cap as usize), c_slice(src, n as usize))
        },
        sift_rs_du64_add: |d, values, n| d.as_mut().map_or(0, |set| set.0.add_batch(c_slice(values, n as usize))),
        sift_rs_du64_bytes: |set| set.as_ref().map_or(0, |s| s.0.bytes()),
        sift_rs_du64_bytes_after: |d, n| d.as_ref().map_or(0, |set| set.0.bytes_after(n)),
        sift_rs_du64_count: |set| set.as_ref().map_or(0, |s| s.0.count()),
        sift_rs_du64_create: |budget| Box::into_raw(distinct::sift_rs_du64_create(budget)),
        sift_rs_du64_drop: crate::agg::plan::group::distinct_u64::sift_rs_du64_drop,
        sift_rs_du64_iter_next: |d, cursor, out| {
            let (Some(d), Some(cursor), Some(out)) = (d.as_ref(), cursor.as_mut(), out.as_mut()) else { return false };
            let Some(value) = d.0.iter_next(cursor) else { return false };
            *out = value;
            true
        },
        #[cfg(feature = "host-pg")]
        group_group_hash: |a0, a1, a2, a3| {
            let Some(set) = a0.as_ref() else { return 0 };
            let len = if set.wide {
                a2 as usize
            } else if set.packed {
                16
            } else {
                8
            };
            driver::group_group_hash(set, c_slice(a1.cast(), len), a3)
        },
        #[cfg(feature = "host-pg")]
        nan_rule: crate::agg::plan::group::driver::nan_rule,
        #[cfg(feature = "host-pg")]
        sift_rs_group_fold_row: |g, a, acc, v, v2, row, err| {
            sift_pg_base::guard::run_ffi(err, || {
                driver::fold::fold_row_inner(&mut *g, &*a, &mut *acc, v.as_ref(), v2.as_ref(), row)
            })
        },
        #[cfg(feature = "host-pg")]
        sift_rs_group_merge_acc: |g, a, d, b, err| {
            sift_pg_base::guard::run_ffi(err, || driver::group_merge_acc_run(&mut *g, &*a, &mut *d, &*b))
        },
        #[cfg(feature = "host-pg")]
        sift_rs_group_update_set: |g, only, bs, keys, args, err| {
            sift_pg_base::guard::run_ffi(err, || {
                let spec = &*(*g).spec;
                driver::group_update_set_run(
                    &mut *g,
                    only,
                    &*bs,
                    c_slice(keys.cast(), spec.keys.len()),
                    c_slice(args.cast(), spec.vectors()),
                )
            })
        },
        sift_rs_du64g_add_batch: |d, g, v, n, st, out| {
            let set = req_mut(d.as_mut(), "sift_rs_du64g_add_batch")?;
            let done = req_mut(out.as_mut(), "sift_rs_du64g_add_batch: done_out")?;
            *done = if g.is_null() || v.is_null() {
                0
            } else {
                grouped::add_batch(set, c_slice(g, n as usize), c_slice(v, n as usize), st.as_mut())?
            };
            Ok(())
        },
        sift_rs_du64g_bytes: |set| set.as_ref().map_or(0, |s| s.0.bytes()),
        sift_rs_du64g_create: |budget, cap| Box::into_raw(grouped::sift_rs_du64g_create(budget, cap)),
        sift_rs_du64g_drop: crate::agg::plan::group::du64_grouped::sift_rs_du64g_drop,
        sift_rs_du64g_groups_next: |set, cursor, gid, value| {
            grouped::cursor_next_pair(set.as_ref(), cursor.as_mut(), gid.as_mut(), value.as_mut(), |d, c| {
                d.groups_next(c)
            })
        },
        sift_rs_du64g_groups_prepare: |set, limit, stats, err| {
            sift_pg_base::guard::run_ffi(err, || {
                grouped::prepare_groups(req_mut(set.as_mut(), "sift_rs_du64g_groups_prepare")?, limit, stats.as_mut())
            })
        },
        sift_rs_du64g_pairs_next: |set, cursor, gid, value| {
            grouped::cursor_next_pair(set.as_ref(), cursor.as_mut(), gid.as_mut(), value.as_mut(), |d, c| {
                d.pairs_next(c)
            })
        },
        sift_rs_du64g_pairs_prepare: |set, limit, stats, err| {
            sift_pg_base::guard::run_ffi(err, || {
                grouped::prepare_pairs(req_mut(set.as_mut(), "sift_rs_du64g_pairs_prepare")?, limit, stats.as_mut())
            })
        },
        sift_rs_du64g_set_budget: |d, n| {
            if let Some(d) = d.as_mut() {
                d.0.set_budget(n)
            }
        },
        #[cfg(feature = "host-pg")]
        sift_genkey_bytes: |a0| crate::agg::plan::group::generic_keys::sift_genkey_bytes(PgRef::from_raw(a0.cast())),
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_bytes: |a0| crate::agg::plan::group::genkeys::sift_agg_genkeys_bytes(&*a0.cast()),
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_equal: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_equal(&*a0.cast(), a1, || {
                let (left, a) = crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a2)?)?;
                *a2 = (*a2).add(left);
                let (right, b) = crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a3)?)?;
                *a3 = (*a3).add(right);
                Ok((a as usize, b as usize))
            })
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_get: |a0, a1, a2| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_get(&mut *a0.cast(), a1, || {
                let (next, value) =
                    crate::agg::plan::node::ca::deserialize_datum(sift_pg_base::pg::planner::live(*a2)?)?;
                Ok((value as usize, move || *a2 = (*a2).add(next)))
            })
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_hash: |a0, a1, a2| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_hash(&*a0.cast(), a1, a2)
        },
        #[cfg(feature = "host-pg")]
        genkeys_sift_agg_genkeys_is: |a0, a1| crate::agg::plan::group::genkeys::sift_agg_genkeys_is(a0.cast(), a1),
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_put: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_put(&*a0.cast(), a1, a2, &mut *a3)
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_reset: |a0| crate::agg::plan::group::genkeys::sift_agg_genkeys_reset(&mut *a0.cast()),
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_resolve: |a0, a1, a2, a3| {
            use crate::agg::plan::group::genkeys::{RsAggGenKeys, sift_agg_genkeys_resolve};
            use sift_pg_base::guard::{opt_slice, opt_slice_mut};
            let g = &*a0.cast::<RsAggGenKeys>();
            sift_agg_genkeys_resolve(g, opt_slice_mut(a1, g.key_count()), opt_slice(a2, g.key_count()), a3)
        },
        #[cfg(feature = "host-pg")]
        sift_agg_genkeys_vec_hash: |a0, a1, a2, a3| {
            crate::agg::plan::group::genkeys::sift_agg_genkeys_vec_hash(&*a0.cast(), a1, &*a2, a3)
        },
        #[cfg(feature = "host-pg")]
        group_grouped_slots: |g, set, n, keys| {
            rs_out(|| {
                use sift_pg_agg_exec::spill::rows::GroupHashes;
                let keys = c_slice(keys.cast(), (&*(*g).spec).keys.len());
                Ok(match driver::batch::grouped_slots_inner(&mut *g, &mut *set, n, keys)? {
                    GroupHashes::Inline => (*g).hash.as_ptr(),
                    GroupHashes::Wide => (*g).wb.hash,
                })
            })
        },
        #[cfg(feature = "host-pg")]
        group_merge_acc: |g, a, d, b| rs_void(|| driver::group_merge_acc_run(&mut *g, &*a, &mut *d, &*b)),
        #[cfg(feature = "host-pg")]
        group_presize_set: |g, set| rs_void(|| driver::batch::presize_set_inner(&*g, &mut *set)),
        #[cfg(feature = "host-pg")]
        sift_agg_group_finish: crate::agg::plan::group::node::sift_agg_group_finish,
        #[cfg(feature = "host-pg")]
        sift_agg_group_free: crate::agg::plan::group::node::sift_agg_group_free,
        #[cfg(feature = "host-pg")]
        sift_agg_group_may_overflow: |g| rs_out(|| driver::lifecycle::group_may_overflow_run(g.as_ref())),
        #[cfg(feature = "host-pg")]
        sift_agg_group_new: crate::agg::plan::group::node::sift_agg_group_new,
        #[cfg(feature = "host-pg")]
        sift_agg_group_new_within: crate::agg::plan::group::node::sift_agg_group_new_within,
        #[cfg(feature = "host-pg")]
        sift_agg_group_next: crate::agg::plan::group::node::sift_agg_group_next,
        #[cfg(feature = "host-pg")]
        sift_agg_group_scan_sink: |a0, a1, a2| {
            rs_void(|| driver::group_scan_sink_run(&mut *a0, a1, PgRef::from_raw(a2.cast())))
        },
        #[cfg(feature = "host-pg")]
        sift_agg_group_update: crate::agg::plan::group::node::sift_agg_group_update,
        #[cfg(feature = "host-pg")]
        sift_rs_build_batch_sel_mask: |src, n, dst, all| {
            let words = usize::from(n).div_ceil(64).min(root::VEC_WORDS);
            let mut mask = [0; root::VEC_WORDS];
            let (active, full) =
                root::build_batch_sel_mask((!src.is_null()).then(|| c_slice(src, words)), n, &mut mask);
            if let Some(out) = dst.cast::<[u64; root::VEC_WORDS]>().as_mut() {
                *out = mask
            }
            if let Some(out) = all.as_mut() {
                *out = full
            }
            active
        },
        #[cfg(feature = "host-pg")]
        sift_rs_stats_index_advice: |rel, slug, units, ddl| {
            if let (Some(s), Some(d)) = (root::cstr_opt(slug), root::cstr_opt(ddl)) {
                root::sift_rs_stats_index_advice(rel, s, units, d)
            }
        },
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
        sift_rs_stats_misses_sorted_order: |out, n| {
            root::sift_rs_stats_misses_sorted_order(c_slice_mut(out, n.max(0) as usize))
        },
        #[cfg(feature = "host-pg")]
        sift_rs_stats_rollup_miss: |rel, slug, fixable, scans, units| {
            if let Some(s) = root::cstr_opt(slug) {
                root::sift_rs_stats_rollup_miss(rel, s, fixable, scans, units)
            }
        },
    }
};
