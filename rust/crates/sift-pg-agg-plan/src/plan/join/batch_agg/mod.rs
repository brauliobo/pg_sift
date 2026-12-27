//! Live Rust planner & CustomScan executor for Sift Batch Aggregate (`agg_plan_join_batch_agg.c`),
//! backed directly by `#![forbid(unsafe_code)]` `sift_planner::join_batch_agg`.

#[cfg(feature = "host-pg")]
pub mod exec;

use crate::plan::host::join as join_host;
use core::ffi::c_void;

use sift_abi::agg::SAGG_COUNT_STAR;
use sift_host::SiftError;
use sift_planner::join::batch_agg::bagg_classify_agg_packed;
use sift_planner::join::batch_agg::bagg_plan_costs;
use sift_planner::join::batch_agg::bagg_plan_gate_ok;

use crate::hooks::call_join;
use crate::hooks::sift_distinct_type_ok;
use crate::hooks::{batch_path_rows, child_resno, target_has};
use crate::plan::consts::OUTER_VAR;
use crate::plan::join::batch_pipe::SIFT_PIPE_MAX_COLS;
use crate::plan::join::pg::ExprCbHeader;
use crate::plan::join::pg::bms_singleton;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_make_ints;
use crate::plan::join::pg::list_make_ptrs;
use crate::plan::join::pg::list_member;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::list_nth_int;
use crate::plan::join::pg::pg_call;
use crate::plan::join::pg::pg_call_ret;
use crate::plan::join::pg::pg_copy_object;
use crate::plan::join::pg::pg_cost_gucs;
use crate::plan::join::pg::pg_equal;
use crate::plan::join::pg::pg_expr_type_mod_coll;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;

pub const BAGG_MAX_KEYS: usize = SIFT_AGG_MAX_KEYS;
pub const BAGG_MAX_AGGS: usize = 64;

fn plan_has_sift(p: u64) -> Result<bool, SiftError> {
    if p == 0 {
        return Ok(false);
    }
    let p0 = join_host::structs::tail::plan(p)?;
    let p1 = join_host::structs::tail::plan_children(p)?;
    let p2 = join_host::structs::tail::scan(p)?;
    let p3 = join_host::structs::tail::custom_scan(p)?;
    let tag = (p0[0] & 0xffff) as u32;
    if tag == 6 && p3[2] != 0 {
        return Ok(true);
    }
    if matches!(tag, 6 | 13 | 14) && p2[2] != 0 {
        for i in 0..list_len(p2[2])? {
            if plan_has_sift(list_nth(p2[2], i)?)? {
                return Ok(true);
            }
        }
    }
    Ok((tag == 10 && plan_has_sift(p3[3])?) || plan_has_sift(p0[3])? || plan_has_sift(p1[0])?)
}

fn cte_touches_sift(root: u64, rte: u64) -> Result<bool, SiftError> {
    let rte0 = join_host::complex::tail::range_table(rte, 0, 0, &[2])?;
    let rte1 = join_host::complex::tail::range_table(rte, 0, 1, &[2])?;
    let mut cur = root;
    for _ in 0..rte0[2] {
        if cur == 0 {
            break;
        }
        cur = join_host::structs::planner(cur)?[1];
    }
    if cur == 0 {
        return Ok(false);
    }
    let parse = join_host::structs::planner(cur)?[0];
    let ctes = join_host::structs::query_tree(parse)?[0];
    let pids = join_host::structs::planner_params(cur)?[3];
    let subplans = join_host::complex::tail::range_table(root, 0, 2, &[])?[1];
    let nsub = list_len(subplans)?;
    let npids = list_len(pids)?;
    for i in 0..list_len(ctes)? {
        if join_host::structs::cte(list_nth(ctes, i)?, rte1[3])?[1] != 0 && i < npids {
            let pid = list_nth_int(pids, i)?;
            return Ok(pid > 0
                && (pid as usize) <= nsub
                && plan_has_sift(list_nth(subplans, (pid - 1) as usize)?)?);
        }
    }
    Ok(false)
}

