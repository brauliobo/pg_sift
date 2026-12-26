//! Rust implementation of core aggregate planning (`plan_core`), replacing
//! `src/host_pg/agg_plan_pl_plan.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::client::fd_get;
use crate::plan::host::fields::{FD_SIFTSCOPEOPS_TOPK_PATHS, FD_SIFTSCOPEOPS_UPPER_PATHS};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::r3_plan_core::{
    single_adjust_dead_dim_cost, single_format_lacks, single_prune_share_ppm,
};
use sift_vec::cte_plan_ops::plan_core::{
    join_path_finalize_costs, join_path_group_counts, scale_preagg_extra_total,
};

use crate::hooks::sift_agg_forced;
use crate::hooks::sift_agg_two_dim_deferred;
use crate::hooks::{sift_agg_open_scan_ok, sift_agg_spec_batch_fits};
use crate::hooks::{sift_store_ops_at, sift_store_ops_count};

use super::path_build::{make_path_impl, postgres_path_for, price_distinct_sorts_impl};
use crate::hooks::{
    sift_agg_gen_fits, sift_agg_join_parallel_safe, sift_agg_par_add_path, sift_agg_price_preagg,
    sift_agg_rels_have_index, sift_agg_spec_path_avgs, sift_agg_threads_price,
};
use crate::ile::host_spec::sift_agg_spec_pack;
use crate::ile::keys_src::sift_agg_rel_sources_alloc;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::ile::util::sift_agg_force_price;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_COST, AGG_REFUSE_FORMAT, CAggPlan, RELOPT_JOINREL,
    RELOPT_OTHER_MEMBER_REL, SIFT_AGG_ARM_SEARCH, SIFT_AGG_ARM_SINGLE, agg_ext_piped,
};
use crate::plan::bridge::pg_ops::{
    bms_membership, bms_singleton_member, lappend, list_concat_copy, list_make1, list_make3,
    list_to_vec,
};
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::consts::AGG_REFUSE_NO_SOURCE;
use crate::plan::fuse::api::sift_agg_fuse_plan_ok;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::ir::emit_cost::{sift_agg_plan_scan_cost, sift_agg_star_pass_cost};
use crate::plan::ir::extract_grain::sift_agg_distinct_paths;
use crate::plan::join::plan::lookup::sift_agg_lookup_paths;
use crate::plan::join::push::sift_agg_join_push_paths;
use crate::plan::node::misc::sift_agg_numeric_paths;
use crate::plan::pb::exports::part2::{
    sift_agg_aggs_row_cost, sift_agg_open_cost, sift_agg_quals_sel, sift_agg_reported_groups,
    sift_agg_sets_groups, sift_agg_source_group_path,
};
use crate::plan::pb::exports::{
    sift_agg_arm_plan_note, sift_agg_arm_priced_spill, sift_agg_arm_refused_rows,
    sift_agg_group_exprs_of, sift_agg_group_spill_cost, sift_agg_normal_cost, sift_agg_note_normal,
    sift_agg_plan_shape, sift_agg_refuse,
};
use crate::plan::pb::refuse::sift_agg_arms_noted;
use crate::plan::rewrites::partition::partition_paths_impl;
use crate::plan::scope::plan_path::emit::{
    sift_agg_scope_detach_summary_paths, sift_agg_scope_out_has_summary_path,
    sift_agg_scope_reattach_summary_paths, sift_agg_scope_restore_skip_preagg,
};
use crate::plan::scope::route_plan::plan::sift_agg_scope_route_attach;
use crate::plan::tail::order_paths::order_paths_impl;
use crate::plan::tail::topk_hooks::{limit_of_impl, topk_paths_impl};
use crate::plan::tail::topn_rows::add_rows_paths_impl;
use crate::plan::unnest::exists::plan::sift_agg_unnest_exists_paths;
use crate::plan::unnest::plan_cost::{
    sift_agg_unnest_floor_groups, sift_agg_unnest_native_wins, sift_agg_unnest_rows,
    sift_agg_unnest_upper_paths,
};

