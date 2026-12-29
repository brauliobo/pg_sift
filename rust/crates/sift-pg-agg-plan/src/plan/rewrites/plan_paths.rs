#![cfg(feature = "host-pg")]
use super::path_build::{make_path_impl, postgres_path_for, price_distinct_sorts_impl};
use crate::hooks::{sift_agg_forced, sift_agg_two_dim_deferred};
use crate::hooks::{
    sift_agg_gen_fits, sift_agg_join_parallel_safe, sift_agg_par_add_path, sift_agg_price_preagg,
    sift_agg_rels_have_index, sift_agg_spec_path_avgs, sift_agg_threads_price,
};
use crate::hooks::{sift_agg_open_scan_ok, sift_agg_spec_batch_fits};
use crate::hooks::{sift_store_ops_at, sift_store_ops_count};
use crate::ile::host_spec;
use crate::ile::keys_src::sift_agg_rel_sources_alloc;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_COST, AGG_REFUSE_FORMAT, CAggPlan, RELOPT_JOINREL,
    RELOPT_OTHER_MEMBER_REL, SIFT_AGG_ARM_SEARCH, SIFT_AGG_ARM_SINGLE, agg_ext_piped,
};
use crate::plan::bridge::pg::{
    bms_membership, bms_singleton_member, lappend, list_concat_copy, list_make1, list_make3,
    list_to_vec,
};
use crate::plan::consts::AGG_REFUSE_NO_SOURCE;
use crate::plan::fuse::api::sift_agg_fuse_plan_ok;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::read;
use crate::plan::host::fields::{
    FD_SIFTSCOPEOPS_TOPK_PATHS, FD_SIFTSCOPEOPS_UPPER_PATHS, FD_SIFTSTOREOPS_SCOPE,
};
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::snapshot;
use crate::plan::ir::emit_cost::{sift_agg_plan_scan_cost, sift_agg_star_pass_cost};
use crate::plan::ir::extract_grain::distinct_paths_impl;
use crate::plan::join::push::join_push_paths_impl;
use crate::plan::node::misc::sift_agg_numeric_paths;
use crate::plan::pb::exports::card::{
    sift_agg_aggs_row_cost, sift_agg_open_cost, sift_agg_quals_sel, sift_agg_reported_groups,
    sift_agg_source_group_path,
};
use crate::plan::pb::exports::{
    sift_agg_arm_plan_note, sift_agg_arm_priced_spill, sift_agg_arm_refused_rows,
    sift_agg_group_spill_cost, sift_agg_normal_cost, sift_agg_refuse,
};
use crate::plan::pb::refuse;
use crate::plan::rewrites::partition::partition_paths_impl;
use crate::plan::rewrites::plan::outputs_as_written_impl;
use crate::plan::scope::plan_path::emit::{
    sift_agg_scope_detach_summary_paths, sift_agg_scope_reattach_summary_paths,
    sift_agg_scope_restore_skip_preagg,
};
use crate::plan::tail::order_paths::order_paths_impl;
use crate::plan::tail::topk_hooks::{limit_of_impl, topk_paths_impl};
use crate::plan::tail::topn_rows::add_rows_paths_impl;
use crate::plan::unnest::exists::plan::unnest_exists_paths_impl;
use crate::plan::unnest::plan_cost::{
    sift_agg_unnest_floor_groups, sift_agg_unnest_native_wins, sift_agg_unnest_rows,
    unnest_upper_paths_impl,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_planner::analytical_plan::{
    single_adjust_dead_dim_cost, single_format_lacks, single_prune_share_ppm,
};
use sift_vec::cte_plan::plan::{
    join_path_finalize_costs, join_path_group_counts, scale_preagg_extra_total,
};
fn refuse_single_rows(why: u32, msg: &[u8], tuples: f64) -> Result<(), SiftError> {
    let _ = unsafe {
        sift_agg_arm_refused_rows(
            (SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast(),
            (u64::from(why)) as u32,
            (msg.as_ptr().cast_mut()).cast(),
            tuples,
        )
    }?;
    Ok(())
}
fn format_lacks(p: &CAggPlan) -> Option<&'static [u8]> {
    unsafe {
        let ho = !p.ops.is_null();
        let (hz, ho_ord, hj, zbits, obits, jbits, pbits) = if ho {
            let o0 = nodes::store_ops(p.ops.cast());
            let o1 = nodes::features(p.ops.cast());
            (
                o0[0] != 0,
                o0[1] != 0,
                o0[2] != 0,
                o1[0],
                o1[1],
                o1[2],
                o1[3],
            )
        } else {
            (false, false, false, 0, 0, 0, 0)
        };
        let iu = !p.spec.ext.is_null() && (*p.spec.ext).unnest;
        let open_ok = if ho && !hz {
            sift_agg_open_scan_ok(&raw const p.spec)
        } else {
            true
        };
        let bcols = (zbits >> 32) as i32;
        let batch_fits =
            !hz || bcols == 0 || { sift_agg_spec_batch_fits(&raw const p.spec, bcols) };
        let scan_rows_ok = ho_ord && ((obits >> 8) & 1) != 0;
        let par_ok = ho
            && if iu {
                hj && ((jbits >> 4) & 1) != 0
            } else {
                (pbits & 1) != 0
            };
        use sift_planner::analytical_plan::FormatLackCode;
        match single_format_lacks(ho, hz, open_ok, batch_fits, p.is_table, p.spec.text_indexoid != 0, hz && (zbits & 1) != 0, agg_ext_piped(p.spec.ext), hz && ((zbits >> 1) & 1) != 0, p.spec.rows, scan_rows_ok, iu, hj, p.spec.par_strategy != 0, par_ok) {
        FormatLackCode::Ok => None,
        FormatLackCode::NoOps => Some(b"the index holds nothing this library reads\0"),
        FormatLackCode::NoZoneOpenOnly => Some(
            b"the format reads whole batches: no condition, computed column, FILTER or generic aggregate\0",
        ),
        FormatLackCode::BatchTooManyCols => Some(b"more columns than a batch of the format holds\0"),
        FormatLackCode::TableText => Some(b"a text search of a sift_table\0"),
        FormatLackCode::TableStar => Some(b"a dimension joined to a sift_table\0"),
        FormatLackCode::OrderRows => Some(b"the rows of an ORDER BY .. LIMIT\0"),
        FormatLackCode::JsonbUnnest => Some(b"an unnest of a jsonb array\0"),
        FormatLackCode::ParallelScan => Some(b"a parallel scan\0"),
    }
    }
}
pub fn add_join_path_impl(
    p: *mut CAggPlan,
    group_exprs: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
    child_paths: *mut sift_abi::PgNode,
    mut extra_startup: f64,
    mut extra_total: f64,
    pg_rows: f64,
) -> Result<(), SiftError> {
    unsafe {
        let ap = &mut *p;
        let root = ap.root.cast::<sift_abi::PgNode>();
        let rel = ap.rel;
        let out_rel = ap.out;
        let parse = read::planner_parse(root).cast::<sift_abi::PgNode>();
        let tuples = f64::from_bits(nodes::relation_cost(rel.cast())[1]);
        let input_rows = if !ap.xseed.is_null() && (*ap.xseed).elem.semi {
            pg_rows
        } else {
            f64::from_bits(invoke::f64_ptr_f64(
                sift_agg_unnest_rows as *mut sift_abi::PgNode,
                p.cast(),
                pg_rows.to_bits(),
            )?)
        };
        let num_paths = invoke::ptr_ptr(
            sift_agg_numeric_paths as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
        )?;
        let path_avgs = sift_agg_spec_path_avgs(&ap.spec);
        let postgres = path_avgs > 0 || !num_paths.is_null();
        ap.spec.lock_k = if child_paths.is_null() && ap.spec.ext.is_null() && ap.spec.nparts == 0 {
            limit_of_impl(parse)?
        } else {
            0
        };
        if let Some(lack) = format_lacks(ap) {
            refuse_single_rows(AGG_REFUSE_FORMAT, lack, tuples)?;
            return Ok(());
        }
        let floor_g = f64::from_bits(invoke::f64_ptr_f64(
            sift_agg_unnest_floor_groups as *mut sift_abi::PgNode,
            p.cast(),
            pg_rows.to_bits(),
        )?);
        let sg_est =
            crate::plan::pb::price::sets_groups_rs(p.cast(), group_exprs.cast(), input_rows, true)?;
        let sg_raw = crate::plan::pb::price::sets_groups_rs(
            p.cast(),
            group_exprs.cast(),
            input_rows,
            false,
        )?;
        let (g_ok, groups, held) =
            join_path_group_counts(sift_vec::cte_plan::plan::JoinPathGroupCountsArgs {
                nkeys: ap.spec.nkeys,
                nsets: ap.spec.nsets,
                floor_groups: floor_g,
                sets_groups_est: sg_est,
                sets_groups_raw: sg_raw,
                postgres,
                nparts: ap.spec.nparts,
                has_text: !ap.text.is_null(),
            });
        if !g_ok {
            return Ok(());
        }
        if invoke::bool_ptr_f64(
            sift_agg_gen_fits as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
            held.to_bits(),
        )? == 0
        {
            let msg =
                b"the states of a generic aggregate for the groups pass the hash memory limit\0";
            refuse_single_rows(AGG_REFUSE_AGGREGATE, msg, tuples)?;
            return Ok(());
        }
        if !ap.text.is_null() {
            let relid = read::relopt_relid(rel) & 0xFFFF;
            let tsel = f64::from_bits(invoke::f64_ptr_ptr_int(
                sift_agg_quals_sel as *mut sift_abi::PgNode,
                root,
                ap.text_quals.cast(),
                relid,
            )?);
            if sift_agg_search_key_first((root).cast(), (rel).cast(), tuples * tsel)
                .map(u64::from)?
                != 0
            {
                let msg = b"a scan of a btree on the other conditions reads fewer rows than the scan walks postings\0";
                let _ = invoke::void_ptr_u32_ptr_f64_f64(
                    sift_agg_refuse as *mut sift_abi::PgNode,
                    SIFT_AGG_ARM_SEARCH.as_ptr().cast_mut().cast(),
                    u64::from(AGG_REFUSE_COST),
                    msg.as_ptr().cast_mut().cast(),
                    0.0f64.to_bits(),
                    (-1.0f64).to_bits(),
                )?;
                return Ok(());
            }
        }
        let pg_path = if !ap.numeric_fallback.is_null() {
            ap.numeric_fallback.cast()
        } else if postgres {
            let inp = if !ap.pg_input.is_null() {
                ap.pg_input
            } else {
                rel
            };
            let tgt = nodes::relation_target(out_rel.cast())[0] as usize as *mut sift_abi::PgNode;
            postgres_path_for(root, inp.cast(), out_rel.cast(), tgt, having, groups, false)?
        } else {
            ptr::null_mut::<c_void>().cast()
        };
        if postgres && pg_path.is_null() {
            return Ok(());
        }
        let rep_g = sift_agg_reported_groups(p.cast(), (group_exprs).cast(), groups)?;
        let h_sel = if having.is_null() {
            1.0
        } else {
            f64::from_bits(invoke::f64_ptr_ptr_int(
                sift_agg_quals_sel as *mut sift_abi::PgNode,
                root,
                having,
                0,
            )?)
        };
        let cpaths = if !pg_path.is_null() {
            if !child_paths.is_null() {
                list_concat_copy(child_paths, list_make1(pg_path)?)?
            } else {
                list_make1(pg_path)?
            }
        } else {
            child_paths
        };
        let gm = snapshot::plan_methods().group;
        let cp = make_path_impl(
            out_rel.cast(),
            gm.cast(),
            0.0,
            0.0,
            rep_g * h_sel,
            ptr::null_mut(),
            ptr::null_mut(),
            cpaths,
        )?;
        crate::plan::scope::route_plan::plan::route_attach_impl(p.cast())?;
        let mut agg_rows = input_rows;
        let (mut cp_st, mut cp_tot) = (0.0f64, 0.0f64);
        let _ = invoke::void_ptr_f64_ptr_ptr(
            sift_agg_plan_scan_cost as *mut sift_abi::PgNode,
            p.cast(),
            groups.to_bits(),
            (&raw mut cp_st).cast(),
            (&raw mut cp_tot).cast(),
        )?;
        set::path_cost(cp, cp_st.to_bits(), cp_tot.to_bits());
        ap.spec.prune_share_ppm = if !ap.scan.is_null() {
            single_prune_share_ppm(f64::from_bits(
                nodes::range_prune(ap.scan.cast_mut().cast())[0],
            ))
        } else {
            0
        };
        let mut preagg_scale = 1.0f64;
        let arms_noted = refuse::arms_noted();
        if !crate::plan::scope::plan_path::emit::out_has_summary_path_impl(out_rel.cast())?
            || arms_noted
        {
            agg_rows = f64::from_bits(invoke::f64_ptr_ptr_u32_ptr_ptr_f64_f64_ptr_ptr(
                sift_agg_price_preagg as *mut sift_abi::PgNode,
                root,
                rel.cast(),
                u64::from(ap.relid),
                (&raw mut ap.spec).cast(),
                ap.scan.cast_mut().cast(),
                groups.to_bits(),
                agg_rows.to_bits(),
                cp,
                (&raw mut preagg_scale).cast(),
            )?);
        }
        extra_total = scale_preagg_extra_total(
            ap.spec.derived_preagg != 0,
            !ap.elem_rel.is_null(),
            extra_startup,
            extra_total,
            preagg_scale,
        );
        let cp1 = nodes::path_cost(cp.cast());
        let force = snapshot::planner_settings().flags & 2 != 0;
        if !ap.elem_rel.is_null()
            && !force
            && invoke::bool_ptr_f64(
                sift_agg_unnest_native_wins as *mut sift_abi::PgNode,
                p.cast(),
                cp1[1],
            )? != 0
        {
            return Ok(());
        }
        if ap.spec.derived_list_uncovered_share < 1.0 && ap.spec.topk == 0 && ap.dead_dim_idx >= 0 {
            let rkind = ((nodes::relation(rel.cast())[0] >> 16) & 0xFF) as u32;
            let mode = if ap.is_table || rkind == crate::plan::abi::rewrite::RELOPT_BASEREL {
                1
            } else {
                0
            };
            if sift_agg_two_dim_deferred(&raw const ap.spec, mode) == ap.dead_dim_idx {
                let (ns, nt) = single_adjust_dead_dim_cost(
                    ap.spec.derived_list_uncovered_share,
                    ap.dead_dim_startup,
                    ap.dead_dim_total,
                    extra_startup,
                    extra_total,
                );
                extra_startup = ns;
                extra_total = nt;
            }
        }
        let aggs_rc =
            sift_agg_aggs_row_cost((root).cast(), ((&raw const ap.spec).cast_mut()).cast())?;
        let mut passes = 1.0f64;
        let passes_extra = f64::from_bits(invoke::f64_ptr_ptr_f64_ptr(
            sift_agg_star_pass_cost as *mut sift_abi::PgNode,
            ap.spec.ext.cast(),
            child_paths,
            (f64::from_bits(cp1[2]) + aggs_rc * agg_rows).to_bits(),
            (&raw mut passes).cast(),
        )?);
        if passes_extra < 0.0 {
            return Ok(());
        }
        let mut need = 0.0f64;
        let spill = f64::from_bits(invoke::f64_ptr_f64_f64_ptr(
            sift_agg_group_spill_cost as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
            held.to_bits(),
            agg_rows.to_bits(),
            (&raw mut need).cast(),
        )?);
        let max_par = snapshot::planner_settings().max_workers as i32;
        let (fin_st, fin_tot, groups_est, try_par, par_safe_base) =
            join_path_finalize_costs(sift_vec::cte_plan::plan::JoinPathFinalizeCostsArgs {
                startup_in: f64::from_bits(cp1[1]),
                total_in: f64::from_bits(cp1[2]),
                aggs_row_cost: aggs_rc,
                agg_rows,
                extra_startup,
                extra_total,
                passes_extra,
                spill,
                groups,
                has_num_paths: !num_paths.is_null(),
                has_ext: !ap.spec.ext.is_null(),
                path_avgs,
                postgres,
                max_par_workers: max_par,
                has_parent_root: !read::planner_parent(root).is_null(),
            });
        ap.spec.groups_est = groups_est;
        set::path_cost(cp, fin_st.to_bits(), fin_tot.to_bits());
        let serial_total = sift_agg_forced(fin_tot);
        let open_c = f64::from_bits(invoke::f64_ptr_ptr_ptr_u32_bool(
            sift_agg_open_cost as *mut sift_abi::PgNode,
            root,
            rel.cast(),
            (&raw const ap.spec).cast_mut().cast(),
            u64::from(ap.relid),
            u64::from(ap.is_table),
        )?);
        let _ = invoke::void_ptr_ptr_ptr_ptr_f64_f64_ptr(
            sift_agg_threads_price as *mut sift_abi::PgNode,
            root,
            rel.cast(),
            (&raw const ap.spec).cast_mut().cast(),
            ap.scan.cast_mut().cast(),
            groups.to_bits(),
            (open_c + extra_startup + passes_extra + spill).to_bits(),
            cp,
        )?;
        ap.spec.serial_because = if try_par {
            let as_w = outputs_as_written_impl(p, having)?;
            invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64_f64_ptr_f64_bool(
                sift_agg_par_add_path as *mut sift_abi::PgNode,
                root,
                rel.cast(),
                out_rel.cast(),
                (&raw const ap.spec).cast_mut().cast(),
                ap.scan.cast_mut().cast(),
                gm.cast(),
                ap.scan_tlist.cast(),
                having,
                groups.to_bits(),
                serial_total.to_bits(),
                sift_agg_forced(extra_startup).to_bits(),
                child_paths,
                passes.to_bits(),
                u64::from(as_w),
            )?
            .cast()
        } else {
            ptr::null()
        };
        if ap.par_only {
            return Ok(());
        }
        let psafe = par_safe_base
            && !(max_par > 0 && ap.spec.serial_because.is_null())
            && invoke::bool_ptr_ptr_ptr_ptr_ptr_ptr(
                sift_agg_join_parallel_safe as *mut sift_abi::PgNode,
                root,
                rel.cast(),
                out_rel.cast(),
                (&raw const ap.spec).cast_mut().cast(),
                having,
                child_paths,
            )? != 0;
        let old_pa = (nodes::path(cp.cast())[0] >> 16) & 1;
        set::parallelism(cp, old_pa | (u64::from(psafe) << 1), 0);
        ap.spec.date_range_raises = false;
        ap.spec.fuse_paths_flags = 0;
        let p0 = nodes::planner(root.cast());
        let p1 = nodes::planner_relations(root.cast());
        let p4 = nodes::planner_global(root.cast());
        let q0 = nodes::query(parse);
        let q1 = nodes::grouping(parse);
        let q3 = nodes::dependencies(parse);
        if p0[1] == 0
            && q1[3] == 0
            && q3[0] == 0
            && p4[2] == 0
            && ((q0[0] >> 2) & 1) == 0
            && bms_membership(p1[1] as usize as *mut sift_abi::PgBitmapset) == 1
        {
            ap.spec.may_raise = false;
        } else {
            ap.spec.may_raise = invoke::bool_ptr_ptr_ptr(
                sift_agg_fuse_plan_ok as *mut sift_abi::PgNode,
                root,
                (&raw const ap.spec).cast_mut().cast(),
                (&raw mut ap.spec.date_range_raises).cast(),
            )? == 0;
        }
        let pk = host_spec::spec_pack_impl(&raw const ap.spec)?;
        set::custom_private(cp, list_make3(pk, ap.scan_tlist.cast(), having)?);
        ap.spec.serial_because = ptr::null();
        ap.spec.lock_k = 0;
        ap.spec.derived_preagg = 0;
        ap.spec.derived_preagg_cube1 = 0;
        ap.spec.derived_list_preagg = 0;
        ap.spec.derived_list_uncovered_share = 0.0;
        ap.spec.derived_list_veto = ptr::null_mut();
        ap.spec.derived_quals_implied = false;
        ap.spec.prune_share_ppm = 0;
        let cp_tot_fin = f64::from_bits(read::path_total(cp));
        if arms_noted {
            let norm_c = f64::from_bits(invoke::f64_ptr_f64(
                sift_agg_normal_cost as *mut sift_abi::PgNode,
                out_rel.cast(),
                (-1.0f64).to_bits(),
            )?);
            let detail = if spill > 0.0 {
                catalog::hash_limit(held.to_bits(), (need / 1024.0).to_bits())?
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            let _ = sift_agg_arm_priced_spill(
                (SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast(),
                tuples,
                cp_tot_fin,
                norm_c,
                spill,
                (detail).cast(),
            )?;
            let _ = sift_agg_arm_plan_note(
                (SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast(),
                p.cast(),
                cp_tot_fin,
                input_rows,
            )?;
        }
        crate::ile::util::force_price_impl(cp)?;
        let _ = catalog::add_path(out_rel.cast(), cp)?;
        Ok(())
    }
}
pub fn add_group_path_impl(
    p: *mut CAggPlan,
    output_rel: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let rows = unsafe {
        (*p).out = output_rel.cast();
        f64::from_bits(nodes::relation_cost((*p).rel.cast())[0])
    };
    add_join_path_impl(p, group_exprs, having, ptr::null_mut(), 0.0, 0.0, rows)
}
pub fn scan_paths_impl(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut nsrc: c_int = 0;
    let srcs = invoke::ptr_ptr_ptr_ptr(
        sift_agg_rel_sources_alloc as *mut sift_abi::PgNode,
        root,
        input_rel,
        (&raw mut nsrc).cast(),
    )?;
    if nsrc == 0 {
        let _ = invoke::void_ptr_u32_ptr_f64_f64(
            sift_agg_refuse as *mut sift_abi::PgNode,
            SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut().cast(),
            u64::from(AGG_REFUSE_NO_SOURCE),
            ptr::null_mut(),
            0.0f64.to_bits(),
            (-1.0f64).to_bits(),
        )?;
    } else if !extra.is_null() && (nodes::planner_global(root.cast())[0] >> 32) as i32 > 0 {
        price_distinct_sorts_impl(root, output_rel)?;
    }
    for i in 0..nsrc {
        let sp = nodes::source_at(srcs, i as u64);
        let _ = unsafe {
            sift_agg_source_group_path(
                (root).cast(),
                (input_rel).cast(),
                (output_rel).cast(),
                (sp).cast(),
                (extra).cast(),
                (group_exprs).cast(),
            )
        }?;
    }
    Ok(())
}
#[derive(Copy, Clone)]
struct RootRelMask {
    epoch: u64,
    root: usize,
    tested: u64,
    has_idx: u64,
}

impl RootRelMask {
    const fn zero() -> Self {
        Self {
            epoch: 0,
            root: 0,
            tested: 0,
            has_idx: 0,
        }
    }
}

fn relids_have_index_fast(
    root: *mut sift_abi::PgNode,
    relids: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if relids.is_null() {
        return Ok(false);
    }
    let words = unsafe { sift_pg_sys::pg_bitmap_words(relids.cast()) };
    let epoch = snapshot::ast_memo_gen();
    if epoch != 0 && words.len() == 1 {
        let mask = words[0] as u64;
        if mask == 0 {
            return Ok(false);
        }
        let root_key = root as usize;
        let slot = ((root_key >> 6) ^ (root_key >> 13)) & 15;
        sift_pg_base::pg_backend_local! {
            static MASK_CACHE: core::cell::RefCell<[RootRelMask; 16]> =
                const { core::cell::RefCell::new([RootRelMask::zero(); 16]) };
        }
        let cached = MASK_CACHE.with(|c| {
            let e = c.borrow()[slot];
            if e.epoch == epoch && e.root == root_key {
                if (e.has_idx & mask) != 0 {
                    Some(true)
                } else if (e.tested & mask) == mask {
                    Some(false)
                } else {
                    None
                }
            } else {
                None
            }
        });
        if let Some(hit) = cached {
            return Ok(hit);
        }
        let res = invoke::bool_ptr_ptr(
            sift_agg_rels_have_index as *mut sift_abi::PgNode,
            root,
            relids,
        )? != 0;
        MASK_CACHE.with(|c| {
            let mut arr = c.borrow_mut();
            let e = &mut arr[slot];
            if e.epoch != epoch || e.root != root_key {
                *e = RootRelMask {
                    epoch,
                    root: root_key,
                    tested: 0,
                    has_idx: 0,
                };
            }
            if !res {
                e.tested |= mask;
            } else if mask.is_power_of_two() {
                e.tested |= mask;
                e.has_idx |= mask;
            }
        });
        return Ok(res);
    }
    Ok(invoke::bool_ptr_ptr(
        sift_agg_rels_have_index as *mut sift_abi::PgNode,
        root,
        relids,
    )? != 0)
}

pub fn upper_paths_impl(
    root: *mut sift_abi::PgNode,
    stage: u32,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ur = snapshot::planner_constants();
    if stage == ur.distinct as u32 {
        distinct_paths_impl(root.cast(), input_rel.cast(), output_rel.cast())?;
        return Ok(());
    }
    let scope_callbacks = |field| {
        (0..sift_store_ops_count())
            .map(move |i| {
                let scope = field_pointer(sift_store_ops_at(i), FD_SIFTSTOREOPS_SCOPE);
                field_pointer(scope, field)
            })
            .filter(|callback| !callback.is_null())
    };
    if stage == ur.ordered as u32 {
        if snapshot::planner_settings().flags & 1 != 0 {
            topk_paths_impl(root, input_rel, output_rel)?;
            add_rows_paths_impl(root, input_rel, output_rel)?;
        }
        for callback in scope_callbacks(FD_SIFTSCOPEOPS_TOPK_PATHS) {
            invoke::void_ptr_ptr_ptr(callback.cast(), root, input_rel, output_rel)?;
        }
        return Ok(());
    }
    if stage != ur.group_agg as u32 {
        return Ok(());
    }
    crate::plan::pb::rules::note_normal_rs(output_rel.cast())?;
    let ir0 = nodes::relation(input_rel.cast());
    let is_dummy = ((ir0[0] >> 48) & 1) != 0;
    let kind = ((ir0[0] >> 16) & 0xFF) as u32;
    if is_dummy {
        let msg = b"PostgreSQL proved the input holds no row\0";
        let tups = nodes::relation_cost(input_rel)[1];
        let _ = unsafe {
            sift_agg_arm_refused_rows(
                (SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast(),
                (u64::from(AGG_REFUSE_COST)) as u32,
                (msg.as_ptr().cast_mut()).cast(),
                f64::from_bits(tups),
            )
        }?;
    } else if kind == RELOPT_JOINREL {
        if relids_have_index_fast(root, ir0[1] as usize as *mut sift_abi::PgNode)? {
            let group_exprs = crate::plan::pb::core::group_exprs_of_rs(root.cast())?;
            for callback in scope_callbacks(FD_SIFTSCOPEOPS_UPPER_PATHS) {
                invoke::void_ptr_ptr_ptr_ptr(callback.cast(), root, input_rel, output_rel, extra)?;
            }
            let mut prev_skip: *const sift_abi::PgNode = ptr::null();
            let summary_scopes = invoke::ptr_ptr_ptr(
                sift_agg_scope_detach_summary_paths as *mut sift_abi::PgNode,
                output_rel,
                (&raw mut prev_skip).cast(),
            )?;
            let res = (|| -> Result<(), SiftError> {
                crate::plan::join::plan::lookup::lookup_paths_impl(
                    root.cast(),
                    input_rel.cast(),
                    output_rel.cast(),
                    extra,
                    group_exprs.cast(),
                )?;
                unnest_upper_paths_impl(root.cast(), input_rel.cast(), output_rel.cast(), extra)?;
                join_push_paths_impl(
                    root.cast(),
                    input_rel.cast(),
                    output_rel.cast(),
                    extra.cast(),
                )?;
                Ok(())
            })();
            let _ = invoke::void_ptr(
                sift_agg_scope_restore_skip_preagg as *mut sift_abi::PgNode,
                prev_skip.cast_mut(),
            );
            res?;
            if !summary_scopes.is_null() {
                let _ = invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_scope_reattach_summary_paths as *mut sift_abi::PgNode,
                    root,
                    output_rel,
                    summary_scopes,
                    prev_skip.cast_mut(),
                )?;
            }
        }
    } else if crate::plan::pb::core::plan_shape_rs(
        root.cast(),
        input_rel.cast(),
        output_rel.cast(),
    )? {
        let mut group_exprs = ptr::null_mut::<c_void>();
        let raw_ge = crate::plan::pb::core::group_exprs_of_rs(root.cast())?;
        for e in list_to_vec(raw_ge.cast())? {
            let adj = if kind != RELOPT_OTHER_MEMBER_REL {
                e
            } else {
                let top_id = bms_singleton_member(nodes::lateral_relations(input_rel)[1].cast())?;
                let top_rel = catalog::base_rel(root, top_id as u64)?;
                (catalog::adjust_appendrel(
                    root,
                    e as usize as *mut sift_abi::PgNode,
                    input_rel,
                    top_rel,
                )?) as usize as u64
            };
            group_exprs = lappend(group_exprs.cast(), adj)?.cast();
        }
        let ps = read::relopt_scheme(input_rel);
        let inh = !ps.is_null()
            && ((nodes::rte(catalog::planner_rte(ir0[0] & 0xFFFF, root)?)[0] >> 16) & 1) != 0;
        if inh {
            partition_paths_impl(root, input_rel, output_rel, extra, group_exprs.cast())?;
        } else {
            unnest_exists_paths_impl(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
                extra.cast(),
                group_exprs.cast(),
            )?;
            crate::plan::join::plan::lookup::lookup_paths_impl(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
                extra,
                group_exprs.cast(),
            )?;
            scan_paths_impl(root, input_rel, output_rel, extra, group_exprs.cast())?;
        }
    }
    order_paths_impl(root, output_rel)
}

pub(crate) fn subquery_scope_upper_paths(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if read::relopt_subroot(input_rel).is_null() {
        return Ok(());
    }
    for i in 0..sift_store_ops_count() {
        let scope = field_pointer(sift_store_ops_at(i), FD_SIFTSTOREOPS_SCOPE);
        let cb = field_pointer(scope, FD_SIFTSCOPEOPS_UPPER_PATHS);
        if !cb.is_null() {
            invoke::void_ptr_ptr_ptr_ptr(cb.cast(), root, input_rel, output_rel, extra)?;
        }
    }
    Ok(())
}
