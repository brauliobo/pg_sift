//! Extension callbacks for `agg_plan_join_b.c`: join paths (260..269) and pairs (180..191).

use core::ffi::c_void;

use sift_col_api::agg_join::join_path::JoinPathCostIn;
use sift_col_api::agg_join::join_path::compute_join_path_costs;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::SIFT_AGG_RESID_COLS;
use sift_planner::join::pair_period::pair_flag_attno_valid;
use sift_planner::join::pair_period::pair_need_block;
use sift_planner::join::pair_period::pair_resid_slot_plan;

use sift_pg_agg_exec::compat::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggExt;
use sift_pg_agg_exec::distinct_key::sift_distinct_type_ok;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::ir::shape_refuse::{
    SiftJoinShape, sift_shape_build_bytes, sift_shape_join,
};
use sift_pg_agg_plan::plan::join::pg::CSiftAggExistsSplit;
use sift_pg_agg_plan::plan::join::pg::ExprCbHeader;
use sift_pg_agg_plan::plan::join::pg::INDEX_VAR;
use sift_pg_agg_plan::plan::join::pg::OID_BOOL;
use sift_pg_agg_plan::plan::join::pg::SIFT_AGG_XFLAG_VATT;
use sift_pg_agg_plan::plan::join::pg::bms_equal;
use sift_pg_agg_plan::plan::join::pg::jpg;
use sift_pg_agg_plan::plan::join::pg::jpg_in;
use sift_pg_agg_plan::plan::join::pg::jpg4;
use sift_pg_agg_plan::plan::join::pg::list_append;
use sift_pg_agg_plan::plan::join::pg::list_len;
use sift_pg_agg_plan::plan::join::pg::list_make_ints;
use sift_pg_agg_plan::plan::join::pg::list_make_ptrs;
use sift_pg_agg_plan::plan::join::pg::list_nth;
use sift_pg_agg_plan::plan::join::pg::p_u64;
use sift_pg_agg_plan::plan::join::pg::pc_u64;
use sift_pg_agg_plan::plan::join::pg::pg_copy_object;
use sift_pg_agg_plan::plan::join::pg::pg_cost_gucs;
use sift_pg_agg_plan::plan::join::pg::pg_equal;
use sift_pg_agg_plan::plan::join::pg::pg_expr_type_mod_coll;
use sift_pg_agg_plan::plan::join::pg::pg_node_tag;
use sift_pg_agg_plan::plan::join::pg::pg_pull_varnos;
use sift_pg_agg_plan::plan::join::pg::pg_var_info;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::u64_pm;

use crate::shm::agg_join::call_join;
use crate::shm::agg_join::run_join;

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
    if jpg4(125, 0, 0, n, &[])?[3] != 0 {
        return Ok(jpg_in(138, p, n, 3, &[u64_pm(out)])? != 0);
    }
    let tag = pg_node_tag(n)?;
    let p0 = jpg4(89, p, 0, 0, &[])?;
    let p1 = jpg4(90, p, 0, 0, &[])?;
    if tag == 1 {
        let (varno, varattno, _, _, _, _, _) = pg_var_info(n)?;
        if varno == INDEX_VAR {
            *out = CSiftAggCol {
                attno: i32::from(varattno),
                typid: OID_BOOL,
                ..unsafe { core::mem::zeroed() }
            };
            // SAFETY: `p0[3]` is `p->xseed` (`CSiftAggExt*`).
            let ntests = unsafe { (&*pc_u64::<CSiftAggExt>(p0[3])).ntests };
            return Ok(pair_flag_attno_valid(i32::from(varattno), ntests));
        }
    }
    if p1[1] != 0 {
        let erelids = jpg4(58, p1[1], 0, 0, &[])?[1];
        if bms_equal(pg_pull_varnos(p0[0], n)?, erelids)? {
            return Ok(jpg_in(137, p, n, 6, &[u64_pm(out)])? != 0);
        }
    }
    if tag != 1 {
        let relids = jpg4(58, p0[1], 0, 0, &[])?[1];
        if bms_equal(pg_pull_varnos(p0[0], n)?, relids)?
            && jpg_in(138, p, n, 4, &[u64_pm(out)])? != 0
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
    Ok(jpg_in(138, p, n, 0, &[1, u64_pm(out)])? != 0 || jpg_in(138, p, n, 1, &[u64_pm(out)])? != 0)
}