fn unwrap_path(p: u64) -> Result<u64, SiftError> {
    let tag = (join_host::complex::tail::range_table(p, 0, 3, &[])?[0] & 0xff) as u32;
    if matches!(tag, 24 | 19 | 18 | 8 | 15) {
        return join_host::subpath(p, 2).map(|v| v[0]);
    }
    Ok(0)
}

pub fn path_has_sift(root: u64, p: u64, allow_base_rel: bool) -> Result<bool, SiftError> {
    if p == 0 || root == 0 {
        return Ok(false);
    }
    let p0 = join_host::complex::tail::range_table(p, 0, 3, &[])?;
    let tag = (p0[0] & 0xff) as u32;
    if tag == 13 && (join_host::ext::tail::custom_path(p)?[0] & 32) != 0 {
        return Ok(true);
    }
    let sub = unwrap_path(p)?;
    if sub != 0 {
        return path_has_sift(root, sub, allow_base_rel);
    }
    if tag == 14 {
        let sr = if p0[2] != 0 {
            let s = join_host::structs::relation_subquery(p0[2])?[0];
            if s != 0 { s } else { root }
        } else {
            root
        };
        return path_has_sift(
            sr,
            join_host::complex::tail::range_table(p, 0, 4, &[])?[0],
            allow_base_rel,
        );
    }
    if tag == 5 || tag == 6 {
        let subs = join_host::complex::tail::range_table(p, 0, 4, &[])?[0];
        for i in 0..list_len(subs)? {
            if path_has_sift(root, list_nth(subs, i)?, allow_base_rel)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if matches!(tag, 2..=4) {
        let jp = join_host::structs::tail::join_path(p)?;
        return Ok(path_has_sift(root, jp[2], allow_base_rel)?
            || path_has_sift(root, jp[3], allow_base_rel)?);
    }
    if p0[2] != 0 {
        let r0 = join_host::structs::relation(p0[2])?[0];
        let rti = (r0 >> 32) as u32;
        let parse = join_host::structs::planner(root)?[0];
        let rtable = join_host::structs::query_flags(parse)?[1];
        if (r0 & 0xff) == 0 && rti > 0 && (rti as usize) <= list_len(rtable)? {
            let sr = join_host::structs::planner_relation(root, u64::from(rti))?[1];
            let rte = if sr != 0 {
                sr
            } else {
                join_host::complex::tail::range_table(rtable, u64::from(rti), 0, &[1])?[3]
            };
            if rte != 0 {
                let rk = (join_host::complex::tail::range_table(rte, 0, 0, &[2])?[0] & 0xff) as u32;
                if rk == 6 {
                    return cte_touches_sift(root, rte);
                }
                if allow_base_rel && rk == 0 {
                    return Ok(call_join(23, &[root, bms_singleton(rti)?])? != 0);
                }
            }
        }
    }
    Ok(false)
}

pub extern "C" fn sift_agg_path_has_sift_op(
    root: *mut sift_abi::HostPlannerInfo,
    p: *const c_void,
) -> bool {
    pg_call_ret(false, || path_has_sift(u64_pm(root), u64_p(p), false))
}

#[repr(C)]
struct VarCheck {
    hdr: ExprCbHeader,
    target: u64,
    ok: bool,
}

pub fn cb_walk_vars_in_target(ctx: *mut c_void, n: u64) -> Result<bool, SiftError> {
    // SAFETY: `ctx` is a valid `*mut VarCheck`.
    let vc = unsafe { &mut *ctx.cast::<VarCheck>() };
    if n == 0 || !vc.ok {
        return Ok(false);
    }
    let exprs = join_host::sort(vc.target, 0, 5, &[])?[0];
    if list_member(exprs, n)? {
        return Ok(false);
    }
    let tag = pg_node_tag(n)?;
    let is_exec_param = tag == 3 && (join_host::structs::parameter(n, 0)?[0] & 0xffff_ffff) == 1;
    if matches!(tag, 1 | 11 | 8 | 12 | 13 | 10) || is_exec_param {
        vc.ok &= tag == 1 && pg_var_info(n)?.3 == 0 && target_has(vc.target, n)?;
        return Ok(false);
    }
    Ok(join_host::mutate(n, u64_pm(vc), 1, &[])?[0] != 0)
}

fn expr_resolvable(target: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    if join_host::expression_flags(n, 2)?[0] != 0 {
        return Ok(false);
    }
    let mut vc = VarCheck {
        hdr: ExprCbHeader { kind: 3 },
        target,
        ok: true,
    };
    cb_walk_vars_in_target((&raw mut vc).cast::<c_void>(), n)?;
    Ok(vc.ok)
}

struct BaggPlanItem {
    kind: u32,
    aggref: u64,
    arg: u64,
    filter: u64,
    arg_typid: u32,
    restype: u32,
    is_gen: bool,
}

#[repr(C)]
struct BaggPlan {
    hdr: ExprCbHeader,
    in_pt: u64,
    keys: u64,
    aggs: Vec<BaggPlanItem>,
    ok: bool,
    keys_pass: bool,
}

pub fn cb_walk_collect_aggs(ctx: *mut c_void, n: u64) -> Result<bool, SiftError> {
    // SAFETY: `ctx` is a valid `*mut BaggPlan`.
    let bp = unsafe { &mut *ctx.cast::<BaggPlan>() };
    if n == 0 || !bp.ok {
        return Ok(false);
    }
    let tag = pg_node_tag(n)?;
    if bp.keys_pass {
        if tag == 12 {
            return Ok(false);
        }
        for i in 0..list_len(bp.keys)? {
            if pg_equal(n, list_nth(bp.keys, i)?)? {
                return Ok(false);
            }
        }
        if tag == 1 {
            bp.ok = false;
            return Ok(false);
        }
        return Ok(join_host::mutate(n, u64_pm(bp), 1, &[])?[0] != 0);
    }
    if tag == 12 {
        for it in &bp.aggs {
            if pg_equal(it.aggref, n)? {
                return Ok(false);
            }
        }
        let ag = join_host::complex::ast(n, 0, 9, &[])?;
        let flags0 = ag[0];
        let pkind = ((flags0 >> 8) & 0xff) as u32;
        let agglevelsup = ((flags0 >> 16) & 0xffff) as u32;
        let nargs = (flags0 >> 32) as i32;
        let arg = ag[1];
        let filter = ag[2];
        let restype = ag[3] as u32;
        let incoll = (ag[3] >> 32) as u32;
        let (atyp, acoll) = if arg != 0 {
            let e = pg_expr_type_mod_coll(arg)?;
            (e.0, e.2)
        } else {
            (0, 0)
        };
        let a_info = if atyp != 0 {
            join_host::ext::aggregate_class(u64::from(atyp), 0)?
        } else {
            [0; 4]
        };
        let fl = ((flags0 & 1) as u32)
            | (((flags0 >> 1) as u32 & 1) << 1)
            | (((flags0 >> 2) as u32 & 1) << 2)
            | (((flags0 >> 3) as u32 & 1) << 3)
            | (((flags0 >> 4) as u32 & 1) << 4)
            | (u32::from(filter == 0 || expr_resolvable(bp.in_pt, filter)?) << 5)
            | (((flags0 >> 5) as u32 & 1) << 6)
            | (u32::from(arg != 0 && expr_resolvable(bp.in_pt, arg)?) << 7)
            | (u32::from(atyp != 0 && a_info[2] != 0) << 8)
            | (u32::from(atyp != 0 && sift_distinct_type_ok(atyp)) << 9)
            | (u32::from(
                arg != 0 && join_host::ext::aggregate_class(u64::from(acoll), 1)?[3] != 0,
            ) << 10)
            | (((flags0 >> 6) as u32 & 1) << 11)
            | (u32::from(join_host::ext::aggregate_class(u64::from(incoll), 1)?[1] != 0) << 12);
        let cls = if atyp != 0 { a_info[0] as u32 } else { 0 };
        let res = bagg_classify_agg_packed(fl, agglevelsup, pkind, nargs, atyp, cls);
        if bp.aggs.len() >= BAGG_MAX_AGGS || !res.ok {
            bp.ok = false;
        } else {
            bp.aggs.push(BaggPlanItem {
                kind: res.kind,
                aggref: n,
                arg: if pkind == SAGG_COUNT_STAR { 0 } else { arg },
                filter,
                arg_typid: res.arg_typid,
                restype,
                is_gen: res.is_gen,
            });
        }
        return Ok(false);
    }
    if tag == 31 || tag == 13 {
        bp.ok = false;
        return Ok(false);
    }
    Ok(join_host::mutate(n, u64_pm(bp), 1, &[])?[0] != 0)
}

#[repr(C)]
struct RemapOuterCtx {
    hdr: ExprCbHeader,
    tlist: u64,
}

pub fn cb_mutate_remap_outer(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    // SAFETY: `ctx` is a valid `*mut RemapOuterCtx`.
    let c = unsafe { &*ctx.cast::<RemapOuterCtx>() };
    for i in 0..list_len(c.tlist)? {
        let te = list_nth(c.tlist, i)?;
        let ti = join_host::structs::target(te)?;
        if ti[2] == 0 && pg_equal(ti[0], n)? {
            let (ty, tm, co) = pg_expr_type_mod_coll(ti[0])?;
            return join_host::complex::ast(
                u64::from(OUTER_VAR),
                ti[1],
                2,
                &[u64::from(ty), tm as u32 as u64, u64::from(co), 0],
            )
            .map(|v| v[0]);
        }
    }
    if pg_node_tag(n)? == 1 {
        let resno = child_resno(c.tlist, n)?;
        if resno > 0 {
            let (_, _, ty, _, tm, co, _) = pg_var_info(n)?;
            return join_host::complex::ast(
                u64::from(OUTER_VAR),
                resno as u64,
                2,
                &[u64::from(ty), tm as u32 as u64, u64::from(co), 0],
            )
            .map(|v| v[0]);
        }
        return Ok(n);
    }
    join_host::mutate(n, ctx as usize as u64, 0, &[]).map(|v| v[0])
}

/// Planner entrypoint for Sift Batch Aggregate (`sift_agg_batch_agg_paths`, called by `src/agg/inset/util_host.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_batch_agg_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_call(|| {
        if input_rel.is_null() {
            return Ok(());
        }
        let (r, in_r, out_r, ex) = (
            u64_pm(root),
            u64_pm(input_rel),
            u64_pm(output_rel),
            u64_pm(extra),
        );
        let in_path = join_host::structs::relation_paths(in_r)?[2];
        if in_path == 0 {
            return Ok(());
        }
        let out2 = join_host::structs::relation_paths(out_r)?;
        let mut has_native = false;
        for &pl in &[out2[0], out2[1]] {
            if has_native {
                break;
            }
            for i in 0..list_len(pl)? {
                let mut q = list_nth(pl, i)?;
                while q != 0 {
                    let tag =
                        (join_host::complex::tail::range_table(q, 0, 3, &[])?[0] & 0xff) as u32;
                    if tag == 13 {
                        break;
                    }
                    if tag == 8 {
                        q = 0;
                        break;
                    }
                    q = unwrap_path(q)?;
                }
                if q != 0 && (join_host::ext::tail::custom_path(q)?[0] & 32) != 0 {
                    has_native = true;
                    break;
                }
            }
        }
        let gexprs = join_host::ext::ordered_quals(r, 0, 4, &[])?[0];
        let gucs = pg_cost_gucs()?;
        let r0 = join_host::structs::planner(r)?;
        let q0 = join_host::structs::query_flags(r0[0])?;
        let q1 = join_host::structs::query_clauses(r0[0])?;
        let in0 = join_host::structs::relation(in_r)?;
        let is_base_rel = (in0[0] & 0xff) == 0
            && (join_host::complex::tail::range_table(r, in0[0] >> 32, 0, &[0])?[0] & 0xff) == 0;
        let fail = u32::from(!gucs.sift_enable_agg)
            | (u32::from(gucs.sift_planning_without_sift_agg) << 1)
            | (u32::from((q0[0] & 0xff) != 1) << 2)
            | (u32::from(q1[3] != 0) << 3)
            | (u32::from(join_host::ext::node_errors(r, 0, 4)?[0] != 0) << 4)
            | (u32::from(((r0[3] >> 2) & 1) != 0) << 5)
            | (u32::from(((q0[0] >> 14) & 1) != 0) << 6)
            | (u32::from(((q0[0] >> 9) & 1) != 0) << 7)
            | (u32::from(join_host::complex::tail::range_table(in_path, 0, 3, &[])?[3] != 0) << 8)
            | (u32::from(is_base_rel) << 9)
            | (u32::from(!path_has_sift(r, in_path, false)?) << 10)
            | (u32::from(has_native) << 11);
        let in_pt = join_host::structs::tail::path_keys(in_path)?;
        let in_ncols = list_len(in_pt[1])? as i32;
        if !bagg_plan_gate_ok(
            fail,
            in_ncols,
            SIFT_PIPE_MAX_COLS as i32,
            list_len(gexprs)? as i32,
            BAGG_MAX_KEYS as i32,
        ) {
            return Ok(());
        }
        let mut bp = BaggPlan {
            hdr: ExprCbHeader { kind: 4 },
            in_pt: in_pt[0],
            keys: 0,
            aggs: Vec::new(),
            ok: true,
            keys_pass: false,
        };
        for i in 0..list_len(gexprs)? {
            let k = list_nth(gexprs, i)?;
            if !expr_resolvable(bp.in_pt, k)? {
                return Ok(());
            }
            bp.keys = list_append(bp.keys, pg_copy_object(k)?)?;
        }
        let having = if ex != 0 {
            join_host::sort(ex, 0, 4, &[])?[0]
        } else {
            0
        };
        let out_exprs = join_host::structs::relation(out_r)?[3];
        for pass in 0..2 {
            bp.keys_pass = pass == 1;
            let bpp = (&raw mut bp).cast::<c_void>();
            cb_walk_collect_aggs(bpp, out_exprs)?;
            if having != 0 {
                cb_walk_collect_aggs(bpp, having)?;
            }
            if !bp.ok || (pass == 0 && bp.keys == 0 && bp.aggs.is_empty()) {
                return Ok(());
            }
        }
        let mut scan_tlist = 0u64;
        let mut agg_items = 0u64;
        for i in 0..list_len(bp.keys)? {
            let k = pg_copy_object(list_nth(bp.keys, i)?)?;
            let resno = (list_len(scan_tlist)? + 1) as u64;
            scan_tlist = list_append(scan_tlist, join_host::make_boolean(k, resno, 2, &[])?[0])?;
        }
        for it in &bp.aggs {
            let meta = list_make_ints(&[
                it.kind as i32,
                it.arg_typid as i32,
                it.restype as i32,
                i32::from(it.is_gen),
            ])?;
            let resno = (list_len(scan_tlist)? + 1) as u64;
            scan_tlist = list_append(
                scan_tlist,
                join_host::make_boolean(pg_copy_object(it.aggref)?, resno, 2, &[])?[0],
            )?;
            let item = list_make_ptrs(&[
                meta,
                pg_copy_object(it.arg)?,
                pg_copy_object(it.filter)?,
                pg_copy_object(it.aggref)?,
            ])?;
            agg_items = list_append(agg_items, item)?;
        }
        let ip1 = join_host::structs::tail::path_costs(in_path)?;
        let in_rows = f64::from_bits(ip1[0]);
        let groups = f64::from_bits(join_host::estimate(r, bp.keys, 1, &[ip1[0]])?[0]);
        let (startup, total) = bagg_plan_costs(
            f64::from_bits(ip1[2]),
            gucs.cpu_operator_cost,
            gucs.cpu_tuple_cost,
            list_len(bp.keys)? as i32,
            bp.aggs.len() as i32,
            in_ncols,
            in_rows,
            batch_path_rows(in_path)?,
            groups,
        );
        let priv_l = list_make_ptrs(&[scan_tlist, bp.keys, agg_items, pg_copy_object(having)?])?;
        let cpaths = list_make_ptrs(&[in_path])?;
        let cp = join_host::complex::tail::cost(
            out_r,
            2,
            5,
            &[
                startup.to_bits(),
                total.to_bits(),
                groups.to_bits(),
                priv_l,
                cpaths,
                (ip1[3] >> 32) as i32 as i64 as u64,
            ],
        )?[0];
        join_host::prepare_expression(out_r, cp, 3)?[0];
        Ok(())
    });
}

