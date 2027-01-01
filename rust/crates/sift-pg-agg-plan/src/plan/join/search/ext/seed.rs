use crate::plan::host::client;
use sift_pg_base::pg::borrow::PgRef;
mod expression_steps;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    ExprCbHeader, ExprMutate, ExprWalk, SVD_ARITH, SVD_NUM_EXPR, bms_from_u32s, bms_is_member, list_append,
    list_concat, list_copy, list_len, list_member_ptr, p_u64, pc_u64, pg_cfi, pg_copy_object, pg_cost_gucs,
    pg_expr_type_mod_coll, pg_node_tag, pg_pull_var_clause, pg_var_info, u64_p,
};
use crate::plan::join::search::ext::pairs;
use crate::plan::join::search::{HOST, exports};
use core::ffi::c_void;
use core::ptr;
use expression_steps::*;
use sift_col_api::agg_join::dim_guard;
use sift_col_api::agg_join::host::JoinHost;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{sift_agg_late_col, sift_agg_late_key};
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_planner::join::empty_reads::{
    ClassifyProbeKeyFirstJoinArgs, EmptyPathStep, classify_probe_key_first_join, decode_empty_step,
    eval_empty_reads_all, lateral_arm_precheck,
};
use sift_planner::join::shape_plan::RelSet;
#[repr(C)]
struct RescanWalk {
    hdr: ExprCbHeader,
    root: *mut u8,
    depth: i32,
}
#[repr(C)]
struct CoveredArmCtx {
    hdr: ExprCbHeader,
    root: *mut u8,
    rcx: *mut u8,
}
#[repr(C)]
struct ValuesSubstCtx {
    hdr: ExprCbHeader,
    rti: u32,
    row: *mut u8,
    ok: bool,
}
pub(crate) fn handle_er_ext(
    op: u32,
    a_raw: u64,
    b_raw: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let (a, b): (*mut u8, *mut u8) = (p_u64(a_raw), p_u64(b_raw));
    let mut out = [0u64; 4];
    match op {
        300 => {
            if c == 0 {
                let parse = join_host::structs::planner(a.cast())?[0];
                let q2 = join_host::structs::query_limits(parse)?;
                out[0] = join_host::structs::relation_paths(b.cast())?[0];
                out[1] = u64::from(q2[1] != 0);
                out[2] = join_host::structs::planner_costs(a.cast())?[0];
            } else if c == 1 {
                out[0] = join_host::compare_paths(a.cast(), b.cast(), 1, &[])?[0];
            } else if c == 2 {
                out[0] = join_host::structs::tail::path_costs(a.cast())?[0];
            } else if c == 3 {
                out[0] = join_host::compare_paths(a.cast(), b.cast(), 2, &[in_u64[0]])?[0];
            } else if c == 4 {
                if !a.is_null() && ((join_host::structs::relation(a.cast())?[0] >> 19) & 1) != 0 {
                    out[0] = join_host::structs::relation_paths(a.cast())?[1];
                }
            } else {
                let gucs = pg_cost_gucs()?;
                if ((join_host::structs::relation(a.cast())?[0] >> 19) & 1) != 0
                    && gucs.max_parallel_workers_per_gather > 0
                {
                    out[0] = join_host::structs::relation_paths(a.cast())?[1];
                }
            }
        }
        301 => {
            let r0 = join_host::structs::planner(a.cast())?;
            if r0[1] == 0 {
                return Ok(out);
            }
            let mut cur = a;
            while !cur.is_null() {
                let cr0 = join_host::structs::planner(cur.cast())?;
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
                cur = p_u64(cr0[1]);
            }
            if out[0] == 0 {
                let r4 = join_host::structs::planner_params(a.cast())?;
                let mut w = RescanWalk { hdr: ExprCbHeader::for_walk::<RescanWalk>(), root: a.cast(), depth: 0 };
                out[0] = u64::from(
                    r4[1] != 0
                        || crate::ile::safety::planned_query_has_outer_refs_impl(a.cast())?
                        || join_host::volatile(r0[0])? != 0
                        || w.step(r0[0])?
                        || w.step(r4[2])?,
                );
            }
        }
        302 => {
            if c == 0 {
                let (varno, varattno, _, varlevelsup, _, _, has_nulling) = pg_var_info(b.cast())?;
                if varlevelsup == 0 && varattno > 0 && !has_nulling {
                    let entry =
                        join_host::complex::tail::planner_entry(unsafe { PgRef::from_raw(a.cast()) }, u64::from(varno));
                    let rtekind = entry.map_or(0, |r| r.rtekind().0);
                    let inh = entry.is_some_and(|r| r.inh());
                    let relkind = entry.map_or(0, |r| r.relkind() as u8);
                    let plain = rtekind == 0 && !inh && (relkind == b'r' || relkind == b'm');
                    if plain {
                        let nn = join_host::ext::attribute_nulls(
                            entry.map_or(0, |r| u64::from(r.relid())),
                            varattno as u64,
                        )?;
                        out[0] = u64::from(nn[0] != 0 && nn[1] != 0);
                    }
                }
            } else if c == 1 {
                out[0] = u64::from({
                    let dr = (&HOST).bms_read(in_u64[0])?;
                    dim_guard::dim_expr_non_null(&HOST, u64_p(a), u64_p(b), &dr)?
                });
            } else {
                out[0] = u64::from(dim_guard::join_dim_provably_non_empty(&HOST, u64_p(a), u64_p(b), in_u64[0])?);
            }
        }
        303 => {
            let s = b;
            let o: *mut u8 = p_u64(in_u64[0]);
            let jk = (c & 0xff) as u32;
            let fact = (c >> 8) as u32;
            let (mut of, mut m_so, mut m_is, mut m_cl, mut m_only) = (true, false, false, false, false);
            let mut cl = 0u64;
            if jk == 1 {
                let hp = join_host::structs::tail::hash_path(a.cast())?;
                of = hp[1] != 0;
                cl = hp[0];
            } else if jk == 2 {
                let mp = join_host::structs::tail::merge_path(a.cast())?;
                m_so = mp[1] != 0;
                m_is = mp[2] != 0;
                m_cl = mp[0] != 0;
                m_only = true;
                cl = mp[0];
                let jri = p_u64::<u8>(join_host::structs::tail::join_path(a.cast())?[1]);
                let jp_parent = p_u64::<u8>(join_host::complex::tail::path_info(a.cast())?[2]);
                let jp_relids = join_host::structs::relation(jp_parent.cast())?[1];
                for ri in client::list_ptrs(jri.cast()) {
                    let pd = ((join_host::structs::restriction(ri.cast(), jp_relids)?[1] >> 5) & 1) != 0;
                    if !pd && !list_member_ptr(p_u64::<sift_abi::PgList>(cl), ri.cast())? {
                        m_only = false;
                    }
                }
            }
            let o_ppi = join_host::complex::tail::path_info(o.cast())?[3];
            let o_ppi_raises = o_ppi != 0
                && crate::ile::safety::rinfos_may_raise_impl(
                    (p_u64::<u8>(join_host::structs::tail::path_params(o_ppi)?[1])).cast(),
                )?;
            let s0 = join_host::complex::tail::path_info(s.cast())?;
            let s_rel0 = if s0[2] != 0 { join_host::structs::relation(p_u64(s0[2]))?[0] } else { 0 };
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
            let rp: Vec<u32> = in_i32[rp_off..rp_off + rlen].iter().map(|&x| x as u32).collect();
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
                let hi = lo.saturating_add(sp[1] as u32 as usize).min(converted.len());
                let sl = &converted[lo..hi];
                if i < nreg {
                    reg_slices.push(sl);
                } else {
                    par_slices.push(sl);
                }
            }
            let st = eval_empty_reads_all(&reg_slices, &par_slices, (c & 1) != 0, (c & 2) != 0, (c & 4) != 0, false);
            out[0] = u64::from(st.reads);
            if !st.none_rels.as_slice().is_empty() {
                out[1] = u64_p(bms_from_u32s(st.none_rels.as_slice())?);
            }
            if !st.merge_preserved.as_slice().is_empty() {
                out[2] = u64_p(bms_from_u32s(st.merge_preserved.as_slice())?);
            }
        }
        306 => {
            if c == 0 {
                let jk = in_u64[0] as u8;
                let (cl, hof, mso, mhi) = if jk == 1 {
                    let hp = join_host::structs::tail::hash_path(b.cast())?;
                    (hp[0], hp[1] != 0, false, false)
                } else if jk == 2 {
                    let mp = join_host::structs::tail::merge_path(b.cast())?;
                    (mp[0], false, mp[1] != 0, mp[2] != 0)
                } else {
                    (0, false, false, false)
                };
                let cn = if cl != 0 {
                    p_u64::<u8>(join_host::structs::restriction(client::list_node(p_u64(cl), 0), 0)?[0])
                } else {
                    ptr::null_mut::<c_void>().cast()
                };
                let cn_raises = !cn.is_null()
                    && pg_node_tag(cn.cast())? == 4
                    && crate::ile::safety::planned_expr_may_raise_impl(a.cast(), cn.cast())?;
                let fl = (in_u64[1] as u32)
                    | (u32::from(jk == 1 && hof) << 5)
                    | (u32::from(jk == 2 && mso) << 6)
                    | (u32::from(jk == 2 && mhi) << 7)
                    | (u32::from(cn_raises) << 8);
                let bit = |k: u32| (fl & (1u32 << k)) != 0;
                out[0] = classify_probe_key_first_join(ClassifyProbeKeyFirstJoinArgs {
                    join_kind: jk,
                    fact_outer: bit(0),
                    fact_inner: bit(1),
                    fside_singleton: bit(2),
                    outer_param_null: bit(3),
                    inner_param_null: bit(4),
                    hash_outer_first: bit(5),
                    merge_sorts_outer: bit(6),
                    merge_has_innersort: bit(7),
                    first_clause_raising_op: bit(8),
                    nest_inner_raising_probe: bit(9),
                    outer_has_fact_and_dim: bit(10),
                    inner_overlaps_dim: bit(11),
                    inner_has_fact_and_dim: bit(12),
                    outer_overlaps_dim: bit(13),
                }) as i64 as u64;
            } else if c == 1 {
                // SAFETY: this branch receives the live memoize path.
                let memo = unsafe { sift_pg_base::pg::planner::live::<sift_pg_sys::pg::MemoizePath, _>(b)? };
                if let Some(expr) = memo.param_exprs().get(0) {
                    out[0] =
                        u64::from(crate::ile::safety::planned_expr_may_raise_impl(a.cast(), expr.as_ptr().cast())?);
                }
            } else if c == 2 {
                let ic_ri = join_host::complex::tail::index_path_clauses(b.cast())?.2;
                if !ic_ri.is_null() {
                    let ri0 = join_host::structs::restriction(ic_ri, 0)?;
                    out[0] = u64::from(
                        pg_node_tag(p_u64(ri0[0]))? == 4
                            && bms_is_member(p_u64::<sift_abi::PgBitmapset>(ri0[2]), in_u64[0] as u32)?
                            && crate::ile::safety::planned_expr_may_raise_after_impl(
                                a.cast(),
                                crate::pg::node_ptr(ri0[0]),
                                core::ptr::null_mut(),
                            )?,
                    );
                }
            } else {
                let jri = p_u64::<u8>(join_host::structs::tail::join_path(b.cast())?[1]);
                let in_p: *mut u8 = p_u64(in_u64[0]);
                let in0 = join_host::complex::tail::path_info(in_p.cast())?;
                let in_scan = ((in0[0] >> 8) & 1) != 0
                    || ((in0[0] & 0xff) == 25
                        && ((join_host::complex::tail::path_info(join_host::structs::tail::materialpath_subpath(
                            in_p.cast(),
                        )?)?[0]
                            >> 8)
                            & 1)
                            != 0);
                if list_len(jri.cast())? == 1 && in_scan {
                    let cl = p_u64::<u8>(join_host::structs::restriction(client::list_node(jri.cast(), 0), 0)?[0]);
                    out[0] = u64::from(
                        pg_node_tag(cl.cast())? == 4
                            && crate::ile::safety::planned_expr_may_raise_impl(a.cast(), cl.cast())?,
                    );
                }
            }
        }
        307 => {
            if c == 0 {
                out[0] = if pg_node_tag(a.cast())? == 5 {
                    join_host::structs::function(a.cast())?[2]
                } else {
                    u64_p(join_host::op_args(a.cast())?)
                };
            } else if c == 1 {
                out[0] = if pg_node_tag(a.cast())? == 6 {
                    join_host::relabeltype_arg(a.cast())?
                } else {
                    join_host::coerceviaio_arg(unsafe { PgRef::from_raw(a.cast()) })?
                };
            } else if c == 2 {
                out[0] = if pg_node_tag(a.cast())? == 29 {
                    join_host::booleantest_arg(unsafe { PgRef::from_raw(a.cast()) })?
                } else {
                    0
                };
            } else if c == 3 {
                let cx = join_host::structs::case_expr(b.cast())?;
                let rcx = join_host::structs::case_expr(p_u64(in_u64[0]))?;
                out[0] = u64::from(crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case(a.cast(), b.cast())?);
                out[1] = cx[0];
                out[2] = rcx[0];
                out[3] = cx[2];
            } else if c == 4 {
                let cw = join_host::structs::case_when(a.cast(), None)?;
                let rw = join_host::structs::case_when(b.cast(), None)?;
                out[0] = cw[0];
                out[1] = rw[0];
                out[2] = cw[1];
                out[3] = rw[1];
            } else if c == 5 {
                out[0] = join_host::structs::case_expr(a.cast())?[2];
            } else if c == 6 {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                let p3 = join_host::structs::tail::aggregate_flags(a.cast())?;
                if !crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case(p_u64(p0[0]), b.cast())? {
                    return Ok(out);
                }
                let rcx_args = p_u64::<u8>(join_host::structs::case_expr(b.cast())?[0]);
                let w0_res =
                    p_u64::<u8>(join_host::structs::case_when(client::list_node(rcx_args.cast(), 0), None)?[1]);
                let sp = unsafe { &*p1.spec.cast::<CSiftAggSpec>() };
                let parse = join_host::structs::planner(p_u64(p0[0]))?[0];
                let having = p_u64::<u8>(join_host::structs::query_limits(parse)?[0]);
                let fail = (crate::ile::safety::planned_expr_may_raise_impl(p_u64(p0[0]), w0_res.cast())? as u32)
                    | (u32::from(
                        !sp.gen_written.is_null() && crate::plan::cte::cols_api::gen_raises_rs(sp.gen_written.cast())?,
                    ) << 1)
                    | (u32::from(!sp.genref.is_null() && crate::plan::cte::cols_api::gen_raises_rs(sp.genref.cast())?)
                        << 2)
                    | (((p3[0] as u32 >> 1) & 1) << 3)
                    | ((crate::ile::safety::planned_expr_may_raise_impl(p_u64(p0[0]), sp.filter.cast())? as u32) << 4)
                    | ((crate::ile::safety::planned_expr_may_raise_impl(p_u64(p0[0]), having.cast())? as u32) << 5);
                let nd = (sp.nderive as usize).min(sp.derive.len());
                let dk: Vec<u32> = (0..nd).map(|k| sp.derive[k].kind).collect();
                out[0] = u64::from(lateral_arm_precheck(fail, &dk, SVD_ARITH, SVD_NUM_EXPR));
            } else {
                let parse = join_host::structs::planner(a.cast())?[0];
                let tlist = join_host::structs::query_flags(parse)?[2];
                let mut acx =
                    CoveredArmCtx { hdr: ExprCbHeader::for_mutate::<CoveredArmCtx>(), root: a.cast(), rcx: b.cast() };
                let stripped = p_u64::<u8>(acx.step(tlist)?);
                out[0] = u64::from(crate::ile::safety::planned_expr_may_raise_impl(a.cast(), stripped.cast())?);
            }
        }
        _ => {}
    }
    Ok(out)
}
pub(crate) fn handle_seed_ext(op: u32, a_raw: u64, b: u64, c: i32, in_u64: &[u64]) -> Result<[u64; 4], SiftError> {
    let a: *mut u8 = p_u64(a_raw);
    unsafe {
        let mut out = [0u64; 4];
        match op {
            200 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                let extra: *mut u8 = p_u64(in_u64[0]);
                let allow_tests = c != 0;
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let x_ptr: *mut u8;
                if !sh.series.is_null() {
                    if !crate::plan::pb::exports::card::sift_agg_series_seed(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(sh.elem.cast()),
                        PgRef::from_raw(crate::plan::join::search::ptr_cast(sh.series)),
                        sh.elem_left,
                    )? {
                        return Ok(out);
                    }
                    x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                } else if !sh.elem.is_null() {
                    if !crate::plan::unnest::jsonb_seed::unnest_seed_inner(
                        &mut *a.cast(),
                        PgRef::from_raw(sh.elem.cast()),
                        &sh.rte,
                        sh.elem_left,
                    )? {
                        return Ok(out);
                    }
                    join_host::structs::tail::set_aggplan_test_dims(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(sh.test_dims.cast()),
                    )?;
                    if allow_tests {
                        crate::plan::unnest::exists::plan::unnest_tests_beside_inner(
                            &mut *a.cast(),
                            &sh.rte,
                            PgRef::from_raw(p_u64::<sift_abi::PgNode>(p0[2])),
                            PgRef::from_raw(extra.cast()),
                            PgRef::from_raw(sh.splits.cast()),
                        )?;
                    }
                    x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                    (*x_ptr.cast::<CSiftAggExt>()).elem.semi = sh.semi;
                } else if allow_tests && !sh.splits.is_null() {
                    if !crate::plan::unnest::exists::plan::unnest_tests_seed_inner(
                        &mut *a.cast(),
                        PgRef::from_raw(extra.cast()),
                        PgRef::from_raw(sh.splits.cast()),
                    )? {
                        return Ok(out);
                    }
                    x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                } else {
                    join_host::structs::tail::set_aggplan_test_dims(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(sh.test_dims.cast()),
                    )?;
                    if allow_tests && sh.splits.is_null() {
                        crate::plan::unnest::exists::plan::unnest_exists_seed_inner(
                            &mut *a.cast(),
                            PgRef::from_raw(extra.cast()),
                        )?;
                    }
                    let mut cur_x = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                    if cur_x.is_null() {
                        if !sh.test_dims.is_null() {
                            return Ok(out);
                        }
                        cur_x = join_host::ext::ext_new()?.cast();
                        join_host::structs::tail::set_aggplan_spec_ext_fields(
                            PgRef::from_raw(a.cast()),
                            PgRef::from_raw(cur_x.cast()),
                        )?;
                    }
                    x_ptr = cur_x;
                }
                join_host::structs::tail::set_aggplan_spec_ext_fields(
                    PgRef::from_raw(a.cast()),
                    PgRef::from_raw(x_ptr.cast()),
                )?;
                let x = &mut *x_ptr.cast::<CSiftAggExt>();
                x.nmain = if sh.semi || !sh.test_dims.is_null() { sh.nmain } else { sh.nd };
                x.td_after = if sh.td_split { sh.td_after } else { x.nmain };
                x.td_empty_none = if sh.td_split { sh.td_empty_none } else { 0 };
                x.td_empty_any_row = if sh.td_split { sh.td_empty_any_row } else { 0 };
                out[0] = 1;
            }
            201 => {
                let d = c >> 8;
                let k = (c & 0xff) as usize;
                let v: *mut u8 = p_u64(in_u64[0]);
                let (varno, _, _, _, _, _, _) = pg_var_info(v.cast())?;
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                let p2 = join_host::structs::tail::aggregate_ops(PgRef::from_raw(a.cast()))?;
                let relid = (join_host::structs::relation(p_u64(p0[1]))?[0] >> 32) as u32;
                let elem_relid = if !p1.relation.is_null() {
                    (join_host::structs::relation(p1.relation)?[0] >> 32) as u32
                } else {
                    0
                };
                let mut col = CSiftAggCol::default();
                let mut ok = false;
                if varno == relid {
                    ok = crate::plan::cte::cols_api::plan_read_column_rs(a.cast(), v.cast(), false, &mut col)?;
                } else if !p1.relation.is_null() && varno == elem_relid {
                    if let Some(found) =
                        crate::plan::unnest::jsonb_seed::unnest_column_inner(&mut *a.cast(), PgRef::from_raw(v.cast()))?
                    {
                        col = found;
                        ok = true;
                    }
                } else {
                    let sh_td = (&*pc_u64::<CSiftAggJoinShape>(b)).test_dims;
                    let mut hit_td = false;
                    if !sh_td.is_null() {
                        for td_ptr in client::list_ptrs(p_u64(p2[0])) {
                            let td = &*td_ptr.cast::<CSiftAggExistsTestDim>();
                            if d >= td.dim && d < td.dim + td.ndims && !td.elem_rel.is_null() {
                                let td_eid = (join_host::structs::relation(td.elem_rel.cast())?[0] >> 32) as u32;
                                if varno == td_eid {
                                    if let Some(found) = crate::plan::unnest::test_dim_plan::unnest_test_elem_col_impl(
                                        &mut *a.cast(),
                                        d as i32,
                                        PgRef::from_raw(v.cast())
                                            .ok_or_else(|| sift_host::SiftError::invariant("missing test variable"))?,
                                    )? {
                                        col = found;
                                        ok = true;
                                    }
                                    hit_td = true;
                                    break;
                                }
                            }
                        }
                    }
                    if !hit_td {
                        let found = crate::plan::star::columns::column(&mut *a.cast(), v.cast())?;
                        ok = found.is_some();
                        col = found.unwrap_or(col);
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
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                if c < 0 {
                    let idx = ((-c - 1) - 1) as usize;
                    let col = &(&*pc_u64::<CSiftAggExt>(p0[3])).rcol[idx];
                    out[0] = u64::from(col.src);
                    out[1] = i64::from(col.dim) as u64;
                    out[2] = u64::from(col.typid);
                } else if (c & (1 << 16)) == 0 {
                    let d = c >> 8;
                    let plan = a.cast::<crate::plan::abi::rewrite::CAggPlan>();
                    let saved = ((*plan).elem_rel, (*plan).elem_map, (*plan).elem_stream);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    if !sh.test_dims.is_null() && d >= sh.nmain {
                        let Some(info) =
                            crate::plan::unnest::exists::plan::unnest_test_info_inner(&*a.cast(), d as i32, true)?
                        else {
                            return Ok(out);
                        };
                        (*plan).elem_rel = info.elem_rel.cast();
                        (*plan).elem_map = info.elem_map.cast();
                        (*plan).elem_stream = info.stream;
                    }
                    let e = match (PgRef::from_raw(a.cast()), PgRef::from_raw(p_u64(in_u64[0]))) {
                        (Some(ar), Some(er)) => pairs::pair_expr(ar, er)?,
                        _ => 0,
                    };
                    ((*plan).elem_rel, (*plan).elem_map, (*plan).elem_stream) = saved;
                    if e != 0 {
                        out[0] = 1;
                        out[1] = pg_pull_var_clause(p_u64(e))?;
                        out[2] = e;
                    }
                } else {
                    let d = ((c >> 8) & 0xff) as usize;
                    let k = (c & 0xff) as usize;
                    let e = in_u64[0];
                    let probe: *mut u8 = p_u64(in_u64[1]);
                    let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                    x.kexpr = p_u64(list_append(u64_p(x.kexpr), e)?);
                    let raises = if p0[0] != 0 {
                        let parse = join_host::structs::planner(p_u64(p0[0]))?[0];
                        let jt_q = join_host::structs::query_tree(parse)?[2];
                        let mut q = if !jt_q.is_null() { list_copy(join_host::ands_implicit(jt_q)?)? } else { 0 };
                        let fact = (&*pc_u64::<CSiftAggJoinShape>(b)).fact;
                        let fbri = p_u64::<u8>(join_host::structs::relation(fact.cast())?[2]);
                        if !fbri.is_null() {
                            q = list_concat(q, join_host::actual_clauses(PgRef::from_raw(fbri.cast()))?)?;
                        }
                        let qexp = if q != 0 {
                            join_host::ands_explicit(PgRef::from_raw(p_u64(q)))?
                        } else {
                            ptr::null_mut::<c_void>().cast()
                        };
                        crate::ile::safety::planned_expr_may_raise_after_impl(p_u64(p0[0]), probe.cast(), qexp)?
                    } else {
                        crate::ile::safety::node_may_raise_impl(p_u64(e))?
                    };
                    let plan = &mut *a.cast::<crate::plan::abi::rewrite::CAggPlan>();
                    plan.kexpr_raises |= raises;
                    plan.ext_no_fanout = false;
                    x.dim[d].kx[k] = list_len((x.kexpr).cast())? as i32;
                    x.dim[d].ftype[k] = in_u64[2] as u32;
                }
            }
            203 => {
                let entry = join_host::complex::tail::planner_entry(PgRef::from_raw(a.cast()), b);
                out[0] = entry.map_or(0, |r| u64::from(r.rtekind().0));
                let values = entry.map(|r| r.values_lists()).unwrap_or_default();
                out[1] = u64_p(values.as_ptr());
                out[2] = values.len() as u64;
            }
            204 => {
                if c == 0 {
                    out[0] = join_host::complex::type_cache(u64_p(a))?.2;
                } else {
                    let kexpr: *mut u8 = p_u64(in_u64[1]);
                    let cv = if kexpr.is_null() {
                        values_cell_const(sift_pg_base::pg::borrow::PgListRef::from_raw(p_u64(b)), in_u64[2] as i32)?
                    } else {
                        let mut sc = ValuesSubstCtx {
                            hdr: ExprCbHeader::for_mutate::<ValuesSubstCtx>(),
                            rti: in_u64[0] as u32,
                            row: p_u64(b),
                            ok: true,
                        };
                        let cp = pg_copy_object(kexpr.cast())?;
                        let sub = sc.step(cp)?;
                        let mut ev = if sc.ok {
                            join_host::eval_const(PgRef::from_raw(a.cast()), sub)?
                        } else {
                            ptr::null_mut::<c_void>().cast()
                        };
                        while !ev.is_null() && pg_node_tag(ev)? == 6 {
                            ev = (p_u64::<u8>(join_host::relabeltype_arg(ev)?)).cast();
                        }
                        if !ev.is_null() && pg_node_tag(ev)? == 2 { ev.cast() } else { ptr::null_mut::<u8>() }
                    };
                    if cv.is_null() {
                        out[0] = 0;
                    } else {
                        let ci = join_host::structs::constant(cv.cast())?;
                        if (ci[0] >> 32) != 0 || join_host::range_empty(ci[1])? != 0 {
                            out[0] = 1;
                        } else {
                            out[0] = 2;
                            out[1] = u64_p(join_host::detoast_range_datum(ci[1])?);
                        }
                    }
                }
            }
            205 => {
                out[0] = join_host::complex::range_compare(
                    PgRef::from_raw(a.cast()),
                    PgRef::from_raw(p_u64(b)),
                    PgRef::from_raw(p_u64(in_u64[0])),
                    u64::from(c != 0),
                )?;
            }
            206 => {
                if c == 0 {
                    out[0] = join_host::ext::coll_det(b)?;
                    out[1] = join_host::structs::operator_info(u64_p(a), ptr::null_mut())?[0];
                } else if c < 0 {
                    out[0] = join_host::call_binary_bool(a.cast(), b, in_u64[0], in_u64[1])?;
                } else {
                    let cv = values_cell_const(sift_pg_base::pg::borrow::PgListRef::from_raw(a.cast()), c)?;
                    if cv.is_null() {
                        out[0] = 0;
                    } else {
                        let ci = join_host::structs::constant(cv.cast())?;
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
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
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
                    xd.plan_rows = f64::from_bits(join_host::structs::relation_size(p_u64(b))?[0]);
                    let cur_dr = join_host::structs::tail::aggregate_flags(a.cast())?[1];
                    join_host::structs::tail::set_aggplan_dim_rels(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw((p_u64::<u8>(list_append(cur_dr, b)?)).cast()),
                    )?;
                    x.ndims = (d + 1) as i32;
                }
            }
            208 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p2 = join_host::structs::tail::aggregate_ops(PgRef::from_raw(a.cast()))?;
                let plan = &mut *a.cast::<crate::plan::abi::rewrite::CAggPlan>();
                plan.ext_no_fanout = c & 1 != 0;
                plan.ext_on_keeps_fact |= c & 2 != 0;
                let mask =
                    sift_col_api::agg_join::empty_reads::dim_null_skip_mask(&HOST, p0[0], p0[2], b)? as u64 as u32;
                (*p_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact = mask;
                out[0] = u64::from(
                    p2[0] == 0
                        || crate::plan::unnest::test_dim_plan::unnest_seed_test_dims_impl(
                            &mut *a.cast(),
                            PgRef::from_raw(p_u64(b)),
                        )?,
                );
            }
            209 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    if p0[3] == 0 {
                        return Ok(out);
                    }
                    let p2 = join_host::structs::tail::aggregate_ops(PgRef::from_raw(a.cast()))?;
                    let p3 = join_host::structs::tail::aggregate_flags(a.cast())?;
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let td_ok = p2[0] != 0 && crate::ile::jsonb_exact::sift_agg_test_dim_keys_exact_safe(a.cast())?;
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
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let p1 = join_host::structs::tail::element_plan(a.cast());
                    let r0 = join_host::structs::relation(p_u64(p0[1]))?;
                    out[0] = r0[0] >> 32;
                    out[1] = r0[2];
                    out[2] = if !p1.relation.is_null() { join_host::structs::relation(p1.relation)?[1] } else { 0 };
                    out[3] = u64_p((&*pc_u64::<CSiftAggExt>(p0[3])).kexpr);
                } else if c == 2 {
                    out[0] = exports::join_empty_reads_dims(a_raw, b, in_u64[0] as u32, in_u64[1])?.0 as u64;
                } else if c == 3 {
                    out[0] = exports::join_probe_empty_reads(a_raw, b, in_u64[0] as u32, in_u64[1], true)? as u64;
                } else {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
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
                        ptr::null_mut()
                    };
                }
            }
            210 => {
                let x = &*a.cast::<CSiftAggExt>();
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
                out[0] = u64::from(crate::plan::join::plan::unique_on_keys(a.cast(), dim)?);
            }
            212 => out[0] = join_host::ext::budgets(c as u64)?[2],
            _ => {}
        }
        Ok(out)
    }
}
