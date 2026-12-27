use crate::shm::agg_join::ext::pairs;
use crate::shm::agg_join::{call_join, exports};
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{
    sift_agg_late_col, sift_agg_late_key,
};
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_plan::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::{
    ExprCbHeader, SVD_ARITH, SVD_NUM_EXPR, bms_from_u32s, bms_is_member, list_append, list_concat,
    list_copy, list_len, list_member_ptr, list_nth, p_u64, pc_u64, pg_cfi, pg_copy_object,
    pg_cost_gucs, pg_expr_type_mod_coll, pg_node_tag, pg_pull_var_clause, pg_var_info, u64_p,
    u64_pm,
};
use sift_planner::join::empty_reads::{
    EmptyPathStep, classify_probe_key_first_join, decode_empty_step, eval_empty_reads_all,
    lateral_arm_precheck,
};
use sift_planner::join::shape_plan::RelSet;
#[repr(C)]
struct RescanWalk {
    hdr: ExprCbHeader,
    root: u64,
    depth: i32,
}
#[repr(C)]
struct CoveredArmCtx {
    hdr: ExprCbHeader,
    root: u64,
    rcx: u64,
}
#[repr(C)]
struct ValuesSubstCtx {
    hdr: ExprCbHeader,
    rti: u32,
    row: u64,
    ok: bool,
}
pub fn cb_walk_subplan_may_vary(ctx: *mut c_void, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    pg_cfi(false)?;
    let tag = pg_node_tag(n)?;
    if matches!(tag, 36..=38) {
        return Ok(false);
    }
    let w = unsafe { &mut *ctx.cast::<RescanWalk>() };
    if tag == 3 {
        let pkind = (join_host::structs::parameter(n, 0)?[0] & 0xffff_ffff) as u32;
        if pkind == 1
            && (w.depth == 0 || join_host::ext::tail::dimension_quals(w.root, n, 8, &[])?[0] == 0)
        {
            return Ok(true);
        }
    }
    if tag == 8 {
        pg_cfi(true)?;
        let plan_id = join_host::expression_args(n, 5)?[0] as usize;
        let glob = join_host::structs::planner_costs(w.root)?[3];
        if glob == 0 || plan_id < 1 {
            return Ok(true);
        }
        let subroots = join_host::complex::tail::range_table(w.root, 0, 2, &[])?[0];
        if plan_id > list_len(subroots)? {
            return Ok(true);
        }
        let sub = list_nth(subroots, plan_id - 1)?;
        if sub == 0 {
            return Ok(true);
        }
        let sr0 = join_host::structs::planner(sub)?;
        let sr4 = join_host::structs::planner_params(sub)?;
        let parse = sr0[0];
        if parse == 0 {
            return Ok(true);
        }
        let q0 = join_host::structs::query_flags(parse)?;
        if (q0[0] & 0xff) != 1
            || ((q0[0] >> 12) & 1) != 0
            || ((q0[0] >> 14) & 1) != 0
            || sr4[1] != 0
            || join_host::expression_flags(parse, 2)?[0] != 0
            || join_host::ext::query_errors(sub, 0, 4, &[])?[0] != 0
        {
            return Ok(true);
        }
        let prev = w.root;
        w.root = sub;
        w.depth += 1;
        let r = cb_walk_subplan_may_vary(ctx, parse)? || cb_walk_subplan_may_vary(ctx, sr4[2])?;
        w.depth -= 1;
        w.root = prev;
        return Ok(r || join_host::mutate(n, u64_pm(w), 1, &[])?[0] != 0);
    }
    if tag == 33 {
        Ok(join_host::mutate(n, u64_pm(w), 2, &[])?[0] != 0)
    } else {
        Ok(join_host::mutate(n, u64_pm(w), 1, &[])?[0] != 0)
    }
}
pub fn cb_mutate_strip_covered(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let c = unsafe { &*ctx.cast::<CoveredArmCtx>() };
    if pg_node_tag(n)? == 16 && call_join(133, &[c.root, n, c.rcx])? != 0 {
        let cx = join_host::structs::case_expr(n)?;
        let casetype = cx[3] as u32;
        let casecollid = (cx[3] >> 32) as u32;
        let (_, typmod, _) = pg_expr_type_mod_coll(n)?;
        return join_host::complex::ast(
            1,
            u64::from(casetype),
            6,
            &[typmod as u32 as u64, u64::from(casecollid)],
        )
        .map(|out| out[0]);
    }
    join_host::mutate(n, ctx as usize as u64, 0, &[]).map(|out| out[0])
}
fn values_cell_const(row: u64, att: i32) -> Result<u64, SiftError> {
    if att < 1 || (att as usize) > list_len(row)? {
        return Ok(0);
    }
    let mut cell = list_nth(row, (att - 1) as usize)?;
    while pg_node_tag(cell)? == 6 {
        cell = join_host::expression_args(cell, 2)?[0];
    }
    Ok(if pg_node_tag(cell)? == 2 { cell } else { 0 })
}
pub fn cb_mutate_subst_values(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    let c = unsafe { &mut *ctx.cast::<ValuesSubstCtx>() };
    if n == 0 || !c.ok {
        return Ok(0);
    }
    if pg_node_tag(n)? == 1 {
        let (varno, varattno, _, varlevelsup, _, _, _) = pg_var_info(n)?;
        if varlevelsup != 0 || varno != c.rti {
            c.ok = false;
            return Ok(0);
        }
        let cell = values_cell_const(c.row, i32::from(varattno))?;
        if cell == 0 {
            c.ok = false;
            return Ok(0);
        }
        return pg_copy_object(cell);
    }
    join_host::mutate(n, u64_pm(c), 0, &[]).map(|out| out[0])
}
pub(crate) fn handle_er_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        300 => {
            if c == 0 {
                let parse = join_host::structs::planner(a)?[0];
                let q2 = join_host::structs::query_limits(parse)?;
                out[0] = join_host::structs::relation_paths(b)?[0];
                out[1] = u64::from(q2[1] != 0);
                out[2] = join_host::structs::planner_costs(a)?[0];
            } else if c == 1 {
                out[0] = join_host::compare_paths(a, b, 1, &[])?[0];
            } else if c == 2 {
                out[0] = join_host::structs::tail::path_costs(a)?[0];
            } else if c == 3 {
                out[0] = join_host::compare_paths(a, b, 2, &[in_u64[0]])?[0];
            } else if c == 4 {
                if a != 0 && ((join_host::structs::relation(a)?[0] >> 19) & 1) != 0 {
                    out[0] = join_host::structs::relation_paths(a)?[1];
                }
            } else {
                let gucs = pg_cost_gucs()?;
                if ((join_host::structs::relation(a)?[0] >> 19) & 1) != 0
                    && gucs.max_parallel_workers_per_gather > 0
                {
                    out[0] = join_host::structs::relation_paths(a)?[1];
                }
            }
        }
        301 => {
            let r0 = join_host::structs::planner(a)?;
            if r0[1] == 0 {
                return Ok(out);
            }
            let mut cur = a;
            while cur != 0 {
                let cr0 = join_host::structs::planner(cur)?;
                let parse = cr0[0];
                if parse == 0 {
                    out[0] = 1;
                    break;
                }
                let q0 = join_host::structs::query_flags(parse)?;
                if (q0[0] & 0xff) != 1 || ((q0[0] >> 12) & 1) != 0 || ((q0[0] >> 14) & 1) != 0 {
                    out[0] = 1;
                    break;
                }
                cur = cr0[1];
            }
            if out[0] == 0 {
                let r4 = join_host::structs::planner_params(a)?;
                let mut w = RescanWalk {
                    hdr: ExprCbHeader { kind: 1 },
                    root: a,
                    depth: 0,
                };
                let wp = (&raw mut w).cast::<c_void>();
                out[0] = u64::from(
                    r4[1] != 0
                        || join_host::ext::query_errors(a, 0, 4, &[])?[0] != 0
                        || join_host::expression_flags(r0[0], 2)?[0] != 0
                        || cb_walk_subplan_may_vary(wp, r0[0])?
                        || cb_walk_subplan_may_vary(wp, r4[2])?,
                );
            }
        }
        302 => {
            if c == 0 {
                let (varno, varattno, _, varlevelsup, _, _, has_nulling) = pg_var_info(b)?;
                if varlevelsup == 0 && varattno > 0 && !has_nulling {
                    let rte0 = join_host::complex::tail::range_table(a, u64::from(varno), 0, &[0])?;
                    let rtekind = (rte0[0] & 0xff) as u32;
                    let inh = ((rte0[0] >> 8) & 1) != 0;
                    let relkind = ((rte0[0] >> 16) & 0xff) as u8;
                    let plain = rtekind == 0 && !inh && (relkind == b'r' || relkind == b'm');
                    if plain {
                        let nn = join_host::ext::attribute_nulls(rte0[1], varattno as u64)?;
                        out[0] = u64::from(nn[0] != 0 && nn[1] != 0);
                    }
                }
            } else if c == 1 {
                out[0] = call_join(122, &[a, b, in_u64[0]])?;
            } else {
                out[0] = call_join(124, &[a, b, in_u64[0]])?;
            }
        }
        303 => {
            let s = b;
            let o = in_u64[0];
            let jk = (c & 0xff) as u32;
            let fact = (c >> 8) as u32;
            let (mut of, mut m_so, mut m_is, mut m_cl, mut m_only) =
                (true, false, false, false, false);
            let mut cl = 0u64;
            if jk == 1 {
                let hp = join_host::structs::tail::hash_path(a)?;
                of = hp[1] != 0;
                cl = hp[0];
            } else if jk == 2 {
                let mp = join_host::structs::tail::merge_path(a)?;
                m_so = mp[1] != 0;
                m_is = mp[2] != 0;
                m_cl = mp[0] != 0;
                m_only = true;
                cl = mp[0];
                let jri = join_host::structs::tail::join_path(a)?[1];
                let jp_parent = join_host::complex::tail::range_table(a, 0, 3, &[])?[2];
                let jp_relids = join_host::structs::relation(jp_parent)?[1];
                let nri = list_len(jri)?;
                for i in 0..nri {
                    let ri = list_nth(jri, i)?;
                    let pd = ((join_host::structs::restriction(ri, jp_relids)?[1] >> 5) & 1) != 0;
                    if !pd && !list_member_ptr(cl, ri)? {
                        m_only = false;
                    }
                }
            }
            let o_ppi = join_host::complex::tail::range_table(o, 0, 3, &[])?[3];
            let o_ppi_raises = o_ppi != 0
                && join_host::ext::node_errors(
                    join_host::structs::tail::path_params(o_ppi)?[1],
                    0,
                    3,
                )?[0]
                    != 0;
            let s0 = join_host::complex::tail::range_table(s, 0, 3, &[])?;
            let s_rel0 = if s0[2] != 0 {
                join_host::structs::relation(s0[2])?[0]
            } else {
                0
            };
            let s_seq = (s0[0] & 0xff) == 1
                && ((s0[0] >> 16) & 1) != 0
                && ((s0[0] >> 12) & 1) == 0
                && (s_rel0 & 0xff) == 0
                && ((s_rel0 >> 32) as u32) == fact;
            out[0] = u64::from(of)
                | (u64::from(m_so) << 1)
                | (u64::from(m_is) << 2)
                | (u64::from(m_cl) << 3)
                | (u64::from(m_only) << 4)
                | (u64::from(o_ppi_raises) << 5)
                | (u64::from(s_seq) << 6);
            out[1] = cl;
        }
        304 => {
            let nsteps = in_i32[0] as usize;
            let nreg = in_i32[1] as usize;
            let npar = in_i32[2] as usize;
            let rlen = in_i32[3] as usize;
            let sw = &in_i32[4..4 + nsteps * 3];
            let ps_off = 4 + nsteps * 3;
            let ps = &in_i32[ps_off..ps_off + (nreg + npar) * 2];
            let rp_off = ps_off + (nreg + npar) * 2;
            let rp: Vec<u32> = in_i32[rp_off..rp_off + rlen]
                .iter()
                .map(|&x| x as u32)
                .collect();
            let converted: Vec<EmptyPathStep> = sw
                .chunks_exact(3)
                .map(|w| {
                    let lo = (w[1] as u32 as usize).min(rp.len());
                    let hi = lo.saturating_add(w[2] as u32 as usize).min(rp.len());
                    decode_empty_step(w[0] as u32, RelSet::from_slice(&rp[lo..hi]))
                })
                .collect();
            let mut reg_slices: Vec<&[EmptyPathStep]> = Vec::with_capacity(nreg);
            let mut par_slices: Vec<&[EmptyPathStep]> = Vec::with_capacity(npar);
            for (i, sp) in ps.chunks_exact(2).enumerate() {
                let lo = (sp[0] as u32 as usize).min(converted.len());
                let hi = lo
                    .saturating_add(sp[1] as u32 as usize)
                    .min(converted.len());
                let sl = &converted[lo..hi];
                if i < nreg {
                    reg_slices.push(sl);
                } else {
                    par_slices.push(sl);
                }
            }
            let st = eval_empty_reads_all(
                &reg_slices,
                &par_slices,
                (c & 1) != 0,
                (c & 2) != 0,
                (c & 4) != 0,
                false,
            );
            out[0] = u64::from(st.reads);
            if !st.none_rels.as_slice().is_empty() {
                out[1] = bms_from_u32s(st.none_rels.as_slice())?;
            }
            if !st.merge_preserved.as_slice().is_empty() {
                out[2] = bms_from_u32s(st.merge_preserved.as_slice())?;
            }
        }
        306 => {
            if c == 0 {
                let jk = in_u64[0] as u8;
                let (cl, hof, mso, mhi) = if jk == 1 {
                    let hp = join_host::structs::tail::hash_path(b)?;
                    (hp[0], hp[1] != 0, false, false)
                } else if jk == 2 {
                    let mp = join_host::structs::tail::merge_path(b)?;
                    (mp[0], false, mp[1] != 0, mp[2] != 0)
                } else {
                    (0, false, false, false)
                };
                let cn = if cl != 0 {
                    join_host::structs::restriction(list_nth(cl, 0)?, 0)?[0]
                } else {
                    0
                };
                let cn_raises = cn != 0
                    && pg_node_tag(cn)? == 4
                    && join_host::ext::planned_errors(a, cn, 1, &[])?[0] != 0;
                let fl = (in_u64[1] as u32)
                    | (u32::from(jk == 1 && hof) << 5)
                    | (u32::from(jk == 2 && mso) << 6)
                    | (u32::from(jk == 2 && mhi) << 7)
                    | (u32::from(cn_raises) << 8);
                let bit = |k: u32| (fl & (1u32 << k)) != 0;
                out[0] = classify_probe_key_first_join(
                    jk,
                    bit(0),
                    bit(1),
                    bit(2),
                    bit(3),
                    bit(4),
                    bit(5),
                    bit(6),
                    bit(7),
                    bit(8),
                    bit(9),
                    bit(10),
                    bit(11),
                    bit(12),
                    bit(13),
                ) as i64 as u64;
            } else if c == 1 {
                let pexprs = join_host::structs::tail::memo_path(b)?[0];
                out[0] = u64::from(
                    pexprs != 0
                        && join_host::ext::planned_errors(a, list_nth(pexprs, 0)?, 1, &[])?[0] != 0,
                );
            } else if c == 2 {
                let ic_ri = join_host::complex::tail::range_table(b, 0, 5, &[])?[2];
                if ic_ri != 0 {
                    let ri0 = join_host::structs::restriction(ic_ri, 0)?;
                    out[0] = u64::from(
                        pg_node_tag(ri0[0])? == 4
                            && bms_is_member(ri0[2], in_u64[0] as u32)?
                            && join_host::ext::planned_errors(a, ri0[0], 0, &[])?[0] != 0,
                    );
                }
            } else {
                let jri = join_host::structs::tail::join_path(b)?[1];
                let in_p = in_u64[0];
                let in0 = join_host::complex::tail::range_table(in_p, 0, 3, &[])?;
                let in_scan = ((in0[0] >> 8) & 1) != 0
                    || ((in0[0] & 0xff) == 25
                        && ((join_host::complex::tail::range_table(
                            join_host::structs::tail::aggregate_path(in_p, 3)?[0],
                            0,
                            3,
                            &[],
                        )?[0]
                            >> 8)
                            & 1)
                            != 0);
                if list_len(jri)? == 1 && in_scan {
                    let cl = join_host::structs::restriction(list_nth(jri, 0)?, 0)?[0];
                    out[0] = u64::from(
                        pg_node_tag(cl)? == 4
                            && join_host::ext::planned_errors(a, cl, 1, &[])?[0] != 0,
                    );
                }
            }
        }
        307 => {
            if c == 0 {
                out[0] = if pg_node_tag(a)? == 5 {
                    join_host::structs::function(a)?[2]
                } else {
                    join_host::expression_args(a, 0)?[0]
                };
            } else if c == 1 {
                out[0] = if pg_node_tag(a)? == 6 {
                    join_host::expression_args(a, 2)?[0]
                } else {
                    join_host::expression_args(a, 3)?[0]
                };
            } else if c == 2 {
                out[0] = if pg_node_tag(a)? == 29 {
                    join_host::expression_args(a, 4)?[0]
                } else {
                    0
                };
            } else if c == 3 {
                let cx = join_host::structs::case_expr(b)?;
                let rcx = join_host::structs::case_expr(in_u64[0])?;
                out[0] = join_host::ext::dimension_paths(a, b, 4, &[])?[0];
                out[1] = cx[0];
                out[2] = rcx[0];
                out[3] = cx[2];
            } else if c == 4 {
                let cw = join_host::structs::case_when(a, 0)?;
                let rw = join_host::structs::case_when(b, 0)?;
                out[0] = cw[0];
                out[1] = rw[0];
                out[2] = cw[1];
                out[3] = rw[1];
            } else if c == 5 {
                out[0] = join_host::structs::case_expr(a)?[2];
            } else if c == 6 {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let p1 = join_host::structs::tail::element_plan(a)?;
                let p3 = join_host::structs::tail::aggregate_flags(a)?;
                if join_host::ext::dimension_paths(p0[0], b, 4, &[])?[0] == 0 {
                    return Ok(out);
                }
                let rcx_args = join_host::structs::case_expr(b)?[0];
                let w0_res = join_host::structs::case_when(list_nth(rcx_args, 0)?, 0)?[1];
                let sp = unsafe { &*pc_u64::<CSiftAggSpec>(p1[0]) };
                let parse = join_host::structs::planner(p0[0])?[0];
                let having = join_host::structs::query_limits(parse)?[0];
                let fail = (join_host::ext::planned_errors(p0[0], w0_res, 1, &[])?[0] as u32)
                    | ((join_host::ext::aggregate_errors(u64_pm(sp.gen_written), 0, 0)?[0] as u32)
                        << 1)
                    | ((join_host::ext::aggregate_errors(u64_pm(sp.genref), 0, 0)?[0] as u32) << 2)
                    | (((p3[0] as u32 >> 1) & 1) << 3)
                    | ((join_host::ext::planned_errors(p0[0], u64_pm(sp.filter), 1, &[])?[0]
                        as u32)
                        << 4)
                    | ((join_host::ext::planned_errors(p0[0], having, 1, &[])?[0] as u32) << 5);
                let nd = (sp.nderive as usize).min(sp.derive.len());
                let dk: Vec<u32> = (0..nd).map(|k| sp.derive[k].kind).collect();
                out[0] = u64::from(lateral_arm_precheck(fail, &dk, SVD_ARITH, SVD_NUM_EXPR));
            } else {
                let parse = join_host::structs::planner(a)?[0];
                let tlist = join_host::structs::query_flags(parse)?[2];
                let mut acx = CoveredArmCtx {
                    hdr: ExprCbHeader { kind: 4 },
                    root: a,
                    rcx: b,
                };
                let stripped = cb_mutate_strip_covered((&raw mut acx).cast::<c_void>(), tlist)?;
                out[0] = join_host::ext::planned_errors(a, stripped, 1, &[])?[0];
            }
        }
        _ => {}
    }
    Ok(out)
}
pub(crate) fn handle_seed_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            200 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                let extra = in_u64[0];
                let allow_tests = c != 0;
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let x_ptr: u64;
                if !sh.series.is_null() {
                    if join_host::ext::unnest(
                        a,
                        u64_pm(sh.elem),
                        5,
                        &[u64_p(sh.series), u64::from(sh.elem_left)],
                    )?[0]
                        == 0
                    {
                        return Ok(out);
                    }
                    x_ptr = join_host::structs::tail::aggregate_plan(a)?[3];
                } else if !sh.elem.is_null() {
                    if join_host::ext::unnest(
                        a,
                        u64_pm(sh.elem),
                        6,
                        &[u64_p(&sh.rte), u64::from(sh.elem_left)],
                    )?[0]
                        == 0
                    {
                        return Ok(out);
                    }
                    join_host::structs::tail::pair_source(a, u64_pm(sh.test_dims), 2, &[])?[0];
                    if allow_tests {
                        join_host::ext::tail::pg_expression(
                            a,
                            u64_p(&sh.rte),
                            7,
                            &[p0[2], extra, u64_pm(sh.splits)],
                        )?[0];
                    }
                    x_ptr = join_host::structs::tail::aggregate_plan(a)?[3];
                    (*p_u64::<CSiftAggExt>(x_ptr)).elem.semi = sh.semi;
                } else if allow_tests && !sh.splits.is_null() {
                    if join_host::ext::unnest(a, extra, 7, &[u64_pm(sh.splits)])?[0] == 0 {
                        return Ok(out);
                    }
                    x_ptr = join_host::structs::tail::aggregate_plan(a)?[3];
                } else {
                    join_host::structs::tail::pair_source(a, u64_pm(sh.test_dims), 2, &[])?[0];
                    if allow_tests && sh.splits.is_null() {
                        join_host::ext::tail::pg_expression(a, extra, 8, &[])?[0];
                    }
                    let mut cur_x = join_host::structs::tail::aggregate_plan(a)?[3];
                    if cur_x == 0 {
                        if !sh.test_dims.is_null() {
                            return Ok(out);
                        }
                        cur_x = join_host::ext::plain_var(0, 0, 5)?[0];
                        join_host::structs::tail::pair_source(a, cur_x, 4, &[])?[0];
                    }
                    x_ptr = cur_x;
                }
                join_host::structs::tail::pair_source(a, x_ptr, 4, &[])?[0];
                let x = &mut *p_u64::<CSiftAggExt>(x_ptr);
                x.nmain = if sh.semi || !sh.test_dims.is_null() {
                    sh.nmain
                } else {
                    sh.nd
                };
                x.td_after = if sh.td_split { sh.td_after } else { x.nmain };
                x.td_empty_none = if sh.td_split { sh.td_empty_none } else { 0 };
                x.td_empty_any_row = if sh.td_split { sh.td_empty_any_row } else { 0 };
                out[0] = 1;
            }
            201 => {
                let d = c >> 8;
                let k = (c & 0xff) as usize;
                let v = in_u64[0];
                let (varno, _, _, _, _, _, _) = pg_var_info(v)?;
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let p1 = join_host::structs::tail::element_plan(a)?;
                let p2 = join_host::structs::tail::aggregate_ops(a)?;
                let relid = (join_host::structs::relation(p0[1])?[0] >> 32) as u32;
                let elem_relid = if p1[1] != 0 {
                    (join_host::structs::relation(p1[1])?[0] >> 32) as u32
                } else {
                    0
                };
                let mut col = CSiftAggCol::default();
                let mut ok = false;
                if varno == relid {
                    ok = join_host::ext::read_column(a, v, 0, &[0, u64_pm(&mut col)])?[0] != 0;
                } else if p1[1] != 0 && varno == elem_relid {
                    ok = join_host::ext::unnest_tests(a, v, 6, &[u64_pm(&mut col)])?[0] != 0;
                } else {
                    let sh_td = (&*pc_u64::<CSiftAggJoinShape>(b)).test_dims;
                    let mut hit_td = false;
                    if !sh_td.is_null() {
                        let ntd = list_len(p2[0])?;
                        for i in 0..ntd {
                            let td_ptr = list_nth(p2[0], i)?;
                            let td = &*pc_u64::<CSiftAggExistsTestDim>(td_ptr);
                            if d >= td.dim && d < td.dim + td.ndims && !td.elem_rel.is_null() {
                                let td_eid = (join_host::structs::relation(u64_pm(td.elem_rel))?[0]
                                    >> 32) as u32;
                                if varno == td_eid {
                                    ok = join_host::ext::unnest_tests(
                                        a,
                                        d as u64,
                                        7,
                                        &[v, u64_pm(&mut col)],
                                    )?[0]
                                        != 0;
                                    hit_td = true;
                                    break;
                                }
                            }
                        }
                    }
                    if !hit_td {
                        ok = join_host::ext::read_column(a, v, 2, &[u64_pm(&mut col)])?[0] != 0;
                    }
                }
                if ok {
                    let xd = &mut (&mut *p_u64::<CSiftAggExt>(p0[3])).dim[d as usize];
                    xd.fatt[k] = col.attno;
                    xd.ftype[k] = col.typid;
                    xd.fsrc[k] = col.src;
                    xd.fdim[k] = col.dim;
                    xd.fslot[k] = col.slot;
                }
                out[0] = u64::from(ok);
                out[1] = u64::from(col.src);
                out[2] = i64::from(col.dim) as u64;
                out[3] = u64::from(col.typid);
            }
            202 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                if c < 0 {
                    let idx = ((-c - 1) - 1) as usize;
                    let col = &(&*pc_u64::<CSiftAggExt>(p0[3])).rcol[idx];
                    out[0] = u64::from(col.src);
                    out[1] = i64::from(col.dim) as u64;
                    out[2] = u64::from(col.typid);
                } else if (c & (1 << 16)) == 0 {
                    let d = c >> 8;
                    let p1 = join_host::structs::tail::element_plan(a)?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    if !sh.test_dims.is_null() && d >= sh.nmain {
                        let mut n_er = p1[1];
                        let mut n_em = p1[2];
                        let mut n_es = p1[3] as i64 as i32;
                        if join_host::ext::unnest_tests(
                            a,
                            d as u64,
                            8,
                            &[u64_pm(&mut n_er), u64_pm(&mut n_em), u64_pm(&mut n_es)],
                        )?[0]
                            == 0
                        {
                            return Ok(out);
                        }
                        join_host::ext::tail::set_element(
                            a,
                            n_er,
                            0,
                            &[n_em, i64::from(n_es) as u64],
                        )?[0];
                    }
                    let e = pairs::pair_expr(a, in_u64[0])?;
                    join_host::ext::tail::set_element(a, p1[1], 0, &[p1[2], p1[3]])?[0];
                    if e != 0 {
                        out[0] = 1;
                        out[1] = pg_pull_var_clause(e)?;
                        out[2] = e;
                    }
                } else {
                    let d = ((c >> 8) & 0xff) as usize;
                    let k = (c & 0xff) as usize;
                    let e = in_u64[0];
                    let probe = in_u64[1];
                    let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                    x.kexpr = p_u64(list_append(u64_pm(x.kexpr), e)?);
                    let raises = if p0[0] != 0 {
                        let parse = join_host::structs::planner(p0[0])?[0];
                        let jt_q = join_host::structs::query_tree(parse)?[2];
                        let mut q = if jt_q != 0 {
                            list_copy(join_host::expression(jt_q, 0, 4)?[0])?
                        } else {
                            0
                        };
                        let fact = u64_pm((&*pc_u64::<CSiftAggJoinShape>(b)).fact);
                        let fbri = join_host::structs::relation(fact)?[2];
                        if fbri != 0 {
                            q = list_concat(q, join_host::expression(fbri, 0, 6)?[0])?;
                        }
                        let qexp = if q != 0 {
                            join_host::expression(q, 0, 5)?[0]
                        } else {
                            0
                        };
                        join_host::ext::planned_errors(p0[0], probe, 3, &[qexp])?[0] != 0
                    } else {
                        join_host::ext::node_errors(e, 0, 0)?[0] != 0
                    };
                    join_host::ext::tail::set_element(a, u64::from(raises), 1, &[0, 0])?[0];
                    x.dim[d].kx[k] = list_len(u64_pm(x.kexpr))? as i32;
                    x.dim[d].ftype[k] = in_u64[2] as u32;
                }
            }
            203 => {
                let r0 = join_host::complex::tail::range_table(a, b, 0, &[0])?;
                let r1 = join_host::complex::tail::range_table(a, b, 1, &[0])?;
                out[0] = r0[0] & 0xff;
                out[1] = r1[1];
                out[2] = list_len(r1[1])? as u64;
            }
            204 => {
                if c == 0 {
                    out[0] = join_host::complex::type_info(a, 0, 1, &[])?[2];
                } else {
                    let kexpr = in_u64[1];
                    let cv = if kexpr == 0 {
                        values_cell_const(b, in_u64[2] as i32)?
                    } else {
                        let mut sc = ValuesSubstCtx {
                            hdr: ExprCbHeader { kind: 5 },
                            rti: in_u64[0] as u32,
                            row: b,
                            ok: true,
                        };
                        let cp = pg_copy_object(kexpr)?;
                        let sub = cb_mutate_subst_values((&raw mut sc).cast::<c_void>(), cp)?;
                        let mut ev = if sc.ok {
                            join_host::expression(a, sub, 3)?[0]
                        } else {
                            0
                        };
                        while ev != 0 && pg_node_tag(ev)? == 6 {
                            ev = join_host::expression_args(ev, 2)?[0];
                        }
                        if ev != 0 && pg_node_tag(ev)? == 2 {
                            ev
                        } else {
                            0
                        }
                    };
                    if cv == 0 {
                        out[0] = 0;
                    } else {
                        let ci = join_host::structs::constant(cv)?;
                        if (ci[0] >> 32) != 0
                            || join_host::operator_family(ci[1], 0, 3, &[])?[0] != 0
                        {
                            out[0] = 1;
                        } else {
                            out[0] = 2;
                            out[1] = join_host::operator_family(ci[1], 0, 5, &[])?[0];
                        }
                    }
                }
            }
            205 => {
                out[0] =
                    join_host::complex::type_info(a, b, 6, &[in_u64[0], u64::from(c != 0)])?[0];
            }
            206 => {
                if c == 0 {
                    out[0] = join_host::ext::query_errors(b, 0, 7, &[])?[0];
                    out[1] = join_host::structs::operator_info(a, 0)?[0];
                } else if c < 0 {
                    out[0] = join_host::operator_family(a, b, 4, &[in_u64[0], in_u64[1]])?[0];
                } else {
                    let cv = values_cell_const(a, c)?;
                    if cv == 0 {
                        out[0] = 0;
                    } else {
                        let ci = join_host::structs::constant(cv)?;
                        if (ci[0] >> 32) != 0 {
                            out[0] = 1;
                        } else {
                            out[0] = 2;
                            out[1] = ci[1];
                        }
                    }
                }
            }
            207 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                if c >= 0 {
                    let xd = &mut x.dim[(c >> 8) as usize];
                    let k = (c & 0xff) as usize;
                    xd.ktype[k] = in_u64[0] as u32;
                    xd.kres[k] = in_u64[1] as i32;
                    xd.kcol[k] = in_u64[2] as i16;
                    xd.kvarno[k] = in_u64[3] as u32;
                } else {
                    let d = ((-c) - 1) as usize;
                    let xd = &mut x.dim[d];
                    xd.mode = in_u64[0] as u32;
                    xd.nkeys = in_u64[1] as i32;
                    xd.first_row = (in_u64[2] & 1) != 0;
                    xd.probed = (in_u64[2] & 2) != 0;
                    xd.at_most_one = (in_u64[2] & 4) != 0;
                    xd.sparse = (in_u64[2] & 8) != 0;
                    xd.null_safe = (in_u64[2] >> 16) as u32;
                    xd.span = f64::from_bits(in_u64[3]);
                    xd.plan_rows = f64::from_bits(join_host::structs::relation_size(b)?[0]);
                    let cur_dr = join_host::structs::tail::aggregate_flags(a)?[1];
                    join_host::structs::tail::pair_source(a, list_append(cur_dr, b)?, 3, &[])?[0];
                    x.ndims = (d + 1) as i32;
                }
            }
            208 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let p2 = join_host::structs::tail::aggregate_ops(a)?;
                join_host::ext::tail::set_element(
                    a,
                    0,
                    1,
                    &[u64::from((c & 1) != 0), u64::from((c & 2) != 0)],
                )?[0];
                let mask = call_join(136, &[p0[0], p0[2], b])? as u32;
                (*p_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact = mask;
                out[0] = u64::from(p2[0] == 0 || join_host::ext::unnest(a, b, 8, &[])?[0] != 0);
            }
            209 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    if p0[3] == 0 {
                        return Ok(out);
                    }
                    let p2 = join_host::structs::tail::aggregate_ops(a)?;
                    let p3 = join_host::structs::tail::aggregate_flags(a)?;
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let td_ok = p2[0] != 0 && join_host::ext::unnest_tests(a, 0, 4, &[])?[0] != 0;
                    out[0] = p0[3];
                    out[1] = u64::from(x.elem.semi)
                        | (u64::from(p2[0] != 0) << 1)
                        | (((p3[0] >> 2) & 1) << 2)
                        | (u64::from(x.elem.r#fn as u8) << 8)
                        | (u64::from(!x.elem_array.is_null()) << 16)
                        | (u64::from(td_ok) << 17)
                        | (u64::from(x.ndims as u8) << 24)
                        | (u64::from(x.nmain as u8) << 32)
                        | (u64::from(x.nrcol as u8) << 40);
                    out[2] = p0[2];
                    out[3] = p0[1];
                } else if c == 1 {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let p1 = join_host::structs::tail::element_plan(a)?;
                    let r0 = join_host::structs::relation(p0[1])?;
                    out[0] = r0[0] >> 32;
                    out[1] = r0[2];
                    out[2] = if p1[1] != 0 {
                        join_host::structs::relation(p1[1])?[1]
                    } else {
                        0
                    };
                    out[3] = u64_pm((&*pc_u64::<CSiftAggExt>(p0[3])).kexpr);
                } else if c == 2 {
                    out[0] =
                        exports::join_empty_reads_dims(a, b, in_u64[0] as u32, in_u64[1])?.0 as u64;
                } else if c == 3 {
                    out[0] =
                        exports::join_probe_empty_reads(a, b, in_u64[0] as u32, in_u64[1], true)?
                            as u64;
                } else {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                    if (in_u64[0] & 1) != 0 {
                        x.nmain = in_u64[1] as i32;
                        x.td_after = in_u64[1] as i32;
                    }
                    x.quals_first = (in_u64[0] & 2) != 0;
                    x.key_raises = (in_u64[0] & 4) != 0;
                    x.empty_reads = in_u64[2] as u32;
                    x.probe_empty = in_u64[3] as u32;
                    x.first_quals = if (in_u64[0] & 8) != 0 {
                        p_u64(exports::join_first_quals(p0[0], b)?)
                    } else {
                        core::ptr::null_mut()
                    };
                }
            }
            210 => {
                let x = &*pc_u64::<CSiftAggExt>(a);
                if b == 0 {
                    out[0] = x.dim[c as usize].nkeys as u64;
                } else if b == 1 {
                    let d = (c >> 8) as usize;
                    let k = c & 0xff;
                    out[0] = u64::from(sift_agg_late_key(x, &x.dim[d], k));
                } else {
                    let col = &x.rcol[c as usize];
                    let lc = sift_agg_late_col(x, col.src, col.slot);
                    out[0] = u64::from(col.jleaf as u32) | (u64::from(col.jmember as u32) << 32);
                    out[1] = u64::from(col.typid)
                        | (u64::from(col.jtype) << 32)
                        | (u64::from(col.jint) << 33)
                        | (u64::from(lc) << 34);
                }
            }
            211 => {
                let dim = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[c as usize];
                out[0] = u64::from(sift_pg_agg_plan::plan::join::plan::unique_on_keys(
                    a,
                    u64_p(dim),
                )?);
            }
            212 => out[0] = join_host::ext::budgets(c as u64)?[2],
            _ => {}
        }
        Ok(out)
    }
}
