//! Rust implementation of `path_build` (`sift_agg_make_simple_agg`,
//! `sift_agg_explain_*`, `sift_agg_make_path`, `sift_agg_make_parallel_path`,
//! `sift_agg_stage_target`, `sift_agg_collect_params`, `sift_agg_plan_scan`,
//! `sift_agg_scan_tlist`, `sift_agg_postgres_*_path`,
//! `sift_agg_price_distinct_sorts`), replacing
//! `src/host_pg/agg_plan_pl_path_build.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{c_char, c_int, c_void};

use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use sift_pg_agg_abi::agg::CSiftAggSpec;

use crate::hooks::{sift_agg_join_has_custom_path, sift_explain_index};
use crate::plan::abi::rewrite::{
    AGG_HASHED, AGG_PLAIN, AGG_SORTED, CAggPlan, FIRST_LOW_INVALID_HEAP_ATTNO,
    PVC_INCLUDE_AGGREGATES, PVC_INCLUDE_PLACEHOLDERS, PVC_INCLUDE_WINDOWFUNCS,
    REWRITE_TAG_AGG_PATH as TAG_AGG_PATH, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR, TAG_GROUP_PATH, TAG_GSETS_PATH,
};
use crate::plan::bridge::pg::bms_add_member;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::tlist_add;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::card::sift_agg_distinct_sort_cost;

pub fn make_path_impl(
    output_rel: u64,
    methods: u64,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: u64,
    custom_private: u64,
    custom_paths: u64,
) -> Result<u64, SiftError> {
    let cp = crate::plan::host::pg::make_or_copy(21, core::ptr::null_mut())? as u64;
    let target = nodes::relation_target(output_rel)[0];
    let clamped = pg_try(103, &[rows.to_bits(), 0, 0, 3])?[0];
    set::custom_path(cp, methods, custom_paths);
    set::path_parent(cp, output_rel, target);
    set::path_keys(cp, pathkeys, clamped);
    set::path_cost(cp, startup.to_bits(), total.to_bits());
    set::custom_private(cp, custom_private);
    Ok(cp)
}

fn path_build_ext(
    _op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    _i: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 => {
            if b == 1 {
                let p0 = nodes::path(a as *const _);
                let pi_null = ((p0[0] >> 18) & 1) != 0;
                let not_pa = ((p0[0] >> 16) & 1) == 0;
                let psafe = ((p0[0] >> 17) & 1) != 0;
                out[0] = u64::from(pi_null) | (u64::from(not_pa) << 1) | (u64::from(psafe) << 2);
                out[1] = p0[3];
            } else {
                let p2 = nodes::path_children(a as *const _);
                let t = tag_of(a);
                if matches!(t, 62 | 63 | 64) {
                    out[0] = p2[0];
                    out[1] = p2[1];
                } else {
                    out[0] = p2[0];
                }
            }
        }
        2 => out[0] = pg_try(103, &[a, b, 0, 2])?[0],
        3 => out[0] = pg_try(97, &[a, b, c, in_u64[0], (-1.0f64).to_bits(), 0, 0])?[0],
        4 => {
            let g2 = nodes::path_children(c as *const _);
            let fresh = pg_try(
                100,
                &[a, b, in_u64[0], copy_object(in_u64[1])?, g2[1], g2[2]],
            )?[0];
            let pp = in_u64[2];
            let target = in_u64[3];
            let out_tgt = nodes::relation_target(b)[0];
            if pp != 0 {
                set::path_parent(fresh, b, read::path_target(c));
                out[0] = pg_try(97, &[a, b, fresh, target, 0, 0, 2])?[0];
            } else if target != out_tgt
                && !pg_equal(read::target_exprs(target), read::target_exprs(out_tgt))?
            {
                out[0] = pg_try(97, &[a, b, fresh, target, 0, 0, 2])?[0];
            } else {
                out[0] = fresh;
            }
        }
        6 => out[0] = pg_try(103, &[a, b, 0, 4])?[0],
        7 => {
            let a2 = nodes::path_children(b as *const _);
            let groups = f64::from_bits(a2[1]).max(1.0);
            let sub_rows = f64::from_bits(read::path_rows(a2[0]));
            let cost = f64::from_bits(invoke::call!(
                sift_agg_distinct_sort_cost,
                f64_ptr_f64,
                a,
                (sub_rows / groups).to_bits()
            )?);
            let p1 = nodes::path_cost(b as *const _);
            let ns = f64::from_bits(p1[1]) + cost;
            let nt = f64::from_bits(p1[2]) + groups * cost;
            set::path_cost(b, ns.to_bits(), nt.to_bits());
            out[0] = u64::from(cost > 0.0);
        }
        _ => {}
    }
    Ok(out)
}

