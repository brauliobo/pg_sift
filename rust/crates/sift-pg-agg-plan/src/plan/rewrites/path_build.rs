//! Rust implementation of `path_build` (`sift_agg_make_simple_agg`,
//! `sift_agg_explain_*`, `sift_agg_make_path`, `sift_agg_make_parallel_path`,
//! `sift_agg_stage_target`, `sift_agg_collect_params`, `sift_agg_plan_scan`,
//! `sift_agg_scan_tlist`, `sift_agg_postgres_*_path`,
//! `sift_agg_price_distinct_sorts`), replacing
//! `src/host_pg/agg_plan_pl_path_build.c`.

#![cfg(feature = "host-pg")]

use crate::plan::cte::leaf;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;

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
use crate::plan::bridge::rewrite::u2p;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::pb::exports::card::sift_agg_distinct_sort_cost;

#[derive(Debug)]
pub struct MakePathImplArgs {
    pub output_rel: *mut sift_abi::PgNode,
    pub methods: *mut sift_abi::PgNode,
    pub startup: f64,
    pub total: f64,
    pub rows: f64,
    pub pathkeys: *mut sift_abi::PgNode,
    pub custom_private: *mut sift_abi::PgNode,
    pub custom_paths: *mut sift_abi::PgNode,
}
pub fn make_path_impl(
    MakePathImplArgs {
        output_rel,
        methods,
        startup,
        total,
        rows,
        pathkeys,
        custom_private,
        custom_paths,
    }: MakePathImplArgs,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = crate::plan::host::pg::make_or_copy(21, ptr::null_mut())?;
    let target = nodes::relation_target(output_rel)[0];
    let clamped = catalog::clamp_rows(rows.to_bits())?;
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
                let t = tag_of(a as usize as *mut sift_abi::PgNode);
                if matches!(t, 62 | 63 | 64) {
                    out[0] = p2[0];
                    out[1] = p2[1];
                } else {
                    out[0] = p2[0];
                }
            }
        }
        2 => {
            out[0] = catalog::compare_total(
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
            )?
        }
        3 => {
            out[0] = (catalog::sort_path(
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
                c as usize as *mut sift_abi::PgNode,
                in_u64[0] as usize as *mut sift_abi::PgNode,
                (-1.0f64).to_bits(),
            )?) as usize as u64
        }
        4 => {
            let g2 = nodes::path_children(c as *const _);
            let fresh = catalog::grouping_path(
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
                in_u64[0] as usize as *mut sift_abi::PgNode,
                copy_object(in_u64[1] as usize as *mut sift_abi::PgNode)? as usize
                    as *mut sift_abi::PgNode,
                g2[1],
                g2[2] as usize as *mut sift_abi::PgNode,
            )?;
            let pp = in_u64[2];
            let target = in_u64[3] as usize as *mut sift_abi::PgNode;
            let out_tgt = nodes::relation_target(b as usize as *mut sift_abi::PgNode)[0] as usize
                as *mut sift_abi::PgNode;
            if pp != 0 {
                set::path_parent(
                    fresh,
                    b as usize as *mut sift_abi::PgNode,
                    crate::plan::host::client::fd_get(
                        c as usize as *mut sift_abi::PgNode,
                        fields::FD_PATH_PATHTARGET,
                    ),
                );
                out[0] =
                    catalog::project_path(a as usize as *mut sift_abi::PgNode, b, fresh, target)?;
            } else if target != out_tgt
                && !pg_equal(
                    (read::target_exprs(target)).cast(),
                    (read::target_exprs(out_tgt)).cast(),
                )?
            {
                out[0] =
                    catalog::project_path(a as usize as *mut sift_abi::PgNode, b, fresh, target)?;
            } else {
                out[0] = (fresh) as usize as u64;
            }
        }
        6 => out[0] = catalog::pathkeys_contained(a, b as usize as *mut sift_abi::PgNode)?,
        7 => {
            let a2 = nodes::path_children(b as *const _);
            let groups = f64::from_bits(a2[1]).max(1.0);
            let sub_rows = f64::from_bits(read::path_rows(a2[0] as usize as *mut sift_abi::PgNode));
            let cost = f64::from_bits(invoke::f64_ptr_f64(
                sift_agg_distinct_sort_cost as *mut sift_abi::PgNode,
                a as usize as *mut sift_abi::PgNode,
                (sub_rows / groups).to_bits(),
            )?);
            let p1 = nodes::path_cost(b as *const _);
            let ns = f64::from_bits(p1[1]) + cost;
            let nt = f64::from_bits(p1[2]) + groups * cost;
            set::path_cost(
                b as usize as *mut sift_abi::PgNode,
                ns.to_bits(),
                nt.to_bits(),
            );
            out[0] = u64::from(cost > 0.0);
        }
        _ => {}
    }
    Ok(out)
}

