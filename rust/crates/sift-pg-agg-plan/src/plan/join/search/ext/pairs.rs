use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::ir::shape_refuse::{SiftJoinShape, sift_shape_build_bytes, sift_shape_join};
use crate::plan::join::batch_agg;
use crate::plan::join::pg::{
    CSiftAggExistsSplit, ExprMutate, INDEX_VAR, OID_BOOL, SIFT_AGG_XFLAG_VATT, bms_equal, list_append, list_make_ints,
    list_make_ptrs, p_u64, pc_u64, pg_copy_object, pg_cost_gucs, pg_equal, pg_expr_type_mod_coll, pg_node_tag,
    pg_pull_varnos, pg_var_info, u64_p,
};
use crate::plan::join::search::HOST;
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::join_path::{JoinPathCostIn, compute_join_path_costs};
use sift_col_api::agg_join::{pairs, rels};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, SIFT_AGG_RESID_COLS};
use sift_pg_agg_exec::distinct_key::sift_distinct_type_ok;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg as sys;
use sift_planner::join::pair_period::{pair_flag_attno_valid, pair_need_block, pair_resid_slot_plan};
#[repr(C)]
struct PairCtx<'a> {
    p: *mut u8,
    root: u64,
    in_sub: i32,
    in_short: &'a core::cell::Cell<i32>,
    ok: bool,
}
fn pair_source(p_r: PgRef<'_, sys::Node>, n_r: PgRef<'_, sys::Node>, out: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (p, n): (*mut PgNode, *mut PgNode) = (p_r.as_ptr().cast(), n_r.as_ptr().cast());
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
            let Some(col) =
                (unsafe { crate::plan::unnest::jsonb_seed::unnest_column_inner(&mut *p.cast(), PgRef::from_raw(n))? })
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
    struct Unnulled;
    impl ExprMutate for Unnulled {
        fn step(&mut self, n: u64) -> Result<u64, SiftError> {
            cb_mutate_unnulled(n)
        }
    }
    let mut hdr = Unnulled;
    join_host::mutate_expr(n, &mut hdr)
}
fn pair_make_var(
    p_r: PgRef<'_, sys::Node>,
    n_r: PgRef<'_, sys::Node>,
    src_r: PgRef<'_, sys::Node>,
) -> Result<*mut u8, SiftError> {
    let p: *mut PgNode = p_r.as_ptr().cast();
    let x_ptr = p_u64::<u8>(join_host::structs::tail::aggregate_plan(p)?[3]);
    let x = unsafe { &mut *x_ptr.cast::<CSiftAggExt>() };
    let mut found = -1i32;
    for j in 0..x.nrcol {
        let ps = join_host::structs::tail::aggplan_pair_src(unsafe { PgRef::from_raw(p) }, j as u64)?;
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
        join_host::structs::tail::pair_source_aggplan_pair_src(p, idx as u64, crate::pg::opt_abi(Some(src_r)))?;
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
impl ExprMutate for PairCtx<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        let c = self;
        if n == 0 || !c.ok {
            return Ok(n);
        }
        let ov = {
            let (act, repl) =
                pairs::pair_var_step(&HOST, u64_p(c.p), c.root, n, (c.in_sub as u64) as i32, c.in_short.get())?;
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
                let res = join_host::mutate_expr(n, c);
                c.in_sub -= 1;
                res
            }
            4 => c.step(ov[1]),
            5 => {
                let cb = join_host::join_cb(14)?;
                let depth = c.in_short.as_ptr();
                let root = pc_u64(c.root);
                let mut ctx = crate::plan::join::pg::ExprCallback::Mutate(c);
                unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        u64_p(join_host::ext::sift_agg_short_mutator(
                            p_u64(n),
                            cb.cast(),
                            ptr::from_mut(&mut ctx).cast(),
                            root,
                            depth,
                        ))
                    })
                }
            }
            _ => join_host::mutate_expr(n, c),
        }
    }
}
pub(crate) fn pair_expr(p_r: PgRef<'_, sys::Node>, e_r: PgRef<'_, sys::Node>) -> Result<u64, SiftError> {
    let (p, e): (*mut PgNode, *mut PgNode) = (p_r.as_ptr().cast(), e_r.as_ptr().cast());
    let root = join_host::structs::tail::aggregate_plan(p)?[0];
    let mut ctx = PairCtx { p: p.cast(), root, in_sub: 0, in_short: &core::cell::Cell::new(0), ok: true };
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
                    out[1] = u64::from(crate::plan::unnest::jsonb_seed::each_value_read_impl(
                        &mut *a.cast(),
                        PgRef::from_raw(p_u64(src)),
                    )?) | (u64::from(crate::plan::tail::rows_out::ph_below_join(p_u64(src))) << 1)
                        | (u64::from(crate::ile::safety::node_may_raise_impl(p_u64(src))?) << 2);
                }
            }
            181 => {
                if c == 0 {
                    out[0] = u64::from(crate::plan::expr::compile::pgexpr_plan_ok(a.cast(), b.cast())?);
                } else if c == 1 {
                    out[0] = u64::from(crate::plan::tail::rows_out::ph_below_join(b.cast()));
                } else {
                    let nt = join_host::structs::parameter(0, PgRef::from_raw(b.cast()))?;
                    if nt[3] == 0 {
                        let present = join_host::complex::tail::doc_present_var(
                            PgRef::from_raw(a.cast()),
                            PgRef::from_raw(p_u64(nt[2])),
                        )?;
                        if !present.is_null() {
                            out[0] = u64_p(join_host::complex::ast_copy_8(
                                PgRef::from_raw(b.cast()),
                                PgRef::from_raw(present),
                            )?);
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
            183 => return join_host::structs::placeholder(PgRef::from_raw(b.cast()), PgRef::from_raw(a.cast())),
            184 => {
                let phl = join_host::structs::planner_costs(a.cast())?[1];
                let mut ems = 0u64;
                if phl != 0 {
                    let ecs = p_u64::<u8>(join_host::structs::planner_relids(PgRef::from_raw(a.cast()))?[3]);
                    for ec in client::list_ptrs(ecs.cast()) {
                        let eci = join_host::structs::equivalence(ec.cast())?;
                        if eci[3] != 0 {
                            for em in client::list_ptrs(p_u64(eci[1])) {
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
                    let cx = join_host::complex::build_expr_copy(
                        PgRef::from_raw(crate::plan::join::search::ptr_cast(sx.cx)),
                        0,
                    )?;
                    let args = p_u64::<u8>(join_host::structs::case_expr(cx)?[0]);
                    let mut ok = true;
                    for w in client::list_ptrs(args.cast()) {
                        let wres = p_u64::<u8>(join_host::structs::case_when(w.cast(), None)?[1]);
                        let flag = crate::plan::unnest::exists::plan::unnest_split_flag_impl(
                            &*a.cast(),
                            PgRef::from_raw(sx.sp.cast()),
                            PgRef::from_raw(wres.cast()),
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
                            PgRef::from_raw(sx.sp.cast()),
                            PgRef::from_raw(els.cast()),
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
                            let cx2 = join_host::complex::build_expr_copy(PgRef::from_raw(cx), fv)?;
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
                    out[1] = join_host::complex::tail::subpath_target(live::<sys::SortPath, _>(b)?.subpath());
                } else if c == 16 {
                    let parse = join_host::structs::planner(a.cast())?[0];
                    let q0 = join_host::structs::query_flags(parse)?;
                    let q1 = join_host::structs::query_clauses(parse)?;
                    let ap = live::<sys::AggPath, _>(b)?;
                    out[0] = u64::from(
                        crate::ile::safety::query_aggs_may_raise_impl(p_u64(parse))?
                            || crate::ile::safety::sort_raises_impl(p_u64(q1[1]), p_u64(q0[2]))?,
                    );
                    out[1] = join_host::complex::tail::subpath_target(ap.subpath());
                    out[2] = u64::from(matches!(ap.aggstrategy().0, 0 | 2));
                } else if c == 17 {
                    let parse = join_host::structs::planner(a.cast())?[0];
                    let up = join_host::complex::tail::unique_target(live(b)?);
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
                    let lp = join_host::structs::tail::limitpath_limitoffset_fields(PgRef::from_raw(b.cast()))?;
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
                    e = crate::plan::host::pg::ast_adjust_appendrel(
                        e.cast(),
                        a.cast(),
                        b.cast(),
                        crate::pg::node_ptr(top),
                    )?
                    .cast();
                }
                let mut key = false;
                for ix in client::list_ptrs(ixlist.cast()) {
                    if key {
                        break;
                    }
                    let nkeys = join_host::structs::tail::index(ix.cast())?[2] & 0xffff;
                    for k in 0..nkeys {
                        if crate::plan::host::pg::index_operand(
                            PgRef::from_raw(ix.cast()),
                            PgRef::from_raw(e.cast()),
                            k as i64,
                        )? != 0
                        {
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
    joinrel: PgRef<'_, sys::RelOptInfo>,
    op: PgRef<'_, sys::Path>,
    ip: PgRef<'_, sys::Path>,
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
) -> Result<(), SiftError> {
    let gucs = pg_cost_gucs()?;
    let hmem = join_host::ext::budgets(0)?[0];
    let dis_hj = !gucs.enable_hashjoin && (gucs.enable_mergejoin || gucs.enable_nestloop);
    let nparts =
        if build_bytes > (hmem / 2) as f64 { f64::from(sift_spill_nparts(build_bytes as u64, hmem / 2)) } else { 1.0 };
    let probe_bytes = sift_shape_build_bytes(op.rows(), op.pathtarget().map_or(0.0, |t| f64::from(t.width()))) as f64;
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
        op_startup: op.startup_cost(),
        op_total: op.total_cost(),
        op_rows: op.rows(),
        ip_total: ip.total_cost(),
        ip_rows: ip.rows(),
        out_rows: rows,
    });
    let dis_nodes = crate::plan::host::pg::disabled_nodes(op.as_ptr().cast())? as i32
        + crate::plan::host::pg::disabled_nodes(ip.as_ptr().cast())? as i32
        + i32::from(dis_hj);
    let psafe = joinrel.consider_parallel() && op.parallel_safe() && ip.parallel_safe();
    let bbu = build_bytes as u64;
    let hdr = list_make_ints(&[jtype as i32, (bbu as u32) as i32, ((bbu >> 32) as u32) as i32])?;
    let jt_node = join_host::make_integer(jointype as i64 as u64)?;
    let priv_list = list_make_ptrs(&[hdr, okeys, ikeys, resid, post, jt_node, restrictlist])?;
    let cpaths = list_make_ptrs(&[u64_p(op.as_ptr()), u64_p(ip.as_ptr())])?;
    // SAFETY: the fresh lists contain private nodes and the two live input paths respectively.
    let (private, children) = unsafe { (PgListRef::from_raw(priv_list.cast()), PgListRef::from_raw(cpaths.cast())) };
    join_host::complex::tail::add_join_path(
        joinrel,
        costs.startup,
        costs.total,
        rows,
        private,
        children,
        dis_nodes,
        parallel_aware,
        psafe,
        parallel_workers,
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
                // SAFETY: the materialization callback supplies root, joinrel, innerrel and extra.
                let (root, join, inner, extra) = unsafe {
                    (
                        live(p_u64::<u8>(a))?,
                        live(p_u64::<u8>(b))?,
                        live(p_u64::<u8>(in_u64[0]))?,
                        live(p_u64::<u8>(in_u64[1]))?,
                    )
                };
                join_host::complex::tail::materialize_paths(root, join, inner, extra, c - 100, &in_u64[2..])?;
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
            // SAFETY: the join shape callback supplies a live inner path.
            let ip = unsafe { live::<sys::Path, _>(p_u64::<u8>(ip_p))? };
            let shape = SiftJoinShape {
                join_type: c,
                hash_mem_bytes: join_host::ext::budgets(0)?[0],
                build_rows: ip.rows(),
                build_width: ip.pathtarget().map_or(0.0, |t| f64::from(t.width())),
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
            let bb = sift_shape_build_bytes(ip.rows(), ip.pathtarget().map_or(0.0, |t| f64::from(t.width()))) as f64;
            out[0] = 1;
            out[1] = jtype as u32 as u64;
            out[2] = bb.to_bits();
            out[3] = (jr0[0] >> 19) & 1;
        }
        267 => {
            // SAFETY: join construction supplies a live join relation and both input paths.
            let (jr, op, ip) = unsafe {
                (
                    live::<sys::RelOptInfo, _>(p_u64::<u8>(b))?,
                    live::<sys::Path, _>(p_u64::<u8>(in_u64[0]))?,
                    live(p_u64::<u8>(in_u64[1]))?,
                )
            };
            let is_par = (c & (1 << 9)) != 0;
            let bb = f64::from_bits(in_u64[8]);
            let rows = if is_par {
                let base_rows = op.parent().and_then(|rel| rel.cheapest_total_path()).map_or(0.0, |p| p.rows());
                jr.rows() / (base_rows / op.rows().max(1.0)).max(1.0)
            } else {
                jr.rows()
            };
            let dup = |p: u64| -> Result<u64, SiftError> { if is_par { pg_copy_object(p_u64(p)) } else { Ok(p) } };
            let jt_raw = c & 0xff;
            make_join_path(
                jr,
                op,
                ip,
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
        }
        268 => {
            let or_par = p_u64::<u8>(join_host::structs::relation_paths(p_u64(a))?[1]);
            if let Some(pop) = client::list_ptrs(or_par.cast()).next() {
                let ip: *mut u8 = p_u64(in_u64[1]);
                let ip_ps = ((join_host::complex::tail::path_info(ip.cast())?[0] >> 11) & 1) != 0;
                let pip = if ip_ps {
                    ip
                } else {
                    (join_host::parallel_inner(unsafe {
                        PgRef::from_raw(p_u64(join_host::structs::relation_paths(p_u64(b))?[0]))
                    })?)
                    .cast()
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