pub fn collect_params_impl(n: u64, out: &mut u64) -> Result<(), SiftError> {
    if n == 0 || tag_of(n) == TAG_SUBPLAN {
        return Ok(());
    }
    if tag_of(n) == TAG_PARAM {
        *out = lappend(*out, n)?;
        return Ok(());
    }
    for k in expr_kids(n, false)? {
        collect_params_impl(k, out)?;
    }
    Ok(())
}

pub fn spec_collect_params_impl(spec: *const CSiftAggSpec, out: &mut u64) -> Result<(), SiftError> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    for n in [
        p2u(sp.indexqual),
        p2u(sp.vqual),
        p2u(sp.filter),
        p2u(sp.topk_count),
        p2u(sp.prune_array),
        p2u(sp.skip),
    ] {
        collect_params_impl(n, out)?;
    }
    let mut r = p2u(sp.route);
    while r != 0 {
        let ri = nodes::scope_route(r);
        collect_params_impl(ri[1], out)?;
        r = ri[0];
    }
    for &item in crate::plan::cte::leaf::p_list_slice(p2u(sp.pgexpr)) {
        collect_params_impl(list_nth(item, 0)?, out)?;
    }
    if sp.ext.is_null() {
        return Ok(());
    }
    // SAFETY: `ext` is non-null.
    let x = unsafe { &*sp.ext };
    for n in [p2u(x.r#where), p2u(x.heap_where), p2u(x.jexpr)] {
        collect_params_impl(n, out)?;
    }
    for &tq in crate::plan::cte::leaf::p_list_slice(p2u(x.test_quals)) {
        for idx in 0..list_len(tq).min(4) {
            collect_params_impl(list_nth(tq, idx)?, out)?;
        }
    }
    Ok(())
}

fn renumber_aggs_walk(n: u64, seen: &mut Vec<u64>) -> Result<(), SiftError> {
    if n == 0 {
        return Ok(());
    }
    if tag_of(n) == TAG_AGGREF {
        if (nodes::aggregate_options(n)[3] as u16) == 0 {
            let key = copy_object(n)?;
            set::agg_numbers(key, (-1i64) as u64, (-1i64) as u64);
            let mut idx = -1i32;
            for (i, &s) in seen.iter().enumerate() {
                if pg_equal(key, s)? {
                    idx = i as i32;
                    break;
                }
            }
            if idx < 0 {
                idx = seen.len() as i32;
                seen.push(key);
            }
            set::agg_numbers(n, i64::from(idx) as u64, i64::from(idx) as u64);
        }
        return Ok(());
    }
    for k in expr_kids(n, false)? {
        renumber_aggs_walk(k, seen)?;
    }
    Ok(())
}