pub fn collect_params_impl(
    n: *mut sift_abi::PgNode,
    out: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() || tag_of(n) == TAG_SUBPLAN {
        return Ok(());
    }
    if tag_of(n) == TAG_PARAM {
        *out = lappend(*out, n as usize as u64)?;
        return Ok(());
    }
    for k in expr_kids(n, false)? {
        collect_params_impl(k as usize as *mut sift_abi::PgNode, out)?;
    }
    Ok(())
}

pub fn spec_collect_params_impl(
    spec: *const CSiftAggSpec,
    out: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    for n in [
        sp.indexqual,
        sp.vqual,
        sp.filter,
        sp.topk_count,
        sp.prune_array,
        sp.skip,
    ] {
        collect_params_impl(n.cast(), out)?;
    }
    let mut r = sp.route;
    while !r.is_null() {
        let ri = nodes::scope_route(r.cast());
        collect_params_impl(ri[1] as usize as *mut sift_abi::PgNode, out)?;
        r = (ri[0] as usize as *mut sift_abi::PgNode).cast();
    }
    for &item in leaf::p_list_slice(sp.pgexpr.cast()) {
        collect_params_impl(
            list_nth(item as usize as *mut sift_abi::PgNode, 0)?.cast(),
            out,
        )?;
    }
    if sp.ext.is_null() {
        return Ok(());
    }
    // SAFETY: `ext` is non-null.
    let x = unsafe { &*sp.ext };
    for n in [x.r#where, x.heap_where, x.jexpr] {
        collect_params_impl(n.cast(), out)?;
    }
    for &tq in leaf::p_list_slice(x.test_quals.cast()) {
        for idx in 0..list_len(tq as usize as *mut sift_abi::PgNode).min(4) {
            collect_params_impl(
                list_nth(tq as usize as *mut sift_abi::PgNode, idx)?.cast(),
                out,
            )?;
        }
    }
    Ok(())
}

fn renumber_aggs_walk(
    n: *mut sift_abi::PgNode,
    seen: &mut Vec<*mut sift_abi::PgNode>,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    if tag_of(n) == TAG_AGGREF {
        if (nodes::aggregate_options(n)[3] as u16) == 0 {
            let key = copy_object(n)? as usize as *mut sift_abi::PgNode;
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
        renumber_aggs_walk(k as usize as *mut sift_abi::PgNode, seen)?;
    }
    Ok(())
}

pub fn postgres_path_for(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
    target: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
    groups: f64,
    serial_only: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = nodes::planner(root.cast());
    let p4 = nodes::planner_global(root.cast());
    let parse = p0[0] as usize as *mut sift_abi::PgNode;
    let q1 = nodes::grouping(parse);
    let hashed = p0[2] != 0
        && (p4[0] >> 32) as i32 == 0
        && catalog::group_hashable(p0[2] as usize as *mut sift_abi::PgNode)? != 0;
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
            (root) as usize as u64,
            (input_rel) as usize as u64,
            ir1[3] as usize as u64,
            ir1[2] as usize as u64,
            (out_rel) as usize as u64,
            crate::plan::host::client::fd_get(out_rel, fields::FD_RELOPTINFO_PATHLIST),
            (target) as usize as u64,
            (having) as usize as u64,
            u64::from(serial_only),
        ];
        run_plan_tail_entry(33, &host, &args, &mut res)?;
        return Ok(res[0] as usize as *mut sift_abi::PgNode);
    }
    let mut in_p = if serial_only {
        let host = PtRestHost::new(&path_build_ext);
        let mut res = [0u64; 2];
        run_plan_tail_entry(
            32,
            &host,
            &[ir1[3] as usize as u64, ir1[2] as usize as u64],
            &mut res,
        )?;
        res[0] as usize as *mut sift_abi::PgNode
    } else {
        ir1[3]
    };
    if in_p.is_null() {
        return Ok(ptr::null_mut());
    }
    let agg_target = catalog::copy_target(target)?;
    let agg_having = copy_object(having)? as usize as *mut sift_abi::PgNode;
    let tex = copy_object((read::target_exprs(target)).cast())?;
    set::target_exprs(agg_target, tex);
    let mut seen = Vec::new();
    renumber_aggs_walk(tex as usize as *mut sift_abi::PgNode, &mut seen)?;
    renumber_aggs_walk(agg_having, &mut seen)?;
    let gpks = read::planner_group_keys(root).cast::<c_void>();
    if !hashed
        && catalog::pathkeys_contained((gpks) as usize as u64, read::path_keys(in_p).cast())? == 0
    {
        in_p = catalog::sort_path(root, input_rel, in_p, gpks.cast(), (-1.0f64).to_bits())?;
    }
    let _ = catalog::cost_target(root, agg_target)?;
    Ok(catalog::aggregate_path(
        root,
        out_rel,
        in_p,
        agg_target,
        u64::from(strategy),
        p0[2] as usize as *mut sift_abi::PgNode,
        agg_having,
        groups.to_bits(),
    )?)
}

