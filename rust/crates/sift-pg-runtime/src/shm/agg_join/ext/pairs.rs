use crate::shm::agg_join::{call_join, run_join};
use core::ffi::c_void;
use sift_col_api::agg_join::join_path::{JoinPathCostIn, compute_join_path_costs};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, SIFT_AGG_RESID_COLS};
use sift_pg_agg_exec::distinct_key::sift_distinct_type_ok;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::ir::shape_refuse::{
    SiftJoinShape, sift_shape_build_bytes, sift_shape_join,
};
use sift_pg_agg_plan::plan::join::pg::{
    CSiftAggExistsSplit, ExprCbHeader, INDEX_VAR, OID_BOOL, SIFT_AGG_XFLAG_VATT, bms_equal,
    list_append, list_len, list_make_ints, list_make_ptrs, list_nth, p_u64, pc_u64, pg_copy_object,
    pg_cost_gucs, pg_equal, pg_expr_type_mod_coll, pg_node_tag, pg_pull_varnos, pg_var_info, u64_p,
    u64_pm,
};
use sift_planner::join::pair_period::{
    pair_flag_attno_valid, pair_need_block, pair_resid_slot_plan,
};
#[repr(C)]
struct PairCtx {
    hdr: ExprCbHeader,
    p: u64,
    root: u64,
    in_sub: i32,
    in_short: i32,
    ok: bool,
}
fn pair_source(p: u64, n: u64, out: &mut CSiftAggCol) -> Result<bool, SiftError> {
    if join_host::ext::result_type(0, 0, n)?[3] != 0 {
        return Ok(join_host::ext::read_column(p, n, 3, &[u64_pm(out)])?[0] != 0);
    }
    let tag = pg_node_tag(n)?;
    let p0 = join_host::structs::tail::aggregate_plan(p)?;
    let p1 = join_host::structs::tail::element_plan(p)?;
    if tag == 1 {
        let (varno, varattno, _, _, _, _, _) = pg_var_info(n)?;
        if varno == INDEX_VAR {
            *out = CSiftAggCol {
                attno: i32::from(varattno),
                typid: OID_BOOL,
                ..unsafe { core::mem::zeroed() }
            };
            let ntests = unsafe { (&*pc_u64::<CSiftAggExt>(p0[3])).ntests };
            return Ok(pair_flag_attno_valid(i32::from(varattno), ntests));
        }
    }
    if p1[1] != 0 {
        let erelids = join_host::structs::relation(p1[1])?[1];
        if bms_equal(pg_pull_varnos(p0[0], n)?, erelids)? {
            return Ok(join_host::ext::unnest_tests(p, n, 6, &[u64_pm(out)])?[0] != 0);
        }
    }
    if tag != 1 {
        let relids = join_host::structs::relation(p0[1])?[1];
        if bms_equal(pg_pull_varnos(p0[0], n)?, relids)?
            && join_host::ext::read_column(p, n, 4, &[u64_pm(out)])?[0] != 0
            && out.src == 0
        {
            return Ok(true);
        }
        return Ok(false);
    }
    let (_, _, _, varlevelsup, _, _, _) = pg_var_info(n)?;
    if varlevelsup != 0 {
        return Ok(false);
    }
    Ok(
        join_host::ext::read_column(p, n, 0, &[1, u64_pm(out)])?[0] != 0
            || join_host::ext::read_column(p, n, 1, &[u64_pm(out)])?[0] != 0,
    )
}
pub fn cb_mutate_unnulled(n: u64) -> Result<u64, SiftError> {
    if n != 0 && pg_node_tag(n)? == 1 {
        return join_host::complex::ast(n, 0, 5, &[]).map(|out| out[0]);
    }
    let mut hdr = ExprCbHeader { kind: 2 };
    join_host::mutate(n, u64_pm(&mut hdr), 0, &[]).map(|out| out[0])
}
fn pair_make_var(p: u64, n: u64, src: u64) -> Result<u64, SiftError> {
    let x_ptr = join_host::structs::tail::aggregate_plan(p)?[3];
    let x = unsafe { &mut *p_u64::<CSiftAggExt>(x_ptr) };
    let mut found = -1i32;
    for j in 0..x.nrcol {
        let ps = join_host::structs::tail::pair_source(p, j as u64, 0, &[])?[0];
        if pg_equal(ps, src)? {
            found = j;
            break;
        }
    }
    let found_opt = if found >= 0 && (found as usize) < (x.nrcol as usize) {
        Some(found as usize)
    } else {
        None
    };
    let Some((i, is_new)) =
        pair_resid_slot_plan(x.nrcol.max(0) as usize, SIFT_AGG_RESID_COLS, found_opt)
    else {
        return Ok(0);
    };
    let idx = i;
    if is_new {
        if !pair_source(p, src, &mut x.rcol[idx])? {
            return Ok(0);
        }
        join_host::structs::tail::pair_source(p, idx as u64, 1, &[src])?[0];
        x.nrcol += 1;
    }
    let (_, typmod, coll) = pg_expr_type_mod_coll(n)?;
    join_host::complex::ast(
        1,
        (i + 1) as u64,
        2,
        &[
            u64::from(x.rcol[idx].typid),
            typmod as u32 as u64,
            u64::from(coll),
            0,
            1,
        ],
    )
    .map(|out| out[0])
}
pub fn cb_mutate_pair_var(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    let c = unsafe { &mut *ctx.cast::<PairCtx>() };
    if n == 0 || !c.ok {
        return Ok(n);
    }
    let mut ov = [0u64; 2];
    run_join(
        60,
        &[c.p, c.root, n, c.in_sub as u64, c.in_short as u64],
        &mut ov,
    )?;
    match ov[0] {
        0 => Ok(n),
        1 => {
            c.ok = false;
            Ok(n)
        }
        2 => Ok(ov[1]),
        3 => {
            c.in_sub += 1;
            let res = join_host::mutate(n, u64_pm(c), 0, &[]).map(|out| out[0]);
            c.in_sub -= 1;
            res
        }
        4 => cb_mutate_pair_var(ctx, ov[1]),
        5 => {
            let is_ptr = u64_pm(&mut c.in_short);
            join_host::mutate(n, u64_pm(c), 3, &[c.root, is_ptr]).map(|out| out[0])
        }
        _ => join_host::mutate(n, u64_pm(c), 0, &[]).map(|out| out[0]),
    }
}
pub(crate) fn pair_expr(p: u64, e: u64) -> Result<u64, SiftError> {
    let root = join_host::structs::tail::aggregate_plan(p)?[0];
    let mut ctx = PairCtx {
        hdr: ExprCbHeader { kind: 1 },
        p,
        root,
        in_sub: 0,
        in_short: 0,
        ok: true,
    };
    let start = if join_host::ext::read_column(p, 0, 6, &[])?[0] != 0 {
        join_host::ext::read_column(p, e, 7, &[])?[0]
    } else {
        e
    };
    let out = cb_mutate_pair_var((&raw mut ctx).cast::<c_void>(), start)?;
    Ok(if ctx.ok { out } else { 0 })
}
pub(crate) fn handle_pairs_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            180 => {
                if c == -1 {
                    out[0] = pair_make_var(a, b, in_u64[0])?;
                } else {
                    let src = cb_mutate_unnulled(b)?;
                    out[0] = src;
                    out[1] = join_host::ext::read_column(a, src, 5, &[])?[0]
                        | (join_host::ext::result_type(0, 0, src)?[3] << 1)
                        | (join_host::ext::node_errors(src, 0, 0)?[0] << 2);
                }
            }
            181 => {
                if c == 0 {
                    out[0] = join_host::ext::plain_var(a, b, 2)?[0];
                } else if c == 1 {
                    out[0] = join_host::ext::result_type(0, 0, b)?[3];
                } else {
                    let nt = join_host::structs::parameter(0, b)?;
                    if nt[3] == 0 {
                        let present = join_host::complex::tail::lookup(a, nt[2], 10, &[])?[0];
                        if present != 0 {
                            out[0] = join_host::complex::ast(b, present, 8, &[])?[0];
                        }
                    }
                }
            }
            182 => out[0] = join_host::ext::node_errors(a, 0, if b == 1 { 1 } else { 2 })?[0],
            183 => return join_host::structs::placeholder(b, a),
            184 => {
                let phl = join_host::structs::planner_costs(a)?[1];
                let mut ems = 0u64;
                if phl != 0 {
                    let ecs = join_host::structs::planner_relids(a)?[3];
                    let nec = list_len(ecs)?;
                    for i in 0..nec {
                        let ec = list_nth(ecs, i)?;
                        let eci = join_host::structs::equivalence(ec)?;
                        if eci[3] != 0 {
                            let nm = list_len(eci[1])?;
                            for j in 0..nm {
                                let em = list_nth(eci[1], j)?;
                                ems = list_append(ems, join_host::structs::member(em)?[0])?;
                            }
                        }
                    }
                }
                out[0] = u64::from(phl != 0);
                out[1] = ems;
            }
            185 => {
                if c == 0 {
                    out[0] = join_host::ext::ordered_quals(a, b, 0, &[])?[0];
                } else {
                    let x_ptr = join_host::structs::tail::aggregate_plan(a)?[3];
                    let x = &mut *p_u64::<CSiftAggExt>(x_ptr);
                    if c == 1 {
                        x.resid = p_u64(list_append(u64_pm(x.resid), b)?);
                    } else {
                        let idx = (c - 2) as usize;
                        x.on[idx] = p_u64(list_append(u64_pm(x.on[idx]), b)?);
                    }
                }
            }
            186 => {
                if c == 0 {
                    out[0] = u64_pm((&*pc_u64::<CSiftAggJoinShape>(a)).elem_nest);
                } else {
                    let sx = &*pc_u64::<CSiftAggExistsSplit>(b);
                    let cx = join_host::complex::build_expr(u64_p(sx.cx), 0, 4, &[])?[0];
                    let args = join_host::structs::case_expr(cx)?[0];
                    let nargs = list_len(args)?;
                    let mut ok = true;
                    for i in 0..nargs {
                        let w = list_nth(args, i)?;
                        let wres = join_host::structs::case_when(w, 0)?[1];
                        let flag = join_host::ext::unnest_tests(a, u64_p(sx.sp), 5, &[wres])?[0]
                            as i64 as i32;
                        if flag < 0 {
                            ok = false;
                            break;
                        }
                        let fv = join_host::complex::ast(
                            u64::from(INDEX_VAR),
                            i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                            2,
                            &[u64::from(OID_BOOL), (-1i32) as u32 as u64, 0, 0],
                        )?[0];
                        join_host::update_expression(w, fv, 0)?[0];
                    }
                    let mut e = 0u64;
                    if ok {
                        let els = join_host::ext::exists(b, 0, 6, &[])?[0];
                        let flag = join_host::ext::unnest_tests(a, u64_p(sx.sp), 5, &[els])?[0]
                            as i64 as i32;
                        if flag < 0 {
                            ok = false;
                        } else {
                            let fv = join_host::complex::ast(
                                u64::from(INDEX_VAR),
                                i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                                2,
                                &[u64::from(OID_BOOL), (-1i32) as u32 as u64, 0, 0],
                            )?[0];
                            let cx2 = join_host::complex::build_expr(cx, fv, 4, &[])?[0];
                            e = pair_expr(a, cx2)?;
                            ok = e != 0;
                        }
                    }
                    if ok {
                        let x_ptr = join_host::structs::tail::aggregate_plan(a)?[3];
                        let x = &mut *p_u64::<CSiftAggExt>(x_ptr);
                        x.resid = p_u64(list_append(u64_pm(x.resid), e)?);
                    }
                    out[0] = u64::from(ok);
                }
            }
            187 => {
                out[0] = u64::from(
                    a != 0
                        && (join_host::complex::tail::range_table(a, 0, 3, &[])?[0] & 0xff) == 13
                        && (join_host::ext::tail::custom_path(a)?[0] & 8) != 0,
                );
            }
            188 => {
                if b == 0 {
                    out[0] = join_host::sort(a, 0, 5, &[])?[0];
                } else {
                    let p = join_host::complex::tail::range_table(a, 0, 3, &[])?;
                    out[0] = if p[3] != 0 {
                        join_host::structs::tail::path_params(p[3])?[1]
                    } else {
                        0
                    };
                    out[1] = join_host::structs::tail::path_keys(a)?[0];
                }
            }
            189 => {
                if c == 0 {
                    let parse = join_host::structs::planner(a)?[0];
                    let tf = f64::from_bits(join_host::structs::planner_costs(a)?[0]);
                    let q0 = join_host::structs::query_flags(parse)?;
                    let q2 = join_host::structs::query_limits(parse)?;
                    let sr = join_host::ext::query_errors(parse, 0, 0, &[])?[0] != 0;
                    let hr =
                        q2[0] != 0 && join_host::ext::planned_errors(a, q2[0], 1, &[])?[0] != 0;
                    let tr = join_host::ext::planned_errors(a, q0[2], 1, &[])?[0] != 0;
                    out[0] = u64::from(pair_need_block(
                        q2[1] != 0,
                        tf,
                        ((q0[0] >> 9) & 1) != 0,
                        ((q0[0] >> 10) & 1) != 0,
                        sr,
                        hr,
                        tr,
                    ));
                } else if c == 15 {
                    out[0] = join_host::ext::query_errors(
                        join_host::structs::planner(a)?[0],
                        0,
                        0,
                        &[],
                    )?[0];
                    out[1] = join_host::structs::tail::aggregate_path(b, 2)?[0];
                } else if c == 16 {
                    let parse = join_host::structs::planner(a)?[0];
                    let q0 = join_host::structs::query_flags(parse)?;
                    let q1 = join_host::structs::query_clauses(parse)?;
                    let ap = join_host::structs::tail::aggregate_path(b, 0)?;
                    out[0] = u64::from(
                        join_host::ext::query_errors(parse, 0, 1, &[])?[0] != 0
                            || join_host::ext::query_errors(q1[1], q0[2], 2, &[])?[0] != 0,
                    );
                    out[1] = ap[0];
                    out[2] = ap[1];
                } else if c == 17 {
                    let parse = join_host::structs::planner(a)?[0];
                    let up = join_host::complex::tail::range_table(b, 0, 7, &[])?;
                    out[0] = join_host::ext::query_errors(parse, 0, 0, &[])?[0];
                    out[1] = up[0];
                    out[2] = up[1];
                } else if c == 18 {
                    out[1] = join_host::structs::tail::path_keys(b)?[0];
                } else if c == 100 {
                    let parent = join_host::complex::tail::range_table(b, 0, 3, &[])?[2];
                    out[0] = if parent != 0 {
                        join_host::structs::relation_subquery(parent)?[0]
                    } else {
                        0
                    };
                    out[1] = if parent != 0 {
                        join_host::structs::relation(parent)?[2]
                    } else {
                        0
                    };
                    out[2] = join_host::structs::tail::path_keys(b)?[0];
                    out[3] = join_host::complex::tail::range_table(b, 0, 4, &[])?[0];
                } else if c == 101 {
                    let lp = join_host::structs::tail::aggregate_path(b, 1)?;
                    out[0] = u64::from(
                        join_host::ext::planned_errors(a, lp[0], 1, &[])?[0] != 0
                            || join_host::ext::planned_errors(a, lp[1], 1, &[])?[0] != 0,
                    );
                    out[1] = lp[2];
                } else if c == 102 {
                    let cp = join_host::ext::tail::custom_path(b)?[0];
                    out[0] = u64::from((cp & 17) != 0);
                }
            }
            190 => {
                let r0 = join_host::structs::relation(b)?;
                let ixlist = join_host::structs::relation_subquery(b)?[2];
                let mut e = in_u64[0];
                if ixlist != 0 && (r0[0] & 0xff) == 2 {
                    let top = join_host::structs::relation_partitions(b, 0)?[1];
                    e = join_host::index_match(a, e, 1, &[b, top])?[0];
                }
                let mut key = false;
                let nix = list_len(ixlist)?;
                for i in 0..nix {
                    if key {
                        break;
                    }
                    let ix = list_nth(ixlist, i)?;
                    let nkeys = join_host::structs::tail::index(ix)?[2] & 0xffff;
                    for k in 0..nkeys {
                        if join_host::index_match(ix, e, 0, &[k])?[0] != 0 {
                            key = true;
                            break;
                        }
                    }
                }
                out[0] = u64::from(key);
            }
            191 => out[0] = pair_expr(a, b)?,
            _ => {}
        }
        Ok(out)
    }
}
#[allow(clippy::too_many_arguments)]
fn make_join_path(
    joinrel: u64,
    op: u64,
    ip: u64,
    jtype: u32,
    jointype: i32,
    restrictlist: u64,
    nequi: i32,
    vec_child: bool,
    okeys: u64,
    ikeys: u64,
    resid: u64,
    post: u64,
    build_bytes: f64,
    rows: f64,
    parallel_aware: bool,
    parallel_workers: i32,
) -> Result<u64, SiftError> {
    let gucs = pg_cost_gucs()?;
    let hmem = join_host::ext::budgets(0)?[0];
    let dis_hj = !gucs.enable_hashjoin && (gucs.enable_mergejoin || gucs.enable_nestloop);
    let op1 = join_host::structs::tail::path_costs(op)?;
    let op2 = join_host::structs::tail::path_keys(op)?;
    let ip1 = join_host::structs::tail::path_costs(ip)?;
    let nparts = if build_bytes > (hmem / 2) as f64 {
        f64::from(sift_spill_nparts(build_bytes as u64, hmem / 2))
    } else {
        1.0
    };
    let probe_bytes =
        sift_shape_build_bytes(f64::from_bits(op1[0]), f64::from(op2[2] as i32)) as f64;
    let costs = compute_join_path_costs(&JoinPathCostIn {
        build_bytes,
        hash_mem_bytes: hmem,
        nparts,
        probe_bytes,
        blcksz: f64::from(gucs.blcksz),
        seq_page_cost: gucs.seq_page_cost,
        cpu_tuple_cost: gucs.cpu_tuple_cost,
        cpu_operator_cost: gucs.cpu_operator_cost,
        disable_cost: gucs.disable_cost,
        nequi,
        vec_child,
        dis_hj,
        op_startup: f64::from_bits(op1[1]),
        op_total: f64::from_bits(op1[2]),
        op_rows: f64::from_bits(op1[0]),
        ip_total: f64::from_bits(ip1[2]),
        ip_rows: f64::from_bits(ip1[0]),
        out_rows: rows,
    });
    let dis_nodes = (op1[3] >> 32) as i32 + (ip1[3] >> 32) as i32 + i32::from(dis_hj);
    let jr_par = ((join_host::structs::relation(joinrel)?[0] >> 19) & 1) != 0;
    let op_ps = ((join_host::complex::tail::range_table(op, 0, 3, &[])?[0] >> 11) & 1) != 0;
    let ip_ps = ((join_host::complex::tail::range_table(ip, 0, 3, &[])?[0] >> 11) & 1) != 0;
    let psafe = jr_par && op_ps && ip_ps;
    let bbu = build_bytes as u64;
    let hdr = list_make_ints(&[
        jtype as i32,
        (bbu as u32) as i32,
        ((bbu >> 32) as u32) as i32,
    ])?;
    let jt_node = join_host::make_value(jointype as i64 as u64, 0, 2, &[])?[0];
    let priv_list = list_make_ptrs(&[hdr, okeys, ikeys, resid, post, jt_node, restrictlist])?;
    let cpaths = list_make_ptrs(&[op, ip])?;
    let flags = u64::from(parallel_aware) | (u64::from(psafe) << 1);
    join_host::complex::tail::cost(
        joinrel,
        0,
        5,
        &[
            costs.startup.to_bits(),
            costs.total.to_bits(),
            rows.to_bits(),
            priv_list,
            cpaths,
            dis_nodes as i64 as u64,
            flags,
            parallel_workers as i64 as u64,
        ],
    )
    .map(|out| out[0])
}
pub(crate) fn handle_jp_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        260 => {
            out[0] = u64::from(
                sift_distinct_type_ok(a as u32)
                    && sift_distinct_type_ok(b as u32)
                    && join_host::ext::aggregate_class(c as u64, 1)?[3] != 0,
            );
        }
        261 => {
            let jr_relids = join_host::structs::relation(b)?[1];
            let r0 = join_host::structs::restriction(a, jr_relids)?;
            let r1 = join_host::structs::restriction_relids(a, 1)?;
            out[0] = r0[0];
            out[1] = ((r0[1] >> 5) & 1) | (r1[3] << 32);
            out[2] = r1[1];
            out[3] = r1[2];
        }
        262 => out[0] = join_host::expression_flags(a, 1)?[0],
        263 => {
            let cp = join_host::ext::tail::custom_path(a)?[0];
            out[0] = if b == 0 { cp & 1 } else { (cp >> 5) & 1 };
        }
        264 => {
            if c == 0 {
                let ex = join_host::structs::tail::join_extra(in_u64[0])?;
                let jr_pl = join_host::structs::relation_paths(a)?[0];
                let ir_pl = join_host::structs::relation_paths(b)?[0];
                out[0] = u64::from(ex[2] != 0 && jr_pl != 0);
                out[1] = ir_pl;
                out[2] = jr_pl;
                out[3] = ex[1];
            } else {
                let mut args = Vec::with_capacity(in_u64.len() + 1);
                args.push(in_u64[0]);
                args.push(in_u64[1]);
                args.push((c - 100) as i64 as u64);
                args.extend_from_slice(&in_u64[2..]);
                join_host::complex::tail::cost(a, b, 7, &args)?[0];
            }
        }
        265 => {
            join_host::ext::tail::count(2)?[0]; // SIFT_PLAN_COUNT(joins)
            let or = in_u64[0];
            let ir = in_u64[1];
            let ex = join_host::structs::tail::join_extra(in_u64[2])?;
            let op_p = join_host::structs::relation_paths(or)?[2];
            let ip_p = join_host::structs::relation_paths(ir)?[2];
            let gucs = pg_cost_gucs()?;
            let r0 = join_host::structs::planner(a)?;
            let q0 = join_host::structs::query_flags(r0[0])?;
            let or0 = join_host::structs::relation(or)?;
            let ir0 = join_host::structs::relation(ir)?;
            let jr_relids = join_host::structs::relation(b)?[1];
            let bad = in_u64[3] == 6
                || (ex[0] == 0 && c != 2)
                || !gucs.sift_enable_agg
                || gucs.sift_planning_without_sift_agg
                || (q0[0] & 0xff) != 1
                || ((q0[0] >> 14) & 1) != 0
                || ((or0[0] >> 16) & 1) != 0
                || ((ir0[0] >> 16) & 1) != 0
                || op_p == 0
                || ip_p == 0
                || join_host::complex::tail::range_table(op_p, 0, 3, &[])?[3] != 0
                || join_host::complex::tail::range_table(ip_p, 0, 3, &[])?[3] != 0
                || join_host::ext::node_errors(a, 0, 4)?[0] != 0
                || ((r0[3] >> 2) & 1) != 0;
            if bad {
                return Ok(out);
            }
            if call_join(23, &[a, jr_relids])? == 0
                && !sift_pg_agg_plan::plan::join::batch_agg::path_has_sift(a, op_p, true)?
                && !sift_pg_agg_plan::plan::join::batch_agg::path_has_sift(a, ip_p, true)?
            {
                return Ok(out);
            }
            out[0] = 1;
            out[1] = op_p;
            out[2] = ip_p;
            out[3] = ex[0];
        }
        266 => {
            let op_p = in_u64[0];
            let ip_p = in_u64[1];
            let ip1 = join_host::structs::tail::path_costs(ip_p)?;
            let ip2 = join_host::structs::tail::path_keys(ip_p)?;
            let shape = SiftJoinShape {
                join_type: c,
                hash_mem_bytes: join_host::ext::budgets(0)?[0],
                build_rows: f64::from_bits(ip1[0]),
                build_width: f64::from(ip2[2] as i32),
                nequi: in_u64[3] as i32,
                nother: in_u64[4] as i32,
                nunhashable: 0,
            };
            let mut jtype = 0i32;
            let sv = unsafe { sift_shape_join(&shape, &mut jtype) };
            let jr0 = join_host::structs::relation(b)?;
            if sv != 0
                || call_join(27, &[a, jr0[1]])? != 0
                || call_join(28, &[a, jr0[1]])? != 0
                || call_join(66, &[a, jr0[1], op_p, ip_p, in_u64[2]])? != 0
            {
                return Ok(out);
            }
            let bb =
                sift_shape_build_bytes(f64::from_bits(ip1[0]), f64::from(ip2[2] as i32)) as f64;
            out[0] = 1;
            out[1] = jtype as u32 as u64;
            out[2] = bb.to_bits();
            out[3] = (jr0[0] >> 19) & 1;
        }
        267 => {
            let op_p = in_u64[0];
            let ip_p = in_u64[1];
            let is_par = (c & (1 << 9)) != 0;
            let bb = f64::from_bits(in_u64[8]);
            let jr_rows = f64::from_bits(join_host::structs::relation_size(b)?[0]);
            let rows = if is_par {
                let op_par = join_host::complex::tail::range_table(op_p, 0, 3, &[])?[2];
                let base_op = join_host::structs::relation_paths(op_par)?[2];
                let base_rows = f64::from_bits(join_host::structs::tail::path_costs(base_op)?[0]);
                let op_rows = f64::from_bits(join_host::structs::tail::path_costs(op_p)?[0]);
                jr_rows / (base_rows / op_rows.max(1.0)).max(1.0)
            } else {
                jr_rows
            };
            let dup = |p: u64| -> Result<u64, SiftError> {
                if is_par { pg_copy_object(p) } else { Ok(p) }
            };
            let jt_raw = c & 0xff;
            let cp = make_join_path(
                b,
                op_p,
                ip_p,
                in_u64[2] as u32,
                jt_raw,
                in_u64[3],
                in_u64[9] as i32,
                (c & (1 << 8)) != 0,
                dup(in_u64[4])?,
                dup(in_u64[5])?,
                dup(in_u64[6])?,
                dup(in_u64[7])?,
                bb,
                rows,
                is_par,
                in_i32[0],
            )?;
            join_host::prepare_expression(b, cp, if is_par { 4 } else { 3 })?[0];
        }
        268 => {
            let or_par = join_host::structs::relation_paths(a)?[1];
            if or_par != 0 {
                let pop = list_nth(or_par, 0)?;
                let ip = in_u64[1];
                let ip_ps =
                    ((join_host::complex::tail::range_table(ip, 0, 3, &[])?[0] >> 11) & 1) != 0;
                let pip = if ip_ps {
                    ip
                } else {
                    join_host::sort(join_host::structs::relation_paths(b)?[0], 0, 3, &[])?[0]
                };
                if pop != 0 && pip != 0 {
                    let pop0 = join_host::complex::tail::range_table(pop, 0, 3, &[])?;
                    let pip0 = join_host::complex::tail::range_table(pip, 0, 3, &[])?;
                    if ((pip0[0] >> 12) & 1) == 0 && pop0[3] == 0 && pip0[3] == 0 {
                        out[0] = pop;
                        out[1] = pip;
                        out[2] = join_host::structs::tail::path_costs(pop)?[3] & 0xffff_ffff;
                    }
                }
            }
        }
        269 => {
            out[0] = if b == 0 {
                join_host::structs::tail::path_keys(a)?[1]
            } else {
                join_host::structs::relation(a)?[3]
            };
        }
        _ => {}
    }
    Ok(out)
}