pub fn postgres_path_for(
    root: u64,
    input_rel: u64,
    out_rel: u64,
    target: u64,
    having: u64,
    groups: f64,
    serial_only: bool,
) -> Result<u64, SiftError> {
    let p0 = nodes::planner(root as *const _);
    let p4 = nodes::planner_global(root as *const _);
    let parse = p0[0];
    let q1 = nodes::grouping(parse);
    let hashed = p0[2] != 0 && (p4[0] >> 32) as i32 == 0 && pg_try(126, &[p0[2], 0, 0, 0])?[0] != 0;
    let strategy = if hashed {
        AGG_HASHED
    } else if q1[0] != 0 {
        AGG_SORTED
    } else {
        AGG_PLAIN
    };
    let ir1 = nodes::relation_paths(input_rel);
    if q1[1] != 0 {
        let host = PtRestHost::new(&path_build_ext);
        let mut res = [0u64; 2];
        let args = [
            root,
            input_rel,
            ir1[3],
            ir1[2],
            out_rel,
            read::relopt_pathlist(out_rel),
            target,
            having,
            u64::from(serial_only),
        ];
        run_plan_tail_entry(33, &host, &args, &mut res)?;
        return Ok(res[0]);
    }
    let mut in_p = if serial_only {
        let host = PtRestHost::new(&path_build_ext);
        let mut res = [0u64; 2];
        run_plan_tail_entry(32, &host, &[ir1[3], ir1[2]], &mut res)?;
        res[0]
    } else {
        ir1[3]
    };
    if in_p == 0 {
        return Ok(0);
    }
    let agg_target = pg_try(103, &[target, 0, 0, 6])?[0];
    let agg_having = copy_object(having)?;
    let tex = copy_object(read::target_exprs(target))?;
    set::target_exprs(agg_target, tex);
    let mut seen = Vec::new();
    renumber_aggs_walk(tex, &mut seen)?;
    renumber_aggs_walk(agg_having, &mut seen)?;
    let gpks = read::planner_group_keys(root);
    if !hashed && pg_try(103, &[gpks, read::path_keys(in_p), 0, 4])?[0] == 0 {
        in_p = pg_try(
            97,
            &[root, input_rel, in_p, gpks, (-1.0f64).to_bits(), 0, 0],
        )?[0];
    }
    let _ = pg_try(103, &[root, agg_target, 0, 7])?;
    Ok(pg_try(
        99,
        &[
            root,
            out_rel,
            in_p,
            agg_target,
            u64::from(strategy),
            p0[2],
            agg_having,
            groups.to_bits(),
        ],
    )?[0])
}

pub fn postgres_join_path_impl(p: *mut CAggPlan) -> Result<u64, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let root = p2u(ap.root);
    let parse = read::planner_parse(root);
    let q2 = nodes::ordering(parse);
    let tf = f64::from_bits(nodes::planner_limits(root as *const _)[1]);
    if tf != 0.0
        || q2[2] != 0
        || q2[3] != 0
        || invoke::call!(sift_cte_join_needs_deferred_fence, bool_ptr, root)? != 0
    {
        return Ok(0);
    }
    let native = crate::plan::host::pg::make_or_copy(26, p2u(ap.out) as *mut _)? as u64;
    let mut pl = 0u64;
    for &path in crate::plan::cte::leaf::p_list_slice(read::relopt_pathlist(p2u(ap.out))) {
        if invoke::call!(sift_agg_join_has_custom_path, bool_ptr, path)? == 0 {
            pl = lappend(pl, path)?;
        }
    }
    if pl == 0 {
        return Ok(0);
    }
    set::paths(native, pl, 0);
    let _ = pg_try(103, &[native, 0, 0, 1])?;
    let best = read::relopt_cheapest_total_path(native);
    let bpks = read::path_keys(best);
    let p2 = nodes::planner_keys(root as *const _);
    if pg_try(103, &[p2[1], bpks, 0, 4])?[0] == 0
        || pg_try(103, &[p2[2], bpks, 0, 4])?[0] == 0
        || pg_try(103, &[p2[3], bpks, 0, 4])?[0] == 0
    {
        return Ok(0);
    }
    let k = match tag_of(best) {
        TAG_AGG_PATH => 27,
        TAG_GROUP_PATH => 28,
        TAG_GSETS_PATH => 29,
        TAG_PROJ_PATH => 30,
        _ => return Ok(0),
    };
    Ok(crate::plan::host::pg::make_or_copy(k, best as *mut _)? as u64)
}