use super::plan_core::outputs_as_written_impl;

fn refuse_single_rows(why: u32, msg: &[u8], tuples: f64) -> Result<(), SiftError> {
    let _ = try_fn(
        80,
        sift_agg_arm_refused_rows as *mut c_void,
        &[
            p2u(SIFT_AGG_ARM_SINGLE.as_ptr()),
            u64::from(why),
            p2u(msg.as_ptr()),
            tuples.to_bits(),
        ],
    )?;
    Ok(())
}

fn format_lacks(p: &CAggPlan) -> Option<&'static [u8]> {
    let ho = !p.ops.is_null();
    let (hz, ho_ord, hj, zbits, obits, jbits, pbits) = if ho {
        let o0 = node_get(54, p2u(p.ops), 0);
        let o1 = node_get(54, p2u(p.ops), 1);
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
    let iu = !p.spec.ext.is_null() && unsafe { (*p.spec.ext).unnest };
    let open_ok = if ho && !hz {
        unsafe { sift_agg_open_scan_ok(&raw const p.spec) }
    } else {
        true
    };
    let bcols = (zbits >> 32) as i32;
    let batch_fits =
        !hz || bcols == 0 || unsafe { sift_agg_spec_batch_fits(&raw const p.spec, bcols) };
    let scan_rows_ok = ho_ord && ((obits >> 8) & 1) != 0;
    let par_ok = ho
        && if iu {
            hj && ((jbits >> 4) & 1) != 0
        } else {
            (pbits & 1) != 0
        };
    use sift_planner::r3_plan_core::FormatLackCode;
    match single_format_lacks(
        ho,
        hz,
        open_ok,
        batch_fits,
        p.is_table,
        p.spec.text_indexoid != 0,
        hz && (zbits & 1) != 0,
        agg_ext_piped(p.spec.ext),
        hz && ((zbits >> 1) & 1) != 0,
        p.spec.rows,
        scan_rows_ok,
        iu,
        hj,
        p.spec.par_strategy != 0,
        par_ok,
    ) {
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

#[allow(clippy::too_many_arguments)]
pub fn add_join_path_impl(
    p: *mut CAggPlan,
    group_exprs: u64,
    having: u64,
    child_paths: u64,
    mut extra_startup: f64,
    mut extra_total: f64,
    pg_rows: f64,
) -> Result<(), SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let root = p2u(ap.root);
    let rel = p2u(ap.rel);
    let out_rel = p2u(ap.out);
    let parse = node_get(47, root, 0)[0];
    let tuples = f64::from_bits(node_get(48, rel, 3)[1]);
    let input_rows = if !ap.xseed.is_null() && unsafe { (*ap.xseed).elem.semi } {
        pg_rows
    } else {
        f64::from_bits(
            try_fn(
                43,
                sift_agg_unnest_rows as *mut c_void,
                &[p2u(p), pg_rows.to_bits()],
            )?[0],
        )
    };
    let num_paths = try_fn(
        21,
        sift_agg_numeric_paths as *mut c_void,
        &[p2u(&raw const ap.spec)],
    )?[0];
    let path_avgs = try_fn(
        56,
        sift_agg_spec_path_avgs as *mut c_void,
        &[p2u(&raw const ap.spec)],
    )?[0] as i64 as i32;
    let postgres = path_avgs > 0 || num_paths != 0;
    ap.spec.lock_k = if child_paths == 0 && ap.spec.ext.is_null() && ap.spec.nparts == 0 {
        limit_of_impl(parse)?
    } else {
        0
    };
    if let Some(lack) = format_lacks(ap) {
        refuse_single_rows(AGG_REFUSE_FORMAT, lack, tuples)?;
        return Ok(());
    }
    let floor_g = f64::from_bits(
        try_fn(
            43,
            sift_agg_unnest_floor_groups as *mut c_void,
            &[p2u(p), pg_rows.to_bits()],
        )?[0],
    );
    let sg_est = f64::from_bits(
        try_fn(
            47,
            sift_agg_sets_groups as *mut c_void,
            &[p2u(p), group_exprs, input_rows.to_bits(), 1],
        )?[0],
    );
    let sg_raw = f64::from_bits(
        try_fn(
            47,
            sift_agg_sets_groups as *mut c_void,
            &[p2u(p), group_exprs, input_rows.to_bits(), 0],
        )?[0],
    );
    let (g_ok, groups, held) = join_path_group_counts(
        ap.spec.nkeys,
        ap.spec.nsets,
        floor_g,
        sg_est,
        sg_raw,
        postgres,
        ap.spec.nparts,
        !ap.text.is_null(),
    );
    if !g_ok {
        return Ok(());
    }
    if try_fn(
        10,
        sift_agg_gen_fits as *mut c_void,
        &[p2u(&raw const ap.spec), held.to_bits()],
    )?[0]
        == 0
    {
        let msg = b"the states of a generic aggregate for the groups pass the hash memory limit\0";
        refuse_single_rows(AGG_REFUSE_AGGREGATE, msg, tuples)?;
        return Ok(());
    }
    if !ap.text.is_null() {
        let relid = node_get(48, rel, 0)[0] & 0xFFFF;
        let tsel = f64::from_bits(
            try_fn(
                45,
                sift_agg_quals_sel as *mut c_void,
                &[root, p2u(ap.text_quals), relid],
            )?[0],
        );
        if try_fn(
            11,
            sift_agg_search_key_first as *mut c_void,
            &[root, rel, (tuples * tsel).to_bits()],
        )?[0]
            != 0
        {
            let msg = b"a scan of a btree on the other conditions reads fewer rows than the scan walks postings\0";
            let _ = try_fn(
                81,
                sift_agg_refuse as *mut c_void,
                &[
                    p2u(SIFT_AGG_ARM_SEARCH.as_ptr()),
                    u64::from(AGG_REFUSE_COST),
                    p2u(msg.as_ptr()),
                    0.0f64.to_bits(),
                    (-1.0f64).to_bits(),
                ],
            )?;
            return Ok(());
        }
    }
    let pg_path = if !ap.numeric_fallback.is_null() {
        p2u(ap.numeric_fallback)
    } else if postgres {
        let inp = if !ap.pg_input.is_null() {
            p2u(ap.pg_input)
        } else {
            rel
        };
        let tgt = node_get(48, out_rel, 2)[0];
        postgres_path_for(root, inp, out_rel, tgt, having, groups, false)?
    } else {
        0
    };
    if postgres && pg_path == 0 {
        return Ok(());
    }
    let rep_g = f64::from_bits(
        try_fn(
            44,
            sift_agg_reported_groups as *mut c_void,
            &[p2u(p), group_exprs, groups.to_bits()],
        )?[0],
    );
    let h_sel = if having == 0 {
        1.0
    } else {
        f64::from_bits(try_fn(45, sift_agg_quals_sel as *mut c_void, &[root, having, 0])?[0])
    };
    let cpaths = if pg_path != 0 {
        if child_paths != 0 {
            list_concat_copy(child_paths, list_make1(pg_path)?)?
        } else {
            list_make1(pg_path)?
        }
    } else {
        child_paths
    };
    let gm = node_get(55, 0, 4)[0];
    let cp = make_path_impl(out_rel, gm, 0.0, 0.0, rep_g * h_sel, 0, 0, cpaths)?;
    let _ = try_fn(31, sift_agg_scope_route_attach as *mut c_void, &[p2u(p)])?;
    let mut agg_rows = input_rows;
    let (mut cp_st, mut cp_tot) = (0.0f64, 0.0f64);
    let _ = try_fn(
        39,
        sift_agg_plan_scan_cost as *mut c_void,
        &[
            p2u(p),
            groups.to_bits(),
            p2u(&raw mut cp_st),
            p2u(&raw mut cp_tot),
        ],
    )?;
    node_set(23, cp, 6, cp_st.to_bits(), cp_tot.to_bits());
    ap.spec.prune_share_ppm = if !ap.scan.is_null() {
        single_prune_share_ppm(f64::from_bits(node_get(54, p2u(ap.scan), 4)[0]))
    } else {
        0
    };
    let mut preagg_scale = 1.0f64;
    let arms_noted = try_fn(68, sift_agg_arms_noted as *mut c_void, &[])?[0] != 0;
    if try_fn(
        0,
        sift_agg_scope_out_has_summary_path as *mut c_void,
        &[out_rel],
    )?[0]
        == 0
        || arms_noted
    {
        agg_rows = f64::from_bits(
            try_fn(
                86,
                sift_agg_price_preagg as *mut c_void,
                &[
                    root,
                    rel,
                    u64::from(ap.relid),
                    p2u(&raw mut ap.spec),
                    p2u(ap.scan),
                    groups.to_bits(),
                    agg_rows.to_bits(),
                    cp,
                    p2u(&raw mut preagg_scale),
                ],
            )?[0],
        );
    }
    extra_total = scale_preagg_extra_total(
        ap.spec.derived_preagg != 0,
        !ap.elem_rel.is_null(),
        extra_startup,
        extra_total,
        preagg_scale,
    );
    let cp1 = node_get(51, cp, 1);
    let force = node_get(55, 0, 1)[1] != 0;
    if !ap.elem_rel.is_null()
        && !force
        && try_fn(
            10,
            sift_agg_unnest_native_wins as *mut c_void,
            &[p2u(p), cp1[1]],
        )?[0]
            != 0
    {
        return Ok(());
    }
    if ap.spec.derived_list_uncovered_share < 1.0 && ap.spec.topk == 0 && ap.dead_dim_idx >= 0 {
        let rkind = ((node_get(48, rel, 0)[0] >> 16) & 0xFF) as u32;
        let mode = if ap.is_table || rkind == crate::plan::abi::rewrite::RELOPT_BASEREL {
            1
        } else {
            0
        };
        if unsafe { sift_agg_two_dim_deferred(&raw const ap.spec, mode) } == ap.dead_dim_idx {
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
    let aggs_rc = f64::from_bits(
        try_fn(
            42,
            sift_agg_aggs_row_cost as *mut c_void,
            &[root, p2u(&raw const ap.spec)],
        )?[0],
    );
    let mut passes = 1.0f64;
    let passes_extra = f64::from_bits(
        try_fn(
            48,
            sift_agg_star_pass_cost as *mut c_void,
            &[
                p2u(ap.spec.ext),
                child_paths,
                (f64::from_bits(cp1[2]) + aggs_rc * agg_rows).to_bits(),
                p2u(&raw mut passes),
            ],
        )?[0],
    );
    if passes_extra < 0.0 {
        return Ok(());
    }
    let mut need = 0.0f64;
    let spill = f64::from_bits(
        try_fn(
            49,
            sift_agg_group_spill_cost as *mut c_void,
            &[
                p2u(&raw const ap.spec),
                held.to_bits(),
                agg_rows.to_bits(),
                p2u(&raw mut need),
            ],
        )?[0],
    );
    let max_par = node_get(55, 0, 0)[3] as i64 as i32;
    let (fin_st, fin_tot, groups_est, try_par, par_safe_base) = join_path_finalize_costs(
        f64::from_bits(cp1[1]),
        f64::from_bits(cp1[2]),
        aggs_rc,
        agg_rows,
        extra_startup,
        extra_total,
        passes_extra,
        spill,
        groups,
        num_paths != 0,
        !ap.spec.ext.is_null(),
        path_avgs,
        postgres,
        max_par,
        node_get(47, root, 0)[1] != 0,
    );
    ap.spec.groups_est = groups_est;
    node_set(23, cp, 6, fin_st.to_bits(), fin_tot.to_bits());
    let serial_total = sift_agg_forced(fin_tot);
    let open_c = f64::from_bits(
        try_fn(
            55,
            sift_agg_open_cost as *mut c_void,
            &[
                root,
                rel,
                p2u(&raw const ap.spec),
                u64::from(ap.relid),
                u64::from(ap.is_table),
            ],
        )?[0],
    );
    let _ = try_fn(
        87,
        sift_agg_threads_price as *mut c_void,
        &[
            root,
            rel,
            p2u(&raw const ap.spec),
            p2u(ap.scan),
            groups.to_bits(),
            (open_c + extra_startup + passes_extra + spill).to_bits(),
            cp,
        ],
    )?;
    ap.spec.serial_because = if try_par {
        let as_w = outputs_as_written_impl(p, having)?;
        u2p(try_fn(
            84,
            sift_agg_par_add_path as *mut c_void,
            &[
                root,
                rel,
                out_rel,
                p2u(&raw const ap.spec),
                p2u(ap.scan),
                gm,
                p2u(ap.scan_tlist),
                having,
                groups.to_bits(),
                serial_total.to_bits(),
                sift_agg_forced(extra_startup).to_bits(),
                child_paths,
                passes.to_bits(),
                u64::from(as_w),
            ],
        )?[0])
    } else {
        ptr::null()
    };
    if ap.par_only {
        return Ok(());
    }
    let psafe = par_safe_base
        && !(max_par > 0 && ap.spec.serial_because.is_null())
        && try_fn(
            18,
            sift_agg_join_parallel_safe as *mut c_void,
            &[
                root,
                rel,
                out_rel,
                p2u(&raw const ap.spec),
                having,
                child_paths,
            ],
        )?[0]
            != 0;
    let old_pa = (node_get(51, cp, 0)[0] >> 16) & 1;
    node_set(23, cp, 7, old_pa | (u64::from(psafe) << 1), 0);
    ap.spec.date_range_raises = false;
    ap.spec.fuse_paths_flags = 0;
    let p0 = node_get(47, root, 0);
    let p1 = node_get(47, root, 1);
    let p4 = node_get(47, root, 4);
    let q0 = node_get(1, parse, 0);
    let q1 = node_get(1, parse, 1);
    let q3 = node_get(1, parse, 3);
    if p0[1] == 0
        && q1[3] == 0
        && q3[0] == 0
        && p4[2] == 0
        && ((q0[0] >> 2) & 1) == 0
        && bms_membership(p1[1]) == 1
    {
        ap.spec.may_raise = false;
    } else {
        ap.spec.may_raise = try_fn(
            3,
            sift_agg_fuse_plan_ok as *mut c_void,
            &[
                root,
                p2u(&raw const ap.spec),
                p2u(&raw mut ap.spec.date_range_raises),
            ],
        )?[0]
            == 0;
    }
    let pk = try_fn(
        21,
        sift_agg_spec_pack as *mut c_void,
        &[p2u(&raw const ap.spec)],
    )?[0];
    node_set(23, cp, 8, list_make3(pk, p2u(ap.scan_tlist), having)?, 0);
    ap.spec.serial_because = ptr::null();
    ap.spec.lock_k = 0;
    ap.spec.derived_preagg = 0;
    ap.spec.derived_preagg_cube1 = 0;
    ap.spec.derived_list_preagg = 0;
    ap.spec.derived_list_uncovered_share = 0.0;
    ap.spec.derived_list_veto = ptr::null_mut();
    ap.spec.derived_quals_implied = false;
    ap.spec.prune_share_ppm = 0;
    let cp_tot_fin = f64::from_bits(node_get(51, cp, 1)[2]);
    if arms_noted {
        let norm_c = f64::from_bits(
            try_fn(
                43,
                sift_agg_normal_cost as *mut c_void,
                &[out_rel, (-1.0f64).to_bits()],
            )?[0],
        );
        let detail = if spill > 0.0 {
            pg_try(126, &[held.to_bits(), (need / 1024.0).to_bits(), 0, 9])?[0]
        } else {
            0
        };
        let _ = try_fn(
            83,
            sift_agg_arm_priced_spill as *mut c_void,
            &[
                p2u(SIFT_AGG_ARM_SINGLE.as_ptr()),
                tuples.to_bits(),
                cp_tot_fin.to_bits(),
                norm_c.to_bits(),
                spill.to_bits(),
                detail,
            ],
        )?;
        let _ = try_fn(
            82,
            sift_agg_arm_plan_note as *mut c_void,
            &[
                p2u(SIFT_AGG_ARM_SINGLE.as_ptr()),
                p2u(p),
                cp_tot_fin.to_bits(),
                input_rows.to_bits(),
            ],
        )?;
    }
    let _ = try_fn(31, sift_agg_force_price as *mut c_void, &[cp])?;
    let _ = pg_try(103, &[out_rel, cp, 0, 0])?;
    Ok(())
}

pub fn add_group_path_impl(
    p: *mut CAggPlan,
    output_rel: u64,
    group_exprs: u64,
    having: u64,
) -> Result<(), SiftError> {
    // SAFETY: `p` is valid.
    let rows = unsafe {
        (*p).out = u2p(output_rel);
        f64::from_bits(node_get(48, p2u((*p).rel), 3)[0])
    };
    add_join_path_impl(p, group_exprs, having, 0, 0.0, 0.0, rows)
}

pub fn scan_paths_impl(
    root: u64,
    input_rel: u64,
    output_rel: u64,
    extra: u64,
    group_exprs: u64,
) -> Result<(), SiftError> {
    let mut nsrc: c_int = 0;
    let srcs = try_fn(
        25,
        sift_agg_rel_sources_alloc as *mut c_void,
        &[root, input_rel, p2u(&raw mut nsrc)],
    )?[0];
    if nsrc == 0 {
        let _ = try_fn(
            81,
            sift_agg_refuse as *mut c_void,
            &[
                p2u(SIFT_AGG_ARM_SINGLE.as_ptr()),
                u64::from(AGG_REFUSE_NO_SOURCE),
                0,
                0.0f64.to_bits(),
                (-1.0f64).to_bits(),
            ],
        )?;
    } else if extra != 0 && (node_get(47, root, 4)[0] >> 32) as i32 > 0 {
        price_distinct_sorts_impl(root, output_rel)?;
    }
    for i in 0..nsrc {
        let sp = node_get(56, srcs, (i + 1) as u64)[0];
        let _ = try_fn(
            36,
            sift_agg_source_group_path as *mut c_void,
            &[root, input_rel, output_rel, sp, extra, group_exprs],
        )?;
    }
    Ok(())
}

pub fn upper_paths_impl(
    root: u64,
    stage: u32,
    input_rel: u64,
    output_rel: u64,
    extra: u64,
) -> Result<(), SiftError> {
    let ur = node_get(55, 0, 6);
    if stage == ur[1] as u32 {
        let _ = try_fn(
            33,
            sift_agg_distinct_paths as *mut c_void,
            &[root, input_rel, output_rel],
        )?;
        return Ok(());
    }
    if stage == ur[2] as u32 {
        if node_get(55, 0, 1)[0] != 0 {
            topk_paths_impl(root, input_rel, output_rel)?;
            add_rows_paths_impl(root, input_rel, output_rel)?;
        }
        for i in 0..sift_store_ops_count() {
            let ops = sift_store_ops_at(i);
            if !ops.is_null() {
                let sc = node_get(54, p2u(ops), 0)[3];
                if sc != 0 {
                    let tp_fn: *mut c_void = u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_TOPK_PATHS));
                    if !tp_fn.is_null() {
                        let _ = try_fn(33, tp_fn, &[root, input_rel, output_rel])?;
                    }
                }
            }
        }
        return Ok(());
    }
    if stage != ur[0] as u32 {
        return Ok(());
    }
    let _ = try_fn(31, sift_agg_note_normal as *mut c_void, &[output_rel])?;
    let ir0 = node_get(48, input_rel, 0);
    let is_dummy = ((ir0[0] >> 48) & 1) != 0;
    let kind = ((ir0[0] >> 16) & 0xFF) as u32;
    if is_dummy {
        let msg = b"PostgreSQL proved the input holds no row\0";
        let tups = node_get(48, input_rel, 3)[1];
        let _ = try_fn(
            80,
            sift_agg_arm_refused_rows as *mut c_void,
            &[
                p2u(SIFT_AGG_ARM_SINGLE.as_ptr()),
                u64::from(AGG_REFUSE_COST),
                p2u(msg.as_ptr()),
                tups,
            ],
        )?;
    } else if kind == RELOPT_JOINREL {
        if try_fn(1, sift_agg_rels_have_index as *mut c_void, &[root, ir0[1]])?[0] != 0 {
            let group_exprs = try_fn(21, sift_agg_group_exprs_of as *mut c_void, &[root])?[0];
            for i in 0..sift_store_ops_count() {
                let ops = sift_store_ops_at(i);
                if !ops.is_null() {
                    let sc = node_get(54, p2u(ops), 0)[3];
                    if sc != 0 {
                        let up_fn: *mut c_void = u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_UPPER_PATHS));
                        if !up_fn.is_null() {
                            let _ = try_fn(34, up_fn, &[root, input_rel, output_rel, extra])?;
                        }
                    }
                }
            }
            let mut prev_skip: *const c_void = ptr::null();
            let summary_scopes = try_fn(
                22,
                sift_agg_scope_detach_summary_paths as *mut c_void,
                &[output_rel, p2u(&raw mut prev_skip)],
            )?[0];
            let res = (|| -> Result<(), SiftError> {
                let _ = try_fn(
                    35,
                    sift_agg_lookup_paths as *mut c_void,
                    &[root, input_rel, output_rel, extra, group_exprs],
                )?;
                let _ = try_fn(
                    34,
                    sift_agg_unnest_upper_paths as *mut c_void,
                    &[root, input_rel, output_rel, extra],
                )?;
                let _ = try_fn(
                    34,
                    sift_agg_join_push_paths as *mut c_void,
                    &[root, input_rel, output_rel, extra],
                )?;
                Ok(())
            })();
            let _ = try_fn(
                31,
                sift_agg_scope_restore_skip_preagg as *mut c_void,
                &[p2u(prev_skip)],
            );
            res?;
            if summary_scopes != 0 {
                let _ = try_fn(
                    34,
                    sift_agg_scope_reattach_summary_paths as *mut c_void,
                    &[root, output_rel, summary_scopes, p2u(prev_skip)],
                )?;
            }
        }
    } else if try_fn(
        3,
        sift_agg_plan_shape as *mut c_void,
        &[root, input_rel, output_rel],
    )?[0]
        != 0
    {
        let mut group_exprs = 0u64;
        let raw_ge = try_fn(21, sift_agg_group_exprs_of as *mut c_void, &[root])?[0];
        for e in list_to_vec(raw_ge)? {
            let adj = if kind != RELOPT_OTHER_MEMBER_REL {
                e
            } else {
                let top_id = bms_singleton_member(node_get(48, input_rel, 5)[1])?;
                let top_rel = pg_try(116, &[root, top_id as u64, 0, 0, 0])?[0];
                pg_try(116, &[root, e, input_rel, top_rel, 5])?[0]
            };
            group_exprs = lappend(group_exprs, adj)?;
        }
        let ps = node_get(48, input_rel, 4)[2];
        let inh = ps != 0
            && ((node_get(2, pg_try(116, &[ir0[0] & 0xFFFF, root, 0, 0, 8])?[0], 0)[0] >> 16) & 1)
                != 0;
        if inh {
            partition_paths_impl(root, input_rel, output_rel, extra, group_exprs)?;
        } else {
            let _ = try_fn(
                35,
                sift_agg_unnest_exists_paths as *mut c_void,
                &[root, input_rel, output_rel, extra, group_exprs],
            )?;
            let _ = try_fn(
                35,
                sift_agg_lookup_paths as *mut c_void,
                &[root, input_rel, output_rel, extra, group_exprs],
            )?;
            scan_paths_impl(root, input_rel, output_rel, extra, group_exprs)?;
        }
    }
    order_paths_impl(root, output_rel)
}