pub fn postgres_join_path_impl(p: *mut CAggPlan) -> Result<*mut sift_abi::PgNode, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let root = ap.root.cast::<c_void>();
    let parse = read::planner_parse(root).cast::<c_void>();
    let q2 = nodes::ordering(parse.cast());
    let tf = f64::from_bits(nodes::planner_limits(root.cast())[1]);
    if tf != 0.0
        || q2[2] != 0
        || q2[3] != 0
        || invoke::bool_ptr(
            sift_cte_join_needs_deferred_fence as *mut sift_abi::PgNode,
            root.cast(),
        )? != 0
    {
        return Ok(ptr::null_mut());
    }
    let native = crate::plan::host::pg::make_or_copy(26, ap.out.cast())?;
    let mut pl = ptr::null_mut::<sift_abi::PgNode>();
    for &path in leaf::p_list_slice(read::relopt_pathlist(ap.out).cast::<c_void>().cast()) {
        if invoke::bool_ptr(
            sift_agg_join_has_custom_path as *mut sift_abi::PgNode,
            path as usize as *mut sift_abi::PgNode,
        )? == 0
        {
            pl = lappend(pl.cast(), path)?.cast();
        }
    }
    if pl.is_null() {
        return Ok(ptr::null_mut());
    }
    set::paths(native, pl.cast(), 0);
    let _ = catalog::cheapest(native)?;
    let best = read::relopt_cheapest_total_path(native);
    let bpks = read::path_keys(best).cast::<c_void>();
    let p2 = nodes::planner_keys(root.cast());
    if catalog::pathkeys_contained(p2[1], bpks.cast())? == 0
        || catalog::pathkeys_contained(p2[2], bpks.cast())? == 0
        || catalog::pathkeys_contained(p2[3], bpks.cast())? == 0
    {
        return Ok(ptr::null_mut());
    }
    let k = match tag_of(best.cast()) {
        TAG_AGG_PATH => 27,
        TAG_GROUP_PATH => 28,
        TAG_GSETS_PATH => 29,
        TAG_PROJ_PATH => 30,
        _ => return Ok(ptr::null_mut()),
    };
    Ok(crate::plan::host::pg::make_or_copy(k, best.cast())?)
}