pub fn price_distinct_sorts_impl(root: u64, out_rel: u64) -> Result<(), SiftError> {
    if (nodes::planner_global(root as *const _)[0] >> 32) as i32 == 0 {
        return Ok(());
    }
    let pl = read::relopt_pathlist(out_rel);
    let host = PtRestHost::new(&path_build_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(34, &host, &[root, pl], &mut out)?;
    if out[0] != 0 {
        let _ = crate::plan::host::pg::sort_paths(pl as *mut _)?;
    }
    Ok(())
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_explain_index(
    es: *mut sift_abi::PgExplainState,
    relid: u32,
    is_table: bool,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let lbl = if is_table {
                b"Table\0".as_slice()
            } else {
                b"Index\0".as_slice()
            };
            let rnm = pg_try(78, &[u64::from(relid), 0, 0, 0, 2])?[0];
            let _ = pg_try(94, &[2, p2u(lbl.as_ptr()), rnm, p2u(es)])?;
            if !is_table {
                let _ = invoke::call!(sift_explain_index, void_ptr_u32, p2u(es), u64::from(relid))?;
            }
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_explain_count(
    es: *mut sift_abi::PgExplainState,
    label: *const c_char,
    value: i64,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let _ = pg_try(94, &[3, p2u(label), value as u64, p2u(es)])?;
            Ok(())
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_add_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut sift_abi::PgList,
    custom_private: *mut sift_abi::PgList,
    custom_paths: *mut sift_abi::PgList,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let p = make_path_impl(
                p2u(output_rel),
                p2u(methods),
                startup,
                total,
                rows,
                p2u(pathkeys),
                p2u(custom_private),
                p2u(custom_paths),
            )?;
            let _ = pg_try(103, &[p2u(output_rel), p, 0, 0])?;
            Ok(())
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_make_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut sift_abi::PgList,
    custom_private: *mut sift_abi::PgList,
    custom_paths: *mut sift_abi::PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            make_path_impl(
                p2u(output_rel),
                p2u(methods),
                startup,
                total,
                rows,
                p2u(pathkeys),
                p2u(custom_private),
                p2u(custom_paths),
            )
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_make_parallel_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    nworkers: i32,
    pathkeys: *mut sift_abi::PgList,
    custom_private: *mut sift_abi::PgList,
    custom_paths: *mut sift_abi::PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let p = make_path_impl(
                p2u(output_rel),
                p2u(methods),
                startup,
                total,
                rows,
                p2u(pathkeys),
                p2u(custom_private),
                p2u(custom_paths),
            )?;
            set::parallelism(p, 3, i64::from(nworkers) as u64);
            Ok(p)
        })
    })
}

pub unsafe extern "C" fn sift_agg_stage_target(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    let t = nodes::upper_target(p2u(root), u64::from(stage));
    set::rel_target(p2u(output_rel), t);
}

pub unsafe extern "C" fn sift_agg_collect_params(n: *mut c_void, out: *mut *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut l = p2u(*out);
            collect_params_impl(p2u(n), &mut l)?;
            *out = u2p(l);
            Ok(false)
        })
    }
}

pub unsafe extern "C" fn sift_agg_spec_collect_params(
    spec: *const CSiftAggSpec,
    out: *mut *mut c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let mut l = p2u(*out);
            spec_collect_params_impl(spec, &mut l)?;
            *out = u2p(l);
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_plan_scan(
    root: *mut sift_abi::HostPlannerInfo,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    methods: *const c_void,
    indexoid: u32,
    exprs: *const sift_abi::PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let cs = crate::plan::host::pg::make_or_copy(22, core::ptr::null_mut())? as u64;
            let b0 = nodes::path(best.cast());
            let b2 = nodes::path_children(best.cast());
            set::plan_output(cs, p2u(tlist), 0);
            set::scan_flags(cs, b2[3], (b0[0] >> 17) & 1);
            set::scan_output(cs, list_nth(b2[2], 1)?, b2[2]);
            let mut ce = 0u64;
            collect_params_impl(p2u(exprs), &mut ce)?;
            set::scan_exprs(cs, ce);
            set::scan_children(cs, 0, p2u(methods));
            let ro = lappend_oid(nodes::planner_global(root.cast())[3], indexoid)?;
            set::relation_oids(p2u(root), ro);
            Ok(cs)
        })
    })
}

