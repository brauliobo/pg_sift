#[cfg(feature = "host-pg")]
pub mod exec;
use crate::hooks::{batch_path_rows, child_resno, target_has};
use crate::hooks::{join_rels_have_index, sift_distinct_type_ok};
use crate::plan::consts::OUTER_VAR;
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::SIFT_PIPE_MAX_COLS;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    ExprCbHeader, bms_singleton, list_append, list_len, list_make_ints, list_make_ptrs,
    list_member, list_nth, list_nth_int, pg_call, pg_call_ret, pg_copy_object, pg_cost_gucs,
    pg_equal, pg_expr_type_mod_coll, pg_node_tag, pg_var_info,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;
use sift_planner::join::batch_agg::{bagg_classify_agg_packed, bagg_plan_costs, bagg_plan_gate_ok};
pub const BAGG_MAX_KEYS: usize = SIFT_AGG_MAX_KEYS;
pub const BAGG_MAX_AGGS: usize = 64;
fn plan_has_sift(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if p.is_null() {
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
        for item in unsafe {
            sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::HostIndexOptInfo>(
                (p2[2] as usize as *mut sift_abi::PgList).cast(),
            )
        } {
            if plan_has_sift(item.cast())? {
                return Ok(true);
            }
        }
    }
    Ok(
        (tag == 10 && plan_has_sift(p3[3] as usize as *mut sift_abi::PgNode)?)
            || plan_has_sift(p0[3] as usize as *mut sift_abi::PgNode)?
            || plan_has_sift(p1[0] as usize as *mut sift_abi::PgNode)?,
    )
}
fn cte_touches_sift(
    root: *mut sift_abi::PgNode,
    rte: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let rte0 = join_host::complex::tail::rte_info(rte)?;
    let rte1 = join_host::complex::tail::rte_subquery_node(rte)?;
    let mut cur = root;
    for _ in 0..rte0.2 {
        if cur.is_null() {
            break;
        }
        cur = join_host::structs::planner(cur)?[1] as usize as *mut sift_abi::PgNode;
    }
    if cur.is_null() {
        return Ok(false);
    }
    let parse = join_host::structs::planner(cur)?[0];
    let ctes = join_host::structs::query_tree(parse)?[0];
    let pids = join_host::structs::planner_params(cur)?[3] as usize as *mut sift_abi::PgNode;
    let subplans = join_host::complex::tail::planned_subplans(root)?.1;
    let nsub = list_len(subplans.cast())?;
    let npids = list_len(pids.cast())?;
    for i in 0..list_len(ctes.cast())? {
        if join_host::structs::cte(list_nth(ctes.cast(), i)?.cast(), rte1)?[1] != 0 && i < npids {
            let pid = list_nth_int(pids.cast(), i)?;
            return Ok(pid > 0
                && (pid as usize) <= nsub
                && plan_has_sift(list_nth(subplans.cast(), (pid - 1) as usize)?.cast())?);
        }
    }
    Ok(false)
}
fn unwrap_path(p: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let tag = (join_host::complex::tail::path_info(p)?[0] & 0xff) as u32;
    if matches!(tag, 24 | 19 | 18 | 8 | 15) {
        return join_host::subpath(p, 2).map(|v| v[0] as usize as *mut sift_abi::PgNode);
    }
    Ok(ptr::null_mut())
}
pub fn path_has_sift(
    root: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    allow_base_rel: bool,
) -> Result<bool, SiftError> {
    if p.is_null() || root.is_null() {
        return Ok(false);
    }
    let p0 = join_host::complex::tail::path_info(p)?;
    let tag = (p0[0] & 0xff) as u32;
    if tag == 13 && (join_host::ext::tail::custom_path(p)?[0] & 32) != 0 {
        return Ok(true);
    }
    let sub = unwrap_path(p)?;
    if !sub.is_null() {
        return path_has_sift(root, sub, allow_base_rel);
    }
    if tag == 14 {
        let sr = if p0[2] != 0 {
            let s = join_host::structs::relation_subquery(p0[2] as usize as *mut sift_abi::PgNode)?
                [0] as usize as *mut sift_abi::PgNode;
            if !s.is_null() { s } else { root }
        } else {
            root
        };
        return path_has_sift(
            sr,
            join_host::complex::tail::path_children(p)?[0] as usize as *mut sift_abi::PgNode,
            allow_base_rel,
        );
    }
    if tag == 5 || tag == 6 {
        let subs = join_host::complex::tail::path_children(p)?[0] as usize as *mut sift_abi::PgNode;
        for item in unsafe {
            sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::HostIndexOptInfo>((subs).cast())
        } {
            if path_has_sift(root, item.cast(), allow_base_rel)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if matches!(tag, 2..=4) {
        let jp = join_host::structs::tail::join_path(p)?;
        return Ok(path_has_sift(
            root,
            jp[2] as usize as *mut sift_abi::PgNode,
            allow_base_rel,
        )? || path_has_sift(
            root,
            jp[3] as usize as *mut sift_abi::PgNode,
            allow_base_rel,
        )?);
    }
    if p0[2] != 0 {
        let r0 = join_host::structs::relation(p0[2] as usize as *mut sift_abi::PgNode)?[0];
        let rti = (r0 >> 32) as u32;
        let parse = join_host::structs::planner(root)?[0];
        let rtable = join_host::structs::query_flags(parse)?[1] as usize as *mut sift_abi::PgNode;
        if (r0 & 0xff) == 0 && rti > 0 && (rti as usize) <= list_len(rtable.cast())? {
            let sr = join_host::structs::planner_relation(root, u64::from(rti))?[1];
            let rte = if !sr.is_null() {
                sr
            } else {
                join_host::complex::tail::rte_by_index(rtable, u64::from(rti))?.1 as usize
                    as *mut sift_abi::PgNode
            };
            if !rte.is_null() {
                let rk = (join_host::complex::tail::rte_info(rte)?.0 & 0xff) as u32;
                if rk == 6 {
                    return cte_touches_sift(root, rte);
                }
                if allow_base_rel && rk == 0 {
                    return join_rels_have_index(
                        root.cast(),
                        bms_singleton(rti)? as usize as *mut sift_abi::PgNode,
                    );
                }
            }
        }
    }
    Ok(false)
}
pub extern "C" fn sift_agg_path_has_sift_op(
    root: *mut sift_abi::HostPlannerInfo,
    p: *const sift_abi::handles::Path,
) -> bool {
    let p: *const sift_abi::PgNode = p.cast();
    pg_call_ret(false, || path_has_sift((root).cast(), p.cast_mut(), false))
}
#[repr(C)]
struct VarCheck {
    hdr: ExprCbHeader,
    target: u64,
    ok: bool,
}
pub fn cb_walk_vars_in_target(ctx: *mut sift_abi::PgNode, n: u64) -> Result<bool, SiftError> {
    let vc = unsafe { &mut *ctx.cast::<VarCheck>() };
    if n == 0 || !vc.ok {
        return Ok(false);
    }
    let exprs = join_host::pathtarget_exprs(vc.target as usize as *mut sift_abi::PgNode)?;
    if list_member(exprs, n)? {
        return Ok(false);
    }
    let tag = pg_node_tag(n as usize as *mut sift_abi::PgNode)?;
    let is_exec_param =
        tag == 3 && (join_host::structs::parameter(n, ptr::null_mut())?[0] & 0xffff_ffff) == 1;
    if matches!(tag, 1 | 11 | 8 | 12 | 13 | 10) || is_exec_param {
        vc.ok &= tag == 1
            && pg_var_info(n as usize as *mut sift_abi::PgNode)?.3 == 0
            && target_has(vc.target, n)?;
        return Ok(false);
    }
    Ok(join_host::mutate(n, ptr::from_mut(vc).cast(), 1, &[])?[0] != 0)
}
fn expr_resolvable(target: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    if join_host::volatile(n)? != 0 {
        return Ok(false);
    }
    let mut vc = VarCheck {
        hdr: ExprCbHeader {
            step: |c, n| cb_walk_vars_in_target(c, n).map(u64::from),
        },
        target,
        ok: true,
    };
    cb_walk_vars_in_target((&raw mut vc).cast(), n)?;
    Ok(vc.ok)
}
struct BaggPlanItem {
    kind: u32,
    aggref: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    filter: *mut sift_abi::PgNode,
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
pub fn cb_walk_collect_aggs(ctx: *mut sift_abi::PgNode, n: u64) -> Result<bool, SiftError> {
    let bp = unsafe { &mut *ctx.cast::<BaggPlan>() };
    if n == 0 || !bp.ok {
        return Ok(false);
    }
    let tag = pg_node_tag(n as usize as *mut sift_abi::PgNode)?;
    if bp.keys_pass {
        if tag == 12 {
            return Ok(false);
        }
        for item in unsafe {
            sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::HostIndexOptInfo>(
                (bp.keys as usize as *mut sift_abi::PgList).cast(),
            )
        } {
            if pg_equal(n as usize as *mut sift_abi::PgNode, item.cast())? {
                return Ok(false);
            }
        }
        if tag == 1 {
            bp.ok = false;
            return Ok(false);
        }
        return Ok(join_host::mutate(n, ptr::from_mut(bp).cast(), 1, &[])?[0] != 0);
    }
    if tag == 12 {
        for it in &bp.aggs {
            if pg_equal(it.aggref, n as usize as *mut sift_abi::PgNode)? {
                return Ok(false);
            }
        }
        let ag = join_host::complex::aggregate_properties(n as usize as *mut sift_abi::PgNode)?;
        let flags0 = ag.0;
        let pkind = ((flags0 >> 8) & 0xff) as u32;
        let agglevelsup = ((flags0 >> 16) & 0xffff) as u32;
        let nargs = (flags0 >> 32) as i32;
        let arg = ag.1;
        let filter = ag.2;
        let restype = ag.3 as u32;
        let incoll = (ag.3 >> 32) as u32;
        let (atyp, acoll) = if arg != 0 {
            let e = pg_expr_type_mod_coll(arg as usize as *mut sift_abi::PgNode)?;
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
                aggref: n as usize as *mut sift_abi::PgNode,
                arg: if pkind == SAGG_COUNT_STAR {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                } else {
                    arg as usize as *mut sift_abi::PgNode
                },
                filter: filter as usize as *mut sift_abi::PgNode,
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
    Ok(join_host::mutate(n, ptr::from_mut(bp).cast(), 1, &[])?[0] != 0)
}
#[repr(C)]
struct RemapOuterCtx {
    hdr: ExprCbHeader,
    tlist: u64,
}
pub fn cb_mutate_remap_outer(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let c = unsafe { &*ctx.cast::<RemapOuterCtx>() };
    for te in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<c_void>(
            (c.tlist as usize as *mut sift_abi::PgList).cast(),
        )
    } {
        let ti = join_host::structs::target(te.cast())?;
        if ti[2] == 0
            && pg_equal(
                ti[0] as usize as *mut sift_abi::PgNode,
                n as usize as *mut sift_abi::PgNode,
            )?
        {
            let (ty, tm, co) = pg_expr_type_mod_coll(ti[0] as usize as *mut sift_abi::PgNode)?;
            return join_host::complex::make_var(
                u64::from(OUTER_VAR),
                ti[1],
                u64::from(ty),
                tm as u32 as u64,
                u64::from(co),
            )
            .map(|v| v[0]);
        }
    }
    if pg_node_tag(n as usize as *mut sift_abi::PgNode)? == 1 {
        let resno = child_resno(c.tlist, n)?;
        if resno > 0 {
            let (_, _, ty, _, tm, co, _) = pg_var_info(n as usize as *mut sift_abi::PgNode)?;
            return join_host::complex::make_var(
                u64::from(OUTER_VAR),
                resno as u64,
                u64::from(ty),
                tm as u32 as u64,
                u64::from(co),
            )
            .map(|v| v[0]);
        }
        return Ok(n);
    }
    join_host::mutate(n, ctx, 0, &[]).map(|v| v[0])
}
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
            root.cast::<c_void>(),
            input_rel.cast::<c_void>(),
            output_rel.cast::<c_void>(),
            extra,
        );
        let in_path = join_host::structs::relation_paths(in_r.cast())?[2];
        if in_path == 0 {
            return Ok(());
        }
        let out2 = join_host::structs::relation_paths(out_r.cast())?;
        let mut has_native = false;
        for &pl in &[
            out2[0] as usize as *mut sift_abi::PgNode,
            out2[1] as usize as *mut sift_abi::PgNode,
        ] {
            if has_native {
                break;
            }
            for mut q in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>((pl).cast()) } {
                while !q.is_null() {
                    let tag = (join_host::complex::tail::path_info(q.cast())?[0] & 0xff) as u32;
                    if tag == 13 {
                        break;
                    }
                    if tag == 8 {
                        q = ptr::null_mut();
                        break;
                    }
                    q = unwrap_path(q.cast())?.cast();
                }
                if !q.is_null() && (join_host::ext::tail::custom_path(q.cast())?[0] & 32) != 0 {
                    has_native = true;
                    break;
                }
            }
        }
        let gexprs = join_host::ext::group_exprs_of(r.cast())?;
        let gucs = pg_cost_gucs()?;
        let r0 = join_host::structs::planner(r.cast())?;
        let q0 = join_host::structs::query_flags(r0[0])?;
        let q1 = join_host::structs::query_clauses(r0[0])?;
        let in0 = join_host::structs::relation(in_r.cast())?;
        let is_base_rel = (in0[0] & 0xff) == 0
            && (join_host::complex::tail::planner_rte_info(r.cast(), in0[0] >> 32)?.0 & 0xff) == 0;
        let fail = u32::from(!gucs.sift_enable_agg)
            | (u32::from(gucs.sift_planning_without_sift_agg) << 1)
            | (u32::from((q0[0] & 0xff) != 1) << 2)
            | (u32::from(q1[3] != 0) << 3)
            | (u32::from(join_host::ext::query_has_rls_root(r.cast())? != 0) << 4)
            | (u32::from(((r0[3] >> 2) & 1) != 0) << 5)
            | (u32::from(((q0[0] >> 14) & 1) != 0) << 6)
            | (u32::from(((q0[0] >> 9) & 1) != 0) << 7)
            | (u32::from(
                join_host::complex::tail::path_info(in_path as usize as *mut sift_abi::PgNode)?[3]
                    != 0,
            ) << 8)
            | (u32::from(is_base_rel) << 9)
            | (u32::from(!path_has_sift(
                r.cast(),
                in_path as usize as *mut sift_abi::PgNode,
                false,
            )?) << 10)
            | (u32::from(has_native) << 11);
        let in_pt = join_host::structs::tail::path_keys(in_path as usize as *mut sift_abi::PgNode)?;
        let in_ncols = list_len(in_pt[1] as usize as *mut sift_abi::PgList)? as i32;
        if !bagg_plan_gate_ok(
            fail,
            in_ncols,
            SIFT_PIPE_MAX_COLS as i32,
            list_len(gexprs.cast())? as i32,
            BAGG_MAX_KEYS as i32,
        ) {
            return Ok(());
        }
        let mut bp = BaggPlan {
            hdr: ExprCbHeader {
                step: |c, n| cb_walk_collect_aggs(c, n).map(u64::from),
            },
            in_pt: in_pt[0],
            keys: 0,
            aggs: Vec::new(),
            ok: true,
            keys_pass: false,
        };
        for k in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>((gexprs).cast()) } {
            if !expr_resolvable(bp.in_pt, k as usize as u64)? {
                return Ok(());
            }
            bp.keys = list_append(bp.keys, pg_copy_object(k.cast())?)?;
        }
        let having = if !ex.is_null() {
            join_host::grouppathextradata_havingqual(ex.cast())?
        } else {
            0
        };
        let out_exprs = join_host::structs::relation(out_r.cast())?[3];
        for pass in 0..2 {
            bp.keys_pass = pass == 1;
            let bpp = (&raw mut bp).cast::<c_void>();
            cb_walk_collect_aggs(bpp.cast(), out_exprs)?;
            if having != 0 {
                cb_walk_collect_aggs(bpp.cast(), having)?;
            }
            if !bp.ok || (pass == 0 && bp.keys == 0 && bp.aggs.is_empty()) {
                return Ok(());
            }
        }
        let (mut scan_tlist, mut agg_items) = (0u64, 0u64);
        for item in unsafe {
            sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::HostIndexOptInfo>(
                (bp.keys as usize as *mut sift_abi::PgList).cast(),
            )
        } {
            let k = pg_copy_object(item.cast())?;
            let resno = (list_len(scan_tlist as usize as *mut sift_abi::PgList)? + 1) as u64;
            scan_tlist = list_append(scan_tlist, join_host::make_target_entry(k, resno)?)?;
        }
        for it in &bp.aggs {
            let meta = list_make_ints(&[
                it.kind as i32,
                it.arg_typid as i32,
                it.restype as i32,
                i32::from(it.is_gen),
            ])?;
            let resno = (list_len(scan_tlist as usize as *mut sift_abi::PgList)? + 1) as u64;
            scan_tlist = list_append(
                scan_tlist,
                join_host::make_target_entry(pg_copy_object(it.aggref)?, resno)?,
            )?;
            let item = list_make_ptrs(&[
                meta,
                pg_copy_object(it.arg)?,
                pg_copy_object(it.filter)?,
                pg_copy_object(it.aggref)?,
            ])?;
            agg_items = list_append(agg_items, u64_p(item))?;
        }
        let ip1 = join_host::structs::tail::path_costs(in_path as usize as *mut sift_abi::PgNode)?;
        let in_rows = f64::from_bits(ip1[0]);
        let groups = f64::from_bits(join_host::estimate_groups(
            r.cast(),
            bp.keys as usize as *mut sift_abi::PgNode,
            ip1[0],
        )?);
        let (startup, total) = bagg_plan_costs(
            f64::from_bits(ip1[2]),
            gucs.cpu_operator_cost,
            gucs.cpu_tuple_cost,
            list_len(bp.keys as usize as *mut sift_abi::PgList)? as i32,
            bp.aggs.len() as i32,
            in_ncols,
            in_rows,
            batch_path_rows(in_path)?,
            groups,
        );
        let priv_l = list_make_ptrs(&[
            scan_tlist,
            bp.keys,
            agg_items,
            pg_copy_object(having as usize as *mut sift_abi::PgNode)?,
        ])?;
        let cpaths = list_make_ptrs(&[in_path])?;
        let cp = join_host::complex::tail::custom_path_for_dimension(
            out_r.cast(),
            startup.to_bits(),
            total.to_bits(),
            groups.to_bits(),
            priv_l,
            cpaths,
            (ip1[3] >> 32) as i32 as i64 as u64,
        )?;
        join_host::add_path(out_r.cast(), cp)?;
        Ok(())
    });
}
pub fn bagg_plan_path(
    _root: *mut sift_abi::PgNode,
    _rel: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgNode,
    _clauses: *mut sift_abi::PgNode,
    custom_plans: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = join_host::ext::tail::custom_path(best)?;
    let priv_l = cp[2] as usize as *mut sift_abi::PgNode;
    let ctlist = join_host::structs::tail::plan(list_nth(custom_plans.cast(), 0)?.cast())?[1];
    let mut rctx = RemapOuterCtx {
        hdr: ExprCbHeader {
            step: cb_mutate_remap_outer,
        },
        tlist: ctlist,
    };
    let rp = (&raw mut rctx).cast::<c_void>();
    let mut keys_out = 0u64;
    let keys_in = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
    for k in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>((keys_in).cast()) } {
        let m = cb_mutate_remap_outer(rp.cast(), pg_copy_object(k.cast())?)?;
        let dres = if m != 0 && pg_node_tag(m as usize as *mut sift_abi::PgNode)? == 1 {
            let v = pg_var_info(m as usize as *mut sift_abi::PgNode)?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let coll = pg_expr_type_mod_coll(k.cast())?.2;
        let entry = list_make_ptrs(&[
            join_host::make_integer(i64::from(dres) as u64)?,
            join_host::make_integer(u64::from(coll))?,
            m,
        ])?;
        keys_out = list_append(keys_out, u64_p(entry))?;
    }
    let mut aggs_out = 0u64;
    let aggs_in = list_nth(priv_l.cast(), 2)?.cast::<c_void>();
    for i in 0..list_len(aggs_in.cast())? {
        let item = list_nth(aggs_in.cast(), i)?.cast::<c_void>();
        let meta = list_nth(item.cast(), 0)?.cast::<c_void>();
        let marg =
            cb_mutate_remap_outer(rp.cast(), pg_copy_object(list_nth(item.cast(), 1)?.cast())?)?;
        let mfilt =
            cb_mutate_remap_outer(rp.cast(), pg_copy_object(list_nth(item.cast(), 2)?.cast())?)?;
        let gref = if list_nth_int(meta.cast(), 3)? != 0 {
            join_host::complex::copy(
                list_nth(item.cast(), 3)?.cast(),
                (i + 1) as u64,
                list_nth_int(meta.cast(), 1)? as u32 as u64,
            )?
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let dres = if marg != 0 && pg_node_tag(marg as usize as *mut sift_abi::PgNode)? == 1 {
            let v = pg_var_info(marg as usize as *mut sift_abi::PgNode)?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let entry = list_make_ptrs(&[
            u64_p(meta),
            join_host::make_integer(i64::from(dres) as u64)?,
            marg,
            mfilt,
            u64_p(gref),
        ])?;
        aggs_out = list_append(aggs_out, u64_p(entry))?;
    }
    let best_rows = f64::from_bits(join_host::structs::tail::path_costs(best)?[0]);
    let rows_int = best_rows.min(f64::from(i32::MAX)) as i32;
    let cpriv = list_make_ptrs(&[
        keys_out,
        aggs_out,
        join_host::make_integer(i64::from(rows_int) as u64)?,
    ])?;
    join_host::complex::tail::custom_scan_plan(
        2,
        tlist,
        list_nth(priv_l.cast(), 3)?.cast(),
        cp[3],
        custom_plans,
        list_nth(priv_l.cast(), 0)?.cast(),
        cpriv,
        0,
    )
    .map(|v| v[0])
}