pub fn cb_mutate_unnulled(n: u64) -> Result<u64, SiftError> {
    if n != 0 && pg_node_tag(n)? == 1 {
        return jpg(501, n, 0, 5);
    }
    let mut hdr = ExprCbHeader { kind: 2 };
    jpg(17, n, u64_pm(&mut hdr), 0)
}

fn pair_make_var(p: u64, n: u64, src: u64) -> Result<u64, SiftError> {
    let x_ptr = jpg4(89, p, 0, 0, &[])?[3];
    // SAFETY: `x_ptr` is a valid `CSiftAggExt*`.
    let x = unsafe { &mut *p_u64::<CSiftAggExt>(x_ptr) };
    let mut found = -1i32;
    for j in 0..x.nrcol {
        let ps = jpg(98, p, j as u64, 0)?;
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
        jpg_in(98, p, idx as u64, 1, &[src])?;
        x.nrcol += 1;
    }
    let (_, typmod, coll) = pg_expr_type_mod_coll(n)?;
    jpg_in(
        501,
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
}

pub fn cb_mutate_pair_var(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut PairCtx` from `pair_expr`.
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
            let res = jpg(17, n, u64_pm(c), 0);
            c.in_sub -= 1;
            res
        }
        4 => cb_mutate_pair_var(ctx, ov[1]),
        5 => {
            let is_ptr = u64_pm(&mut c.in_short);
            jpg_in(17, n, u64_pm(c), 3, &[c.root, is_ptr])
        }
        _ => jpg(17, n, u64_pm(c), 0),
    }
}

pub(crate) fn pair_expr(p: u64, e: u64) -> Result<u64, SiftError> {
    let root = jpg4(89, p, 0, 0, &[])?[0];
    let mut ctx = PairCtx {
        hdr: ExprCbHeader { kind: 1 },
        p,
        root,
        in_sub: 0,
        in_short: 0,
        ok: true,
    };
    let start = if jpg(138, p, 0, 6)? != 0 {
        jpg(138, p, e, 7)?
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            180 => {
                if c == -1 {
                    out[0] = pair_make_var(a, b, in_u64[0])?;
                } else {
                    let src = cb_mutate_unnulled(b)?;
                    out[0] = src;
                    out[1] = jpg(138, a, src, 5)?
                        | (jpg4(125, 0, 0, src, &[])?[3] << 1)
                        | (jpg(121, src, 0, 0)? << 2);
                }
            }
            181 => {
                if c == 0 {
                    out[0] = jpg(123, a, b, 2)?;
                } else if c == 1 {
                    out[0] = jpg4(125, 0, 0, b, &[])?[3];
                } else {
                    let nt = jpg4(35, 0, b, 0, &[])?;
                    if nt[3] == 0 {
                        let present = jpg(507, a, nt[2], 10)?;
                        if present != 0 {
                            out[0] = jpg(501, b, present, 8)?;
                        }
                    }
                }
            }
            182 => out[0] = jpg(121, a, 0, if b == 1 { 1 } else { 2 })?,
            183 => return jpg4(38, b, a, 0, &[]),
            184 => {
                let phl = jpg4(54, a, 0, 0, &[])?[1];
                let mut ems = 0u64;
                if phl != 0 {
                    let ecs = jpg4(53, a, 0, 0, &[])?[3];
                    let nec = list_len(ecs)?;
                    for i in 0..nec {
                        let ec = list_nth(ecs, i)?;
                        let eci = jpg4(50, ec, 0, 0, &[])?;
                        if eci[3] != 0 {
                            let nm = list_len(eci[1])?;
                            for j in 0..nm {
                                let em = list_nth(eci[1], j)?;
                                ems = list_append(ems, jpg4(51, em, 0, 0, &[])?[0])?;
                            }
                        }
                    }
                }
                out[0] = u64::from(phl != 0);
                out[1] = ems;
            }
            185 => {
                if c == 0 {
                    out[0] = jpg(134, a, b, 0)?;
                } else {
                    let x_ptr = jpg4(89, a, 0, 0, &[])?[3];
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
                    let cx = jpg(502, u64_p(sx.cx), 0, 4)?;
                    let args = jpg4(36, cx, 0, 0, &[])?[0];
                    let nargs = list_len(args)?;
                    let mut ok = true;
                    for i in 0..nargs {
                        let w = list_nth(args, i)?;
                        let wres = jpg4(37, w, 0, 0, &[])?[1];
                        let flag = jpg_in(137, a, u64_p(sx.sp), 5, &[wres])? as i64 as i32;
                        if flag < 0 {
                            ok = false;
                            break;
                        }
                        let fv = jpg_in(
                            501,
                            u64::from(INDEX_VAR),
                            i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                            2,
                            &[u64::from(OID_BOOL), (-1i32) as u32 as u64, 0, 0],
                        )?;
                        jpg(110, w, fv, 0)?;
                    }
                    let mut e = 0u64;
                    if ok {
                        let els = jpg(135, b, 0, 6)?;
                        let flag = jpg_in(137, a, u64_p(sx.sp), 5, &[els])? as i64 as i32;
                        if flag < 0 {
                            ok = false;
                        } else {
                            let fv = jpg_in(
                                501,
                                u64::from(INDEX_VAR),
                                i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                                2,
                                &[u64::from(OID_BOOL), (-1i32) as u32 as u64, 0, 0],
                            )?;
                            let cx2 = jpg(502, cx, fv, 4)?;
                            e = pair_expr(a, cx2)?;
                            ok = e != 0;
                        }
                    }
                    if ok {
                        let x_ptr = jpg4(89, a, 0, 0, &[])?[3];
                        let x = &mut *p_u64::<CSiftAggExt>(x_ptr);
                        x.resid = p_u64(list_append(u64_pm(x.resid), e)?);
                    }
                    out[0] = u64::from(ok);
                }
            }
            187 => {
                out[0] = u64::from(
                    a != 0
                        && (jpg4(504, a, 0, 3, &[])?[0] & 0xff) == 13
                        && (jpg4(153, a, 0, 0, &[])?[0] & 8) != 0,
                );
            }
            188 => {
                if b == 0 {
                    out[0] = jpg(25, a, 0, 5)?;
                } else {
                    let p = jpg4(504, a, 0, 3, &[])?;
                    out[0] = if p[3] != 0 {
                        jpg4(73, p[3], 0, 0, &[])?[1]
                    } else {
                        0
                    };
                    out[1] = jpg4(68, a, 0, 0, &[])?[0];
                }
            }
            189 => {
                if c == 0 {
                    let parse = jpg4(52, a, 0, 0, &[])?[0];
                    let tf = f64::from_bits(jpg4(54, a, 0, 0, &[])?[0]);
                    let q0 = jpg4(42, parse, 0, 0, &[])?;
                    let q2 = jpg4(44, parse, 0, 0, &[])?;
                    let sr = jpg(122, parse, 0, 0)? != 0;
                    let hr = q2[0] != 0 && jpg(120, a, q2[0], 1)? != 0;
                    let tr = jpg(120, a, q0[2], 1)? != 0;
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
                    out[0] = jpg(122, jpg4(52, a, 0, 0, &[])?[0], 0, 0)?;
                    out[1] = jpg(97, b, 0, 2)?;
                } else if c == 16 {
                    let parse = jpg4(52, a, 0, 0, &[])?[0];
                    let q0 = jpg4(42, parse, 0, 0, &[])?;
                    let q1 = jpg4(43, parse, 0, 0, &[])?;
                    let ap = jpg4(97, b, 0, 0, &[])?;
                    out[0] =
                        u64::from(jpg(122, parse, 0, 1)? != 0 || jpg(122, q1[1], q0[2], 2)? != 0);
                    out[1] = ap[0];
                    out[2] = ap[1];
                } else if c == 17 {
                    let parse = jpg4(52, a, 0, 0, &[])?[0];
                    let up = jpg4(504, b, 0, 7, &[])?;
                    out[0] = jpg(122, parse, 0, 0)?;
                    out[1] = up[0];
                    out[2] = up[1];
                } else if c == 18 {
                    out[1] = jpg4(68, b, 0, 0, &[])?[0];
                } else if c == 100 {
                    let parent = jpg4(504, b, 0, 3, &[])?[2];
                    out[0] = if parent != 0 {
                        jpg4(61, parent, 0, 0, &[])?[0]
                    } else {
                        0
                    };
                    out[1] = if parent != 0 {
                        jpg4(58, parent, 0, 0, &[])?[2]
                    } else {
                        0
                    };
                    out[2] = jpg4(68, b, 0, 0, &[])?[0];
                    out[3] = jpg4(504, b, 0, 4, &[])?[0];
                } else if c == 101 {
                    let lp = jpg4(97, b, 0, 1, &[])?;
                    out[0] = u64::from(jpg(120, a, lp[0], 1)? != 0 || jpg(120, a, lp[1], 1)? != 0);
                    out[1] = lp[2];
                } else if c == 102 {
                    let cp = jpg4(153, b, 0, 0, &[])?[0];
                    out[0] = u64::from((cp & 17) != 0);
                }
            }
            190 => {
                let r0 = jpg4(58, b, 0, 0, &[])?;
                let ixlist = jpg4(61, b, 0, 0, &[])?[2];
                let mut e = in_u64[0];
                if ixlist != 0 && (r0[0] & 0xff) == 2 {
                    let top = jpg4(62, b, 0, 0, &[])?[1];
                    e = jpg_in(22, a, e, 1, &[b, top])?;
                }
                let mut key = false;
                let nix = list_len(ixlist)?;
                for i in 0..nix {
                    if key {
                        break;
                    }
                    let ix = list_nth(ixlist, i)?;
                    let nkeys = jpg4(63, ix, 0, 0, &[])?[2] & 0xffff;
                    for k in 0..nkeys {
                        if jpg_in(22, ix, e, 0, &[k])? != 0 {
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
    let hmem = jpg4(128, 0, 0, 0, &[])?[0];
    let dis_hj = !gucs.enable_hashjoin && (gucs.enable_mergejoin || gucs.enable_nestloop);
    let op1 = jpg4(67, op, 0, 0, &[])?;
    let op2 = jpg4(68, op, 0, 0, &[])?;
    let ip1 = jpg4(67, ip, 0, 0, &[])?;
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
    let jr_par = ((jpg4(58, joinrel, 0, 0, &[])?[0] >> 19) & 1) != 0;
    let op_ps = ((jpg4(504, op, 0, 3, &[])?[0] >> 11) & 1) != 0;
    let ip_ps = ((jpg4(504, ip, 0, 3, &[])?[0] >> 11) & 1) != 0;
    let psafe = jr_par && op_ps && ip_ps;
    let bbu = build_bytes as u64;
    let hdr = list_make_ints(&[
        jtype as i32,
        (bbu as u32) as i32,
        ((bbu >> 32) as u32) as i32,
    ])?;
    let jt_node = jpg(14, jointype as i64 as u64, 0, 2)?;
    let priv_list = list_make_ptrs(&[hdr, okeys, ikeys, resid, post, jt_node, restrictlist])?;
    let cpaths = list_make_ptrs(&[op, ip])?;
    let flags = u64::from(parallel_aware) | (u64::from(psafe) << 1);
    jpg_in(
        505,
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
                    && jpg4(124, c as u64, 0, 1, &[])?[3] != 0,
            );
        }
        261 => {
            let jr_relids = jpg4(58, b, 0, 0, &[])?[1];
            let r0 = jpg4(48, a, jr_relids, 0, &[])?;
            let r1 = jpg4(49, a, 1, 0, &[])?;
            out[0] = r0[0];
            out[1] = ((r0[1] >> 5) & 1) | (r1[3] << 32);
            out[2] = r1[1];
            out[3] = r1[2];
        }
        262 => out[0] = jpg(12, a, 0, 1)?,
        263 => {
            let cp = jpg4(153, a, 0, 0, &[])?[0];
            out[0] = if b == 0 { cp & 1 } else { (cp >> 5) & 1 };
        }
        264 => {
            if c == 0 {
                let ex = jpg4(77, in_u64[0], 0, 0, &[])?;
                let jr_pl = jpg4(60, a, 0, 0, &[])?[0];
                let ir_pl = jpg4(60, b, 0, 0, &[])?[0];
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
                jpg_in(505, a, b, 7, &args)?;
            }
        }
        265 => {
            jpg(154, 2, 0, 0)?; // SIFT_PLAN_COUNT(joins)
            let or = in_u64[0];
            let ir = in_u64[1];
            let ex = jpg4(77, in_u64[2], 0, 0, &[])?;
            let op_p = jpg4(60, or, 0, 0, &[])?[2];
            let ip_p = jpg4(60, ir, 0, 0, &[])?[2];
            let gucs = pg_cost_gucs()?;
            let r0 = jpg4(52, a, 0, 0, &[])?;
            let q0 = jpg4(42, r0[0], 0, 0, &[])?;
            let or0 = jpg4(58, or, 0, 0, &[])?;
            let ir0 = jpg4(58, ir, 0, 0, &[])?;
            let jr_relids = jpg4(58, b, 0, 0, &[])?[1];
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
                || jpg4(504, op_p, 0, 3, &[])?[3] != 0
                || jpg4(504, ip_p, 0, 3, &[])?[3] != 0
                || jpg(121, a, 0, 4)? != 0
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
            let ip1 = jpg4(67, ip_p, 0, 0, &[])?;
            let ip2 = jpg4(68, ip_p, 0, 0, &[])?;
            let shape = SiftJoinShape {
                join_type: c,
                hash_mem_bytes: jpg4(128, 0, 0, 0, &[])?[0],
                build_rows: f64::from_bits(ip1[0]),
                build_width: f64::from(ip2[2] as i32),
                nequi: in_u64[3] as i32,
                nother: in_u64[4] as i32,
                nunhashable: 0,
            };
            let mut jtype = 0i32;
            // SAFETY: `shape` and `jtype` are valid stack locals.
            let sv = unsafe { sift_shape_join(&shape, &mut jtype) };
            let jr0 = jpg4(58, b, 0, 0, &[])?;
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
            let jr_rows = f64::from_bits(jpg4(59, b, 0, 0, &[])?[0]);
            let rows = if is_par {
                let op_par = jpg4(504, op_p, 0, 3, &[])?[2];
                let base_op = jpg4(60, op_par, 0, 0, &[])?[2];
                let base_rows = f64::from_bits(jpg4(67, base_op, 0, 0, &[])?[0]);
                let op_rows = f64::from_bits(jpg4(67, op_p, 0, 0, &[])?[0]);
                jr_rows / (base_rows / op_rows.max(1.0)).max(1.0)
            } else {
                jr_rows
            };
            let dup = |p: u64| -> Result<u64, SiftError> {
                if is_par { pg_copy_object(p) } else { Ok(p) }
            };
            let jt_raw = c & 0xff;
            // `jointype` passed to make_join_path is `JoinType` code stored in custom_private.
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
            jpg(105, b, cp, if is_par { 4 } else { 3 })?;
        }
        268 => {
            let or_par = jpg4(60, a, 0, 0, &[])?[1];
            if or_par != 0 {
                let pop = list_nth(or_par, 0)?;
                let ip = in_u64[1];
                let ip_ps = ((jpg4(504, ip, 0, 3, &[])?[0] >> 11) & 1) != 0;
                let pip = if ip_ps {
                    ip
                } else {
                    jpg(25, jpg4(60, b, 0, 0, &[])?[0], 0, 3)?
                };
                if pop != 0 && pip != 0 {
                    let pop0 = jpg4(504, pop, 0, 3, &[])?;
                    let pip0 = jpg4(504, pip, 0, 3, &[])?;
                    if ((pip0[0] >> 12) & 1) == 0 && pop0[3] == 0 && pip0[3] == 0 {
                        out[0] = pop;
                        out[1] = pip;
                        out[2] = jpg4(67, pop, 0, 0, &[])?[3] & 0xffff_ffff;
                    }
                }
            }
        }
        269 => {
            out[0] = if b == 0 {
                jpg4(68, a, 0, 0, &[])?[1]
            } else {
                jpg4(58, a, 0, 0, &[])?[3]
            };
        }
        _ => {}
    }
    Ok(out)
}