pub unsafe extern "C" fn sift_agg_scan_tlist(
    exprs: *const sift_abi::PgList,
    relid: u32,
    extra: c_int,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let fl = PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
            let vs = pg_try(51, &[p2u(exprs), fl as u64, 0, 0])?[0];
            let (mut tlist, mut seen_vars) = (0u64, 0u64);
            for &n in crate::plan::cte::leaf::p_list_slice(vs) {
                let t = tag_of(n);
                let is_var = t == TAG_VAR && {
                    let v0 = nodes::var(n);
                    (v0[0] as u32) == relid && (v0[2] as u32) == 0
                };
                let plain_var = is_var && bms_is_empty(read::var_nulling(n));
                let bit = if plain_var {
                    (read::var_attno(n) as i64 as i32) - FIRST_LOW_INVALID_HEAP_ATTNO
                } else {
                    0
                };
                if !is_var && extra == 0 {
                    return Ok(0);
                }
                if !is_var {
                    // SAFETY: every PG `Node` starts with `NodeTag type` (`u32`).
                    let raw_tag = *u2p::<u32>(n);
                    if raw_tag != extra as u32 {
                        return Ok(0);
                    }
                }
                if plain_var {
                    if bms_is_member(bit, seen_vars)? {
                        continue;
                    }
                    seen_vars = bms_add_member(seen_vars, bit)?;
                } else if pg_try(57, &[n, tlist, 0, 4])?[0] != 0 {
                    continue;
                }
                tlist_add(&mut tlist, copy_object(n)?, 0, false)?;
            }
            Ok(tlist)
        })
    })
}

pub unsafe extern "C" fn sift_agg_postgres_path(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut c_void,
    target: *mut c_void,
    having: *mut c_void,
    groups: f64,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            postgres_path_for(
                p2u(root),
                p2u(input_rel),
                p2u(out),
                p2u(target),
                p2u(having),
                groups,
                false,
            )
        })
    })
}

pub unsafe extern "C" fn sift_agg_postgres_serial_path(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut c_void,
    target: *mut c_void,
    having: *mut c_void,
    groups: f64,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            postgres_path_for(
                p2u(root),
                p2u(input_rel),
                p2u(out),
                p2u(target),
                p2u(having),
                groups,
                true,
            )
        })
    })
}

pub unsafe fn sift_agg_postgres_join_path(p: *mut CAggPlan) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || postgres_join_path_impl(p)) })
}

pub unsafe extern "C" fn sift_agg_price_distinct_sorts(
    root: *mut sift_abi::HostPlannerInfo,
    out: *mut c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg((), || price_distinct_sorts_impl(p2u(root), p2u(out))) };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_rewrites_path_build: sift_pg_base::FnTable<10> =
    sift_pg_base::FnTable([
        sift_agg_add_path as *const ::core::ffi::c_void,
        sift_agg_collect_params as *const ::core::ffi::c_void,
        sift_agg_explain_count as *const ::core::ffi::c_void,
        sift_agg_explain_index as *const ::core::ffi::c_void,
        sift_agg_make_parallel_path as *const ::core::ffi::c_void,
        sift_agg_make_path as *const ::core::ffi::c_void,
        sift_agg_plan_scan as *const ::core::ffi::c_void,
        sift_agg_postgres_path as *const ::core::ffi::c_void,
        sift_agg_scan_tlist as *const ::core::ffi::c_void,
        sift_agg_stage_target as *const ::core::ffi::c_void,
    ]);