pub fn bagg_plan_path(
    _root: u64,
    _rel: u64,
    best: u64,
    tlist: u64,
    _clauses: u64,
    custom_plans: u64,
) -> Result<u64, SiftError> {
    let cp = join_host::ext::tail::custom_path(best)?;
    let priv_l = cp[2];
    let ctlist = join_host::structs::tail::plan(list_nth(custom_plans, 0)?)?[1];
    let mut rctx = RemapOuterCtx {
        hdr: ExprCbHeader { kind: 8 },
        tlist: ctlist,
    };
    let rp = (&raw mut rctx).cast::<c_void>();
    let mut keys_out = 0u64;
    let keys_in = list_nth(priv_l, 1)?;
    for i in 0..list_len(keys_in)? {
        let k = list_nth(keys_in, i)?;
        let m = cb_mutate_remap_outer(rp, pg_copy_object(k)?)?;
        let dres = if m != 0 && pg_node_tag(m)? == 1 {
            let v = pg_var_info(m)?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let coll = pg_expr_type_mod_coll(k)?.2;
        let entry = list_make_ptrs(&[
            join_host::make_value(i64::from(dres) as u64, 0, 2, &[])?[0],
            join_host::make_value(u64::from(coll), 0, 2, &[])?[0],
            m,
        ])?;
        keys_out = list_append(keys_out, entry)?;
    }
    let mut aggs_out = 0u64;
    let aggs_in = list_nth(priv_l, 2)?;
    for i in 0..list_len(aggs_in)? {
        let item = list_nth(aggs_in, i)?;
        let meta = list_nth(item, 0)?;
        let marg = cb_mutate_remap_outer(rp, pg_copy_object(list_nth(item, 1)?)?)?;
        let mfilt = cb_mutate_remap_outer(rp, pg_copy_object(list_nth(item, 2)?)?)?;
        let gref = if list_nth_int(meta, 3)? != 0 {
            join_host::complex::ast(
                list_nth(item, 3)?,
                (i + 1) as u64,
                10,
                &[list_nth_int(meta, 1)? as u32 as u64],
            )?[0]
        } else {
            0
        };
        let dres = if marg != 0 && pg_node_tag(marg)? == 1 {
            let v = pg_var_info(marg)?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let entry = list_make_ptrs(&[
            meta,
            join_host::make_value(i64::from(dres) as u64, 0, 2, &[])?[0],
            marg,
            mfilt,
            gref,
        ])?;
        aggs_out = list_append(aggs_out, entry)?;
    }
    let best_rows = f64::from_bits(join_host::structs::tail::path_costs(best)?[0]);
    let rows_int = best_rows.min(f64::from(i32::MAX)) as i32;
    let cpriv = list_make_ptrs(&[
        keys_out,
        aggs_out,
        join_host::make_value(i64::from(rows_int) as u64, 0, 2, &[])?[0],
    ])?;
    join_host::complex::tail::cost(
        0,
        2,
        6,
        &[
            tlist,
            list_nth(priv_l, 3)?,
            cp[3],
            custom_plans,
            list_nth(priv_l, 0)?,
            cpriv,
            0,
        ],
    )
    .map(|v| v[0])
}
