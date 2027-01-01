use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::host::join as join_host;
use crate::plan::ir::shape_refuse::{SiftJoinShape, sift_shape_build_bytes, sift_shape_join};
use crate::plan::join::batch_agg;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftAggExistsSplit, ExprCbHeader, ExprMutate, INDEX_VAR, OID_BOOL, SIFT_AGG_XFLAG_VATT, bms_equal, list_append,
    list_make_ints, list_make_ptrs, p_u64, pc_u64, pg_copy_object, pg_cost_gucs, pg_equal, pg_expr_type_mod_coll,
    pg_node_tag, pg_pull_varnos, pg_var_info,
};
use crate::plan::join::search::HOST;
use core::ffi::c_void;
use core::ptr;
use sift_col_api::agg_join::join_path::{JoinPathCostIn, compute_join_path_costs};
use sift_col_api::agg_join::{pairs, rels};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, SIFT_AGG_RESID_COLS};
use sift_pg_agg_exec::distinct_key::sift_distinct_type_ok;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_planner::join::pair_period::{pair_flag_attno_valid, pair_need_block, pair_resid_slot_plan};
#[repr(C)]
struct PairCtx {
    hdr: ExprCbHeader,
    p: *mut u8,
    root: u64,
    in_sub: i32,
    in_short: i32,
    ok: bool,
}
fn pair_source(p_r: PgRef<'_, sys::Node>, n_r: PgRef<'_, sys::Node>, out: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (p, n): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (p_r.as_ptr().cast(), n_r.as_ptr().cast());
    if crate::plan::tail::rows_out::ph_below_join(n) {
        return Ok(crate::plan::cte::cols_api::pg_derived_col_rs(p, n, false, out)?);
    }
    let tag = pg_node_tag(n)?;
    let p0 = join_host::structs::tail::aggregate_plan(p)?;
    let p1 = join_host::structs::tail::element_plan(p);
    if tag == 1 {
        let (varno, varattno, _, _, _, _, _) = pg_var_info(n)?;
        if varno == INDEX_VAR {
            *out = CSiftAggCol { attno: i32::from(varattno), typid: OID_BOOL, ..CSiftAggCol::default() };
            let ntests = unsafe { (&*pc_u64::<CSiftAggExt>(p0[3])).ntests };
            return Ok(pair_flag_attno_valid(i32::from(varattno), ntests));
        }
    }
    if !p1.relation.is_null() {
        let erelids = p_u64::<u8>(join_host::structs::relation(p1.relation)?[1]);
        if bms_equal(pg_pull_varnos(p_u64(p0[0]), n)?, erelids.cast())? {
            let Some(col) = (unsafe { crate::plan::unnest::jsonb_seed::unnest_column_inner(&mut *p.cast(), n)? })
            else {
                return Ok(false);
            };
            *out = col;
            return Ok(true);
        }
    }
    if tag != 1 {
        let relids = p_u64::<u8>(join_host::structs::relation(p_u64(p0[1]))?[1]);
        if bms_equal(pg_pull_varnos(p_u64(p0[0]), n)?, relids.cast())?
            && crate::plan::cte::cols_api::read_of_rs(p, n, false, out)?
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
    Ok(crate::plan::cte::cols_api::plan_read_column_rs(p, n, true, out)?
        || crate::plan::cte::cols_api::plan_doc_column_rs(p, crate::plan::join::pg::u64_p(n), out)?)
}
pub fn cb_mutate_unnulled(n: u64) -> Result<u64, SiftError> {
    if n != 0 && pg_node_tag(p_u64(n))? == 1 {
        return join_host::complex::ast_copy(p_u64(n)).map(|out| u64_p(out[0]));
    }
    let mut hdr = ExprCbHeader { step: |_, n| cb_mutate_unnulled(n) };
    join_host::mutate(n, (&raw mut hdr).cast(), 0, &[]).map(|out| out[0])
}
fn pair_make_var(
    p_r: PgRef<'_, sys::Node>,
    n_r: PgRef<'_, sys::Node>,
    src_r: PgRef<'_, sys::Node>,
) -> Result<*mut u8, SiftError> {
    let p: *mut sift_abi::PgNode = p_r.as_ptr().cast();
    let x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(p)?[3]);
    let x = unsafe { &mut *x_ptr.cast::<CSiftAggExt>() };
    let mut found = -1i32;
    for j in 0..x.nrcol {
        let ps = join_host::structs::tail::aggplan_pair_src(p, j as u64)?;
        if pg_equal(ps, src_r.as_ptr().cast())? {
            found = j;
            break;
        }
    }
    let found_opt = if found >= 0 && (found as usize) < (x.nrcol as usize) { Some(found as usize) } else { None };
    let Some((i, is_new)) = pair_resid_slot_plan(x.nrcol.max(0) as usize, SIFT_AGG_RESID_COLS, found_opt) else {
        return Ok(ptr::null_mut());
    };
    let idx = i;
    if is_new {
        if !pair_source(p_r, src_r, &mut x.rcol[idx])? {
            return Ok(ptr::null_mut());
        }
        join_host::structs::tail::pair_source_aggplan_pair_src(p, idx as u64, src_r.as_ptr().cast())?;
        x.nrcol += 1;
    }
    let (_, typmod, coll) = pg_expr_type_mod_coll(n_r.as_ptr().cast())?;
    join_host::complex::ast_make_var(
        (i + 1) as u64,
        u64::from(x.rcol[idx].typid),
        typmod as u32 as u64,
        u64::from(coll),
    )
    .map(|out| out[0])
    .map(|p| p.cast())
}
impl ExprMutate for PairCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        let c = self;
        if n == 0 || !c.ok {
            return Ok(n);
        }
        let ov = {
            let (act, repl) = pairs::pair_var_step(
                &HOST,
                u64_p(c.p),
                c.root,
                n,
                (c.in_sub as u64) as i32,
                (c.in_short as u64) as i32,
            )?;
            [act as u64, repl]
        };
        match ov[0] {
            0 => Ok(n),
            1 => {
                c.ok = false;
                Ok(n)
            }
            2 => Ok(ov[1]),
            3 => {
                c.in_sub += 1;
                let res = join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|out| out[0]);
                c.in_sub -= 1;
                res
            }
            4 => c.step(ov[1]),
            5 => {
                let is_ptr = (&raw mut c.in_short).cast::<c_void>();
                join_host::mutate(n, ptr::from_mut(c).cast(), 3, &[p_u64(c.root), is_ptr.cast()]).map(|out| out[0])
            }
            _ => join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|out| out[0]),
        }
    }
}
pub(crate) fn pair_expr(p_r: PgRef<'_, sys::Node>, e_r: PgRef<'_, sys::Node>) -> Result<u64, SiftError> {
    let (p, e): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (p_r.as_ptr().cast(), e_r.as_ptr().cast());
    let root = join_host::structs::tail::aggregate_plan(p)?[0];
    let mut ctx =
        PairCtx { hdr: ExprCbHeader::for_mutate::<PairCtx>(), p: p.cast(), root, in_sub: 0, in_short: 0, ok: true };
    let start = if crate::plan::cte::cols::plan_unnest_keys_rs(p)? {
        crate::pg::node_ptr(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
            p,
            crate::plan::join::pg::u64_p(e),
            false,
            false,
        )?)
    } else {
        e
    };
    let out = ctx.step(u64_p(start))?;
    Ok(if ctx.ok { out } else { 0 })
}
pub(crate) fn handle_pairs_ext(op: u32, a_raw: u64, b_raw: u64, c: i32, in_u64: &[u64]) -> Result<[u64; 4], SiftError> {
    let (a, b): (*mut u8, *mut u8) = (p_u64(a_raw), p_u64(b_raw));
    unsafe {
        let mut out = [0u64; 4];
        match op {
            180 => {
                if c == -1 {
                    if let (Some(ar), Some(br), Some(sr)) =
                        (PgRef::from_raw(a.cast()), PgRef::from_raw(b.cast()), PgRef::from_raw(p_u64(in_u64[0])))
                    {
                        out[0] = u64_p(pair_make_var(ar, br, sr)?);
                    }
                } else {
                    let src = cb_mutate_unnulled(u64_p(b))?;
                    out[0] = src;
                    out[1] =
                        u64::from(crate::plan::unnest::jsonb_seed::each_value_read_impl(&mut *a.cast(), p_u64(src))?)
                            | (u64::from(crate::plan::tail::rows_out::ph_below_join(p_u64(src))) << 1)
                            | (u64::from(crate::ile::safety::node_may_raise_impl(p_u64(src))?) << 2);
                }
            }
            181 => {
                if c == 0 {
                    out[0] = u64::from(crate::plan::expr::compile::pgexpr_plan_ok(a.cast(), b.cast())?);
                } else if c == 1 {
                    out[0] = u64::from(crate::plan::tail::rows_out::ph_below_join(b.cast()));
                } else {
                    let nt = join_host::structs::parameter(0, b.cast())?;
                    if nt[3] == 0 {
                        let present = join_host::complex::tail::doc_present_var(a.cast(), p_u64(nt[2]))?;
                        if !present.is_null() {
                            out[0] = u64_p(join_host::complex::ast_copy_8(b.cast(), present)?);
                        }
                    }
                }
            }
            182 => {
                out[0] = u64::from(if u64_p(b) == 1 {
                    crate::ile::safety::node_nonstrict_impl(a.cast())?
                } else {
                    crate::ile::safety::node_null_on_null_impl(a.cast())?
                })
            }
            183 => return join_host::structs::placeholder(b.cast(), a.cast()),
            184 => {
                let phl = join_host::structs::planner_costs(a.cast())?[1];
                let mut ems = 0u64;
                if phl != 0 {
                    let ecs = p_u64::<u8>(join_host::structs::planner_relids(a.cast())?[3]);
                    for ec in super::super::list_iter::<c_void>(ecs.cast()) {
                        let eci = join_host::structs::equivalence(ec.cast())?;
                        if eci[3] != 0 {
                            for em in super::super::list_iter::<c_void>(p_u64(eci[1])) {
                                ems = list_append(ems, join_host::structs::member(em.cast())?[0])?;
                            }
                        }
                    }
                }
                out[0] = u64::from(phl != 0);
                out[1] = ems;
            }
            185 => {
                if c == 0 {
                    out[0] = u64_p(crate::plan::unnest::plan::quals_in_order_inner(a.cast(), b.cast())?);
                } else {
                    let x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                    let x = &mut *x_ptr.cast::<CSiftAggExt>();
                    if c == 1 {
                        x.resid = p_u64(list_append(u64_p(x.resid), u64_p(b))?);
                    } else {
                        let idx = (c - 2) as usize;
                        x.on[idx] = p_u64(list_append(u64_p(x.on[idx]), u64_p(b))?);
                    }
                }
            }
            186 => {
                if c == 0 {
                    out[0] = u64_p((&*a.cast::<CSiftAggJoinShape>()).elem_nest);
                } else {
                    let sx = &*b.cast::<CSiftAggExistsSplit>();
                    let cx = join_host::complex::build_expr_copy(crate::plan::join::search::ptr_cast(sx.cx), 0)?;
                    let args = p_u64::<u8>(join_host::structs::case_expr(cx)?[0]);
                    let mut ok = true;
                    for w in super::super::list_iter::<c_void>(args.cast()) {
                        let wres = p_u64::<u8>(join_host::structs::case_when(w.cast(), ptr::null_mut())?[1]);
                        let flag = crate::plan::unnest::exists::plan::unnest_split_flag_impl(
                            &*a.cast(),
                            sx.sp.cast(),
                            wres.cast(),
                        )?;
                        if flag < 0 {
                            ok = false;
                            break;
                        }
                        let fv = p_u64::<u8>(
                            join_host::complex::make_var(
                                u64::from(INDEX_VAR),
                                i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                                u64::from(OID_BOOL),
                                (-1i32) as u32 as u64,
                                0,
                            )?[0],
                        );
                        join_host::update_expression(w.cast(), fv.cast(), 0)?[0];
                    }
                    let mut e = 0u64;
                    if ok {
                        let els = crate::ile::exists_split::split_else_impl(&*b.cast())?.cast_mut();
                        let flag = crate::plan::unnest::exists::plan::unnest_split_flag_impl(
                            &*a.cast(),
                            sx.sp.cast(),
                            els.cast(),
                        )?;
                        if flag < 0 {
                            ok = false;
                        } else {
                            let fv = join_host::complex::make_var(
                                u64::from(INDEX_VAR),
                                i64::from(SIFT_AGG_XFLAG_VATT) as u64 + flag as u64,
                                u64::from(OID_BOOL),
                                (-1i32) as u32 as u64,
                                0,
                            )?[0];
                            let cx2 = join_host::complex::build_expr_copy(cx, fv)?;
                            e = match (PgRef::from_raw(a.cast()), PgRef::from_raw(cx2.cast())) {
                                (Some(ar), Some(er)) => pair_expr(ar, er)?,
                                _ => 0,
                            };
                            ok = e != 0;
                        }
                    }
                    if ok {
                        let x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                        let x = &mut *x_ptr.cast::<CSiftAggExt>();
                        x.resid = p_u64(list_append(u64_p(x.resid), e)?);
                    }
                    out[0] = u64::from(ok);
                }
            }
            187 => {
                out[0] = u64::from(
                    !a.is_null()
                        && (join_host::complex::tail::path_info(a.cast())?[0] & 0xff) == 13
                        && (join_host::ext::tail::custom_path(sift_pg_base::pg::planner::live(a)?)?.0 & 8) != 0,
                );
            }
            188 => {
                if b.is_null() {
                    out[0] = join_host::pathtarget_exprs(a.cast())?;
                } else {
                    let p = join_host::complex::tail::path_info(a.cast())?;
                    out[0] = if p[3] != 0 { join_host::structs::tail::path_params(p[3])?[1] } else { 0 };
                    out[1] = join_host::structs::tail::path_keys(a.cast())?[0];
                }
            }
            189 => {
                if c == 0 {
                    let parse = join_host::structs::planner(a.cast())?[0];
                    let tf = f64::from_bits(join_host::structs::planner_costs(a.cast())?[0]);
                    let q0 = join_host::structs::query_flags(parse)?;
                    let q2 = join_host::structs::query_limits(parse)?;
                    let sr = crate::ile::safety::query_sorts_raise_impl(crate::pg::node_ptr(parse))?;
                    let hr = q2[0] != 0 && crate::ile::safety::planned_expr_may_raise_impl(a.cast(), p_u64(q2[0]))?;
                    let tr = crate::ile::safety::planned_expr_may_raise_impl(a.cast(), p_u64(q0[2]))?;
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
                    out[0] = u64::from(crate::ile::safety::query_sorts_raise_impl(crate::pg::node_ptr(
                        join_host::structs::planner(a.cast())?[0],
                    ))?);
                    out[1] = join_host::structs::tail::sortpath_subpath_fields(b.cast())?;
                } else if c == 16 {
                    let parse = join_host::structs::planner(a.cast())?[0];
                    let q0 = join_host::structs::query_flags(parse)?;
                    let q1 = join_host::structs::query_clauses(parse)?;
                    let ap = join_host::structs::tail::aggpath_subpath_fields(b.cast())?;
                    out[0] = u64::from(
                        crate::ile::safety::query_aggs_may_raise_impl(p_u64(parse))?
                            || crate::ile::safety::sort_raises_impl(p_u64(q1[1]), p_u64(q0[2]))?,
                    );
                    out[1] = ap.0;
                    out[2] = ap.1;
                } else if c == 17 {
                    let parse = join_host::structs::planner(a.cast())?[0];
                    let up = join_host::complex::tail::immutable_tags(b.cast())?;
                    out[0] = u64::from(crate::ile::safety::query_sorts_raise_impl(crate::pg::node_ptr(parse))?);
                    out[1] = up.0;
                    out[2] = up.1;
                } else if c == 18 {
                    out[1] = join_host::structs::tail::path_keys(b.cast())?[0];
                } else if c == 100 {
                    let parent = p_u64::<u8>(join_host::complex::tail::path_info(b.cast())?[2]);
                    out[0] =
                        if !parent.is_null() { join_host::structs::relation_subquery(parent.cast())?[0] } else { 0 };
                    out[1] = if !parent.is_null() { join_host::structs::relation(parent.cast())?[2] } else { 0 };
                    out[2] = join_host::structs::tail::path_keys(b.cast())?[0];
                    out[3] = join_host::complex::tail::path_children(b.cast())?[0];
                } else if c == 101 {
                    let lp = join_host::structs::tail::limitpath_limitoffset_fields(b.cast())?;
                    out[0] = u64::from(
                        crate::ile::safety::planned_expr_may_raise_impl(a.cast(), p_u64(lp.0))?
                            || crate::ile::safety::planned_expr_may_raise_impl(a.cast(), p_u64(lp.1))?,
                    );
                    out[1] = lp.2;
                } else if c == 102 {
                    let cp = join_host::ext::tail::custom_path(sift_pg_base::pg::planner::live(b)?)?.0;
                    out[0] = u64::from((cp & 17) != 0);
                }
            }
            190 => {
                let r0 = join_host::structs::relation(b.cast())?;
                let ixlist = p_u64::<u8>(join_host::structs::relation_subquery(b.cast())?[2]);
                let mut e: *mut u8 = p_u64(in_u64[0]);
                if !ixlist.is_null() && (r0[0] & 0xff) == 2 {
                    let top = join_host::structs::relation_partitions(b.cast(), 0)?[1];
                    e = join_host::adjust_appendrel(a.cast(), e.cast(), b.cast(), top)?.cast();
                }
                let mut key = false;
                for ix in super::super::list_iter::<c_void>(ixlist.cast()) {
                    if key {
                        break;
                    }
                    let nkeys = join_host::structs::tail::index(ix.cast())?[2] & 0xffff;
                    for k in 0..nkeys {
                        if join_host::index_operand(ix.cast(), e.cast(), k)? != 0 {
                            key = true;
                            break;
                        }
                    }
                }
                out[0] = u64::from(key);
            }
            191 => {
                if let (Some(ar), Some(br)) = (PgRef::from_raw(a.cast()), PgRef::from_raw(b.cast())) {
                    out[0] = pair_expr(ar, br)?;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

#[allow(clippy::too_many_arguments)]
fn make_join_path(
    joinrel: PgRef<'_, sys::Node>,
    op: PgRef<'_, sys::Node>,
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
) -> Result<*mut u8, SiftError> {
    let gucs = pg_cost_gucs()?;
    let hmem = join_host::ext::budgets(0)?[0];
    let dis_hj = !gucs.enable_hashjoin && (gucs.enable_mergejoin || gucs.enable_nestloop);
    let op1 = join_host::structs::tail::path_costs(op.as_ptr().cast())?;
    let op2 = join_host::structs::tail::path_keys(op.as_ptr().cast())?;
    let ip1 = join_host::structs::tail::path_costs(p_u64(ip))?;
    let nparts =
        if build_bytes > (hmem / 2) as f64 { f64::from(sift_spill_nparts(build_bytes as u64, hmem / 2)) } else { 1.0 };
    let probe_bytes = sift_shape_build_bytes(f64::from_bits(op1[0]), f64::from(op2[2] as i32)) as f64;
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
    let jr_par = ((join_host::structs::relation(joinrel.as_ptr().cast())?[0] >> 19) & 1) != 0;
    let op_ps = ((join_host::complex::tail::path_info(op.as_ptr().cast())?[0] >> 11) & 1) != 0;
    let ip_ps = ((join_host::complex::tail::path_info(p_u64(ip))?[0] >> 11) & 1) != 0;
    let psafe = jr_par && op_ps && ip_ps;
    let bbu = build_bytes as u64;
    let hdr = list_make_ints(&[jtype as i32, (bbu as u32) as i32, ((bbu >> 32) as u32) as i32])?;
    let jt_node = join_host::make_integer(jointype as i64 as u64)?;
    let priv_list = list_make_ptrs(&[hdr, okeys, ikeys, resid, post, jt_node, restrictlist])?;
    let cpaths = list_make_ptrs(&[u64_p(op.as_ptr()), ip])?;
    let flags = u64::from(parallel_aware) | (u64::from(psafe) << 1);
    join_host::complex::tail::cost_join_cb_0_5(
        joinrel.as_ptr().cast(),
        costs.startup.to_bits(),
        costs.total.to_bits(),
        rows.to_bits(),
        priv_list,
        cpaths,
        dis_nodes as i64 as u64,
        flags,
        parallel_workers as i64 as u64,
    )
    .map(|out| out[0])
    .map(|p| p.cast())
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
            let jr_relids = join_host::structs::relation(p_u64(b))?[1];
            let r0 = join_host::structs::restriction(p_u64(a), jr_relids)?;
            let r1 = join_host::structs::restriction_relids(p_u64(a), 1)?;
            out[0] = r0[0];
            out[1] = ((r0[1] >> 5) & 1) | (r1[3] << 32);
            out[2] = r1[1];
            out[3] = r1[2];
        }
        262 => out[0] = join_host::sublink(p_u64(a))?,
        263 => {
            let cp = join_host::ext::tail::custom_path(unsafe { sift_pg_base::pg::planner::live(p_u64::<u8>(a))? })?.0;
            out[0] = if b == 0 { cp & 1 } else { (cp >> 5) & 1 };
        }
        264 => {
            if c == 0 {
                let ex = join_host::structs::tail::join_extra(p_u64(in_u64[0]))?;
                let jr_pl = join_host::structs::relation_paths(p_u64(a))?[0];
                let ir_pl = join_host::structs::relation_paths(p_u64(b))?[0];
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
                join_host::complex::tail::cost(p_u64(a), p_u64(b), 7, &args)?[0];
            }
        }
        265 => {
            join_host::ext::tail::count(2)?[0]; // SIFT_PLAN_COUNT(joins)
            let or: *mut u8 = p_u64(in_u64[0]);
            let ir: *mut u8 = p_u64(in_u64[1]);
            let ex = join_host::structs::tail::join_extra(p_u64(in_u64[2]))?;
            let op_p = join_host::structs::relation_paths(or.cast())?[2];
            let ip_p = join_host::structs::relation_paths(ir.cast())?[2];
            let gucs = pg_cost_gucs()?;
            let r0 = join_host::structs::planner(p_u64(a))?;
            let q0 = join_host::structs::query_flags(r0[0])?;
            let or0 = join_host::structs::relation(or.cast())?;
            let ir0 = join_host::structs::relation(ir.cast())?;
            let jr_relids = join_host::structs::relation(p_u64(b))?[1];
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
                || join_host::complex::tail::path_info(p_u64(op_p))?[3] != 0
                || join_host::complex::tail::path_info(p_u64(ip_p))?[3] != 0
                || crate::ile::safety::query_has_rls_root_impl(p_u64(a))?
                || ((r0[3] >> 2) & 1) != 0;
            if bad {
                return Ok(out);
            }
            if u64::from(rels::rels_have_index(&HOST, a, jr_relids)?) == 0
                && !batch_agg::path_has_sift(p_u64(a), p_u64(op_p), true)?
                && !batch_agg::path_has_sift(p_u64(a), p_u64(ip_p), true)?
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
            let ip1 = join_host::structs::tail::path_costs(p_u64(ip_p))?;
            let ip2 = join_host::structs::tail::path_keys(p_u64(ip_p))?;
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
            let sv = sift_shape_join(&shape, &mut jtype);
            let jr0 = join_host::structs::relation(p_u64(b))?;
            if sv != 0
                || rels::relids_have_volatile_rte(&HOST, a, jr0[1])?
                || rels::relids_have_volatile_quals(&HOST, a, jr0[1])?
                || pairs::search_paths_raise(&HOST, a, jr0[1], op_p, ip_p, in_u64[2])?
            {
                return Ok(out);
            }
            let bb = sift_shape_build_bytes(f64::from_bits(ip1[0]), f64::from(ip2[2] as i32)) as f64;
            out[0] = 1;
            out[1] = jtype as u32 as u64;
            out[2] = bb.to_bits();
            out[3] = (jr0[0] >> 19) & 1;
        }
        267 => {
            let op_p: *mut u8 = p_u64(in_u64[0]);
            let ip_p = in_u64[1];
            let is_par = (c & (1 << 9)) != 0;
            let bb = f64::from_bits(in_u64[8]);
            let jr_rows = f64::from_bits(join_host::structs::relation_size(p_u64(b))?[0]);
            let rows = if is_par {
                let op_par = p_u64::<u8>(join_host::complex::tail::path_info(op_p.cast())?[2]);
                let base_op = p_u64::<u8>(join_host::structs::relation_paths(op_par.cast())?[2]);
                let base_rows = f64::from_bits(join_host::structs::tail::path_costs(base_op.cast())?[0]);
                let op_rows = f64::from_bits(join_host::structs::tail::path_costs(op_p.cast())?[0]);
                jr_rows / (base_rows / op_rows.max(1.0)).max(1.0)
            } else {
                jr_rows
            };
            let dup = |p: u64| -> Result<u64, SiftError> { if is_par { pg_copy_object(p_u64(p)) } else { Ok(p) } };
            let jt_raw = c & 0xff;
            if let (Some(jr_r), Some(op_r)) = unsafe { (PgRef::from_raw(p_u64(b)), PgRef::from_raw(op_p.cast())) } {
                let cp = make_join_path(
                    jr_r,
                    op_r,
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
                join_host::prepare_expression(p_u64(b), cp.cast(), if is_par { 4 } else { 3 })?[0];
            }
        }
        268 => {
            let or_par = p_u64::<u8>(join_host::structs::relation_paths(p_u64(a))?[1]);
            if let Some(pop) = unsafe { super::super::list_iter::<c_void>(or_par.cast()).next() } {
                let ip: *mut u8 = p_u64(in_u64[1]);
                let ip_ps = ((join_host::complex::tail::path_info(ip.cast())?[0] >> 11) & 1) != 0;
                let pip = if ip_ps {
                    ip
                } else {
                    (join_host::parallel_inner(p_u64(join_host::structs::relation_paths(p_u64(b))?[0]))?).cast()
                };
                if !pop.is_null() && !pip.is_null() {
                    let pop0 = join_host::complex::tail::path_info(pop.cast())?;
                    let pip0 = join_host::complex::tail::path_info(pip.cast())?;
                    if ((pip0[0] >> 12) & 1) == 0 && pop0[3] == 0 && pip0[3] == 0 {
                        out[0] = u64_p(pop);
                        out[1] = u64_p(pip);
                        out[2] = join_host::structs::tail::path_costs(pop.cast())?[3] & 0xffff_ffff;
                    }
                }
            }
        }
        269 => {
            out[0] = if b == 0 {
                join_host::structs::tail::path_keys(p_u64(a))?[1]
            } else {
                join_host::structs::relation(p_u64(a))?[3]
            };
        }
        _ => {}
    }
    Ok(out)
}