pub fn price_distinct_sorts_impl(
    root: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if (nodes::planner_global(root.cast())[0] >> 32) as i32 == 0 {
        return Ok(());
    }
    let pl = read::relopt_pathlist(out_rel).cast::<c_void>();
    let host = PtRestHost::new(&path_build_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(
        34,
        &host,
        &[(root) as usize as u64, (pl) as usize as u64],
        &mut out,
    )?;
    if out[0] != 0 {
        let _ = crate::plan::host::pg::sort_paths(pl.cast())?;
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
            let rnm = catalog::relation_name(u64::from(relid))?.0 as usize as *mut sift_abi::PgNode;
            let _ = catalog::explain_text(lbl.as_ptr().cast_mut().cast(), rnm, es.cast())?;
            if !is_table {
                let _ = invoke::void_ptr_u32(
                    sift_explain_index as *mut sift_abi::PgNode,
                    es.cast(),
                    u64::from(relid),
                )?;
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
            let _ = catalog::explain_integer(label.cast_mut().cast(), value as u64, es.cast())?;
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_add_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let p = make_path_impl(MakePathImplArgs {
                output_rel: output_rel.cast(),
                methods: methods.cast_mut().cast(),
                startup,
                total,
                rows,
                pathkeys: pathkeys.cast(),
                custom_private: custom_private.cast(),
                custom_paths: custom_paths.cast(),
            })?;
            let _ = catalog::add_path(output_rel.cast(), p)?;
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_make_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            (make_path_impl(MakePathImplArgs {
                output_rel: output_rel.cast(),
                methods: methods.cast_mut().cast(),
                startup,
                total,
                rows,
                pathkeys: pathkeys.cast(),
                custom_private: custom_private.cast(),
                custom_paths: custom_paths.cast(),
            }))
            .map(|p| p.cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_make_parallel_path(
    output_rel: *mut sift_abi::HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    nworkers: i32,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            let p = make_path_impl(MakePathImplArgs {
                output_rel: output_rel.cast(),
                methods: methods.cast_mut().cast(),
                startup,
                total,
                rows,
                pathkeys: pathkeys.cast(),
                custom_private: custom_private.cast(),
                custom_paths: custom_paths.cast(),
            })?;
            set::parallelism(p, 3, i64::from(nworkers) as u64);
            Ok(p.cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_stage_target(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    let t = nodes::upper_target(root.cast(), u64::from(stage));
    set::rel_target(output_rel.cast(), t);
}

pub unsafe extern "C" fn sift_agg_collect_params(n: *mut c_void, out: *mut *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut l = *out;
            collect_params_impl(n.cast(), &mut *(&raw mut l).cast())?;
            *out = l;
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
            let mut l = *out;
            spec_collect_params_impl(spec, &mut *(&raw mut l).cast())?;
            *out = l;
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_plan_scan(
    root: *mut sift_abi::HostPlannerInfo,
    best: *mut c_void,
    tlist: *mut PgList,
    methods: *const c_void,
    indexoid: u32,
    exprs: *const PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            let cs = crate::plan::host::pg::make_or_copy(22, ptr::null_mut())?;
            let b0 = nodes::path(best.cast());
            let b2 = nodes::path_children(best.cast());
            set::plan_output(cs, tlist.cast(), ptr::null_mut());
            set::scan_flags(cs, b2[3], (b0[0] >> 17) & 1);
            set::scan_output(
                cs,
                list_nth(b2[2] as usize as *mut sift_abi::PgNode, 1)? as usize as u64,
                b2[2],
            );
            let mut ce = ptr::null_mut::<sift_abi::PgNode>();
            collect_params_impl((exprs.cast_mut()).cast(), &mut *(&raw mut ce).cast())?;
            set::scan_exprs(cs, ce.cast());
            set::scan_children(cs, ptr::null_mut(), methods.cast_mut().cast());
            let ro = lappend_oid(nodes::planner_global(root.cast())[3], indexoid)?;
            set::relation_oids(root.cast(), ro);
            Ok(cs.cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_scan_tlist(
    exprs: *const PgList,
    relid: u32,
    extra: c_int,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            let fl = PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
            let vs = throwing::var_clause(exprs.cast_mut().cast(), fl as u64)?;
            let (mut tlist, mut seen_vars) = (
                ptr::null_mut::<PgList>(),
                ptr::null_mut::<sift_abi::PgNode>(),
            );
            for &n in leaf::p_list_slice(vs) {
                let t = tag_of(n as usize as *mut sift_abi::PgNode);
                let is_var = t == TAG_VAR && {
                    let v0 = nodes::var(n as usize as *mut sift_abi::PgNode);
                    (v0[0] as u32) == relid && (v0[2] as u32) == 0
                };
                let plain_var = is_var
                    && bms_is_empty(crate::plan::host::client::fd_get(
                        n as usize as *mut sift_abi::PgNode,
                        fields::FD_VAR_VARNULLINGRELS,
                    ));
                let bit = if plain_var {
                    (read::var_attno(n as usize as *mut sift_abi::PgNode) as i64 as i32)
                        - FIRST_LOW_INVALID_HEAP_ATTNO
                } else {
                    0
                };
                if !is_var && extra == 0 {
                    return Ok(ptr::null_mut());
                }
                if !is_var {
                    // SAFETY: every PG `Node` starts with `NodeTag type` (`u32`).
                    let raw_tag = *u2p::<u32>(n);
                    if raw_tag != extra as u32 {
                        return Ok(ptr::null_mut());
                    }
                }
                if plain_var {
                    if bms_is_member(bit, seen_vars.cast())? {
                        continue;
                    }
                    seen_vars = bms_add_member(seen_vars.cast(), bit)?.cast();
                } else if !throwing::target_member(n, tlist.cast())?.is_null() {
                    continue;
                }
                tlist_add(
                    &mut tlist,
                    copy_object(n as usize as *mut sift_abi::PgNode)?,
                    ptr::null_mut(),
                    false,
                )?;
            }
            Ok(tlist.cast())
        })
    }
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
    unsafe {
        run_pg(ptr::null_mut(), || {
            (postgres_path_for(
                root.cast(),
                input_rel.cast(),
                out.cast(),
                target.cast(),
                having.cast(),
                groups,
                false,
            ))
            .map(|p| p.cast())
        })
    }
}

pub unsafe fn sift_agg_postgres_serial_path(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    target: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
    groups: f64,
) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut::<sift_abi::PgNode>().cast(), || {
            postgres_path_for(
                root.cast(),
                input_rel.cast(),
                out,
                target,
                having,
                groups,
                true,
            )
        })
    }
}

pub unsafe fn sift_agg_postgres_join_path(p: &mut CAggPlan) -> *mut sift_abi::PgNode {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut::<sift_abi::PgNode>().cast(), || {
            postgres_join_path_impl(p)
        })
    }
}

pub unsafe fn sift_agg_price_distinct_sorts(
    root: *mut sift_abi::HostPlannerInfo,
    out: *mut sift_abi::PgNode,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg((), || price_distinct_sorts_impl(root.cast(), out)) };
}
