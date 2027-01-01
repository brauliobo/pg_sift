use crate::abi::consts::DATEVAL_NOEND;
use crate::pg::planner_node;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::host::pg::RelationPaths;
use crate::plan::join::pg::{OID_DATE, list_append, p_u64, pc_u64, u64_p};
use crate::plan::join::search::HOST;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::{dim_guard, dim_guard_tree};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggExt;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
use sift_planner::join::order_plan::{TdClassifyAboveJoinArgs, td_classify_above_join, td_schedule_dims};
use sift_planner::join::pair_period::plan_bounds_range;
const BT_EQ: i64 = 3;
fn mk_cmp(ty: u32, strategy: i32, a: PgRef<'_, sys::Node>, b: PgRef<'_, sys::Node>) -> Result<u64, SiftError> {
    let opf = join_host::complex::type_cache(u64::from(ty))?.0;
    let opno = crate::plan::host::pg::family_member(opf, u64::from(ty), u64::from(ty), strategy as i64)?;
    let ca = crate::plan::host::pg::ast_copy(a.as_ptr().cast())?.cast::<u8>();
    let cb = crate::plan::host::pg::ast_copy(b.as_ptr().cast())?.cast::<u8>();
    join_host::complex::boolean_operator(opno, ca.cast(), cb.cast()).map(|out| u64_p(out[0]))
}
fn mk_range_call<'pg>(
    ctor: u32,
    range: u32,
    lo: PgRef<'pg, sys::Node>,
    hi: PgRef<'pg, sys::Node>,
    flags: &[u8],
) -> Result<PgRef<'pg, sys::Node>, SiftError> {
    join_host::text_datum(
        u64::from(ctor),
        u64::from(range),
        crate::pg::opt_abi(Some(lo)),
        crate::pg::opt_abi(Some(hi)),
        flags.as_ptr().cast_mut().cast(),
    )
    .and_then(|out| unsafe { sift_pg_base::pg::planner::live(out[0]) })
}
fn mk_date<'pg>(d: i32) -> Result<PgRef<'pg, PgNode>, SiftError> {
    join_host::make_const(u64::from(OID_DATE), 4, d as i64 as u64, 1)
        .and_then(|out| unsafe { PgRef::from_raw(out[0]) }.ok_or_else(|| SiftError::invariant("missing date constant")))
}
pub(crate) fn build_bounds_range_ast<'pg>(
    lo_of: PgRef<'pg, sys::Node>,
    hi_of: PgRef<'pg, sys::Node>,
    ty: u32,
    range_oid: u32,
    ctor: u32,
    lo_inc: bool,
    hi_inc: bool,
) -> Result<PgRef<'pg, sys::Node>, SiftError> {
    let plan = plan_bounds_range(ty, lo_inc, hi_inc);
    let mut upper = crate::plan::host::pg::ast_copy(hi_of.as_ptr().cast())?;
    if plan.int_max_nullif_width != 0 {
        let max_val: i64 = if plan.int_max_nullif_width == 4 { i64::from(i32::MAX) } else { i64::MAX };
        let cmax = join_host::make_const(u64::from(ty), plan.int_max_nullif_width as u64, max_val as u64, 1)?[0];
        let opf = join_host::complex::type_cache(u64::from(ty))?.0;
        let opno = crate::plan::host::pg::family_member(opf, u64::from(ty), u64::from(ty), (BT_EQ as u64) as i64)?;
        upper = join_host::complex::null_if_expression(opno, upper.cast(), cmax, u64::from(ty))?.cast();
    }
    let mut arms: Vec<*mut PgNode> = Vec::with_capacity(7);
    let defres = crate::plan::host::pg::null_const(u64::from(range_oid), -1, 0)?;
    arms.push(defres.cast());
    unsafe {
        if plan.need_date_lo_arm {
            let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
            let dlast = mk_date(plan.date_last_finite_day)?;
            let dr = sift_pg_base::pg::planner::live(dlast.as_ptr())?;
            let c2 = mk_cmp(OID_DATE, BT_EQ as i32, lo_of, dr)?;
            let cond = crate::plan::host::pg::ast_make_and(join_host::complex::make_list(&[c1, c2])?[0])?;
            let res = if plan.date_lo_unbounded {
                let d1 = mk_date(DATEVAL_NOEND)?;
                let d2 = mk_date(DATEVAL_NOEND)?;
                mk_range_call(
                    ctor,
                    range_oid,
                    sift_pg_base::pg::planner::live(d1.as_ptr())?,
                    sift_pg_base::pg::planner::live(d2.as_ptr())?,
                    b"[]\0",
                )?
                .as_ptr()
                .cast()
            } else {
                crate::plan::host::pg::null_const(u64::from(range_oid), -1, 0)?.cast()
            };
            arms.push(cond.cast());
            arms.push(res);
        }
        if plan.need_date_hi_arm {
            let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
            let dlast = mk_date(plan.date_last_finite_day)?;
            let dr = sift_pg_base::pg::planner::live(dlast.as_ptr())?;
            let c2 = mk_cmp(OID_DATE, BT_EQ as i32, hi_of, dr)?;
            let cond = crate::plan::host::pg::ast_make_and(join_host::complex::make_list(&[c1, c2])?[0])?;
            let clo = crate::plan::host::pg::ast_copy(lo_of.as_ptr().cast())?;
            let dend = mk_date(DATEVAL_NOEND)?;
            let res = mk_range_call(
                ctor,
                range_oid,
                sift_pg_base::pg::planner::live(clo)?,
                sift_pg_base::pg::planner::live(dend.as_ptr())?,
                &plan.date_hi_flags,
            )?
            .as_ptr()
            .cast();
            arms.push(cond.cast());
            arms.push(res);
        }
        let cond = p_u64::<u8>(mk_cmp(ty, plan.cmp_strategy, lo_of, hi_of)?);
        let clo = crate::plan::host::pg::ast_copy(lo_of.as_ptr().cast())?;
        let res = mk_range_call(
            ctor,
            range_oid,
            sift_pg_base::pg::planner::live(clo)?,
            sift_pg_base::pg::planner::live(upper)?,
            &plan.flags,
        )?
        .as_ptr()
        .cast();
        arms.push(cond.cast());
        arms.push(res);
    }
    join_host::complex::build_expr(u64::from(range_oid), None, 1, &arms)
        .and_then(|out| unsafe { sift_pg_base::pg::planner::live(out[0]) })
}
fn setop_is_union_all(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = join_host::jpg_node_tag(p_u64(n))? as u32;
    if tag == 34 {
        return Ok(true);
    }
    if tag == 35 {
        let s = join_host::structs::set_operation(planner_node(&crate::pg::node_ptr(n)))?;
        return Ok(s[0] != 0 && setop_is_union_all(s[1])? && setop_is_union_all(s[2])?);
    }
    Ok(false)
}
fn nonjunk_tle_nth(
    tlist: PgListRef<'_, sys::Node>,
    nth: i32,
) -> Result<Option<PgRef<'_, sys::TargetEntry>>, SiftError> {
    let mut k = 0;
    for tle in tlist.of::<sys::TargetEntry>() {
        if join_host::structs::target(Some(tle))?[2] == 0 {
            k += 1;
            if k == nth {
                return Ok(Some(tle));
            }
        }
    }
    Ok(None)
}
fn pk_lead_matches_expr(
    pathkeys: PgListRef<'_, sift_pg_sys::pg::Node>,
    expr: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<bool, SiftError> {
    let Some(expr) = expr else {
        return Ok(false);
    };
    let Some(pk) = pathkeys.iter().flatten().next() else {
        return Ok(false);
    };
    let ec = join_host::pathkey_pk_eclass(pk.as_ptr().cast())?;
    if ec.is_null() {
        return Ok(true);
    }
    let eci = join_host::structs::equivalence(planner_node(&ec))?;
    if (eci[0] & 1) != 0 {
        return Ok(true);
    }
    for em in client::list_ptrs(p_u64(eci[1])) {
        if join_host::equal(p_u64(join_host::structs::member(planner_node(&em))?[0]), expr.as_ptr().cast())? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn td_upper_useful_paths(
    planner: PgRef<'_, sys::PlannerInfo>,
    output: PgRef<'_, sys::RelOptInfo>,
) -> Result<u64, SiftError> {
    let lists = RelationPaths::new(output);
    let gp = u64_p(super::super::choices::list(planner, &lists, super::super::choices::Purpose::Guard)?.as_ptr());
    let r0 = join_host::structs::planner(Some(planner))?;
    let q0 = join_host::structs::query_flags(r0[0])?;
    let q1 = join_host::structs::query_clauses(r0[0])?;
    let q2 = join_host::structs::query_limits(r0[0])?;
    let tf = f64::from_bits(join_host::structs::planner_costs(Some(planner))?[0]);
    let up_par = join_host::structs::relation_paths(Some(output))?[1];
    if (client::list_length(p_u64::<sift_abi::PgList>(gp)) as usize) <= 1
        || q1[0] != 0
        || q1[2] != 0
        || ((q0[0] >> 9) & 1) != 0
        || q2[1] != 0
        || tf > 0.0
        || up_par != 0
    {
        return Ok(gp);
    }
    let mut want_col = 0i32;
    let mut pr: *mut u8 = p_u64(r0[1]);
    while !pr.is_null() {
        let pr0 = join_host::structs::planner(planner_node(&pr.cast()))?;
        let pq = pr0[0];
        let pq0 = join_host::structs::query_flags(pq)?;
        let pq1 = join_host::structs::query_clauses(pq)?;
        let pq2 = join_host::structs::query_limits(pq)?;
        let pq3_ptr = crate::pg::node_ptr(pq);
        let pq3 = join_host::structs::query_tree(crate::pg::planner_node(&pq3_ptr));
        let ptf = f64::from_bits(join_host::structs::planner_costs(planner_node(&pr.cast()))?[0]);
        if pq1[1] != 0 || pq1[3] != 0 || pq1[2] != 0 || ((pq0[0] >> 9) & 1) != 0 || pq2[1] != 0 || ptf > 0.0 {
            return Ok(gp);
        }
        if pq2[3] != 0 {
            if !setop_is_union_all(pq2[3])? || (pq0[3] != 0 && pq3[1].is_some()) {
                return Ok(gp);
            }
            if pq1[0] != 0 {
                if pr0[1] != 0 {
                    return Ok(gp);
                }
                let sgc = client::list_node(p_u64(pq1[0]), 0);
                let sgc_ref = crate::plan::host::rewrite::sort_group_fields(planner_node(&sgc))[0];
                let mut k = 0i32;
                for tle in client::list_ptrs(p_u64(pq0[2])) {
                    let ti = join_host::structs::target(planner_node(&tle))?;
                    if ti[2] == 0 {
                        k += 1;
                    }
                    if ti[3] == sgc_ref {
                        if ti[2] != 0 {
                            return Ok(gp);
                        }
                        want_col = k;
                        break;
                    }
                }
                if want_col <= 0 {
                    return Ok(gp);
                }
                break;
            }
            pr = p_u64(pr0[1]);
            continue;
        }
        if pr0[1] != 0
            || ((pq0[0] >> 8) & 1) != 0
            || pq0[3] == 0
            || (client::list_length(pq3[1].as_ptr().cast()) as usize) != 1
            || (join_host::jpg_node_tag(client::list_node(pq3[1].as_ptr().cast(), 0))? as u32) != 34
        {
            return Ok(gp);
        }
        if pq1[0] != 0 {
            let sgc = client::list_node(p_u64(pq1[0]), 0);
            let tle = crate::plan::host::pg::sort_tle(sgc.cast(), crate::pg::node_ptr(pq0[2]))?;
            let rti = join_host::rangetblref_rtindex(client::list_node(pq3[1].as_ptr().cast(), 0))? as u32;
            if tle.is_null() {
                return Ok(gp);
            }
            let te_expr = p_u64::<u8>(join_host::structs::target(planner_node(&tle))?[0]);
            if (join_host::jpg_node_tag(te_expr.cast())? as u32) != 1 {
                return Ok(gp);
            }
            let vi = join_host::structs::variable(planner_node(&te_expr.cast()))?;
            let varno = vi[0] as u32;
            let varattno = (vi[0] >> 32) as i32;
            if varno != rti || varattno < 1 {
                return Ok(gp);
            }
            want_col = varattno;
        }
        break;
    }
    let gp_list = p_u64::<c_void>(gp);
    let mut cheapest = ptr::null_mut::<PgNode>();
    for p in client::list_ptrs(gp_list.cast()) {
        if cheapest.is_null() || (join_host::compare_paths(p.cast(), cheapest.cast(), 0, &[])?[0] as i64) < 0 {
            cheapest = p;
        }
    }
    if cheapest.is_null() {
        return Ok(gp);
    }
    let mut ctle_expr = ptr::null_mut::<c_void>();
    if want_col > 0 {
        let ctle = nonjunk_tle_nth(unsafe { PgListRef::from_raw(p_u64(q0[2])) }, want_col)?;
        if ctle.is_none() {
            return Ok(gp);
        }
        ctle_expr = p_u64(join_host::structs::target(ctle)?[0]);
    }
    let mut kept = 0u64;
    let ctle_ref = unsafe { PgRef::from_raw(ctle_expr.cast()) };
    for p in client::list_ptrs(gp_list.cast()) {
        let pk = unsafe {
            PgListRef::from_raw(p_u64(
                join_host::structs::tail::path_keys(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?[3],
            ))
        };
        if (join_host::compare_paths(p.cast(), cheapest.cast(), 0, &[])?[0] as i64) <= 0
            || (want_col > 0 && pk_lead_matches_expr(pk, ctle_ref)?)
        {
            kept = list_append(kept, u64_p(p))?;
        }
    }
    Ok(if kept != 0 { kept } else { gp })
}
pub(crate) fn handle_td_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            220 => {
                let td = &mut *p_u64::<CSiftAggExistsTestDim>(a);
                if c == 0 {
                    out[0] = u64_p(td.rte.array.cast_mut());
                    out[1] = u64::from(td.rte.r#fn);
                } else if c == 1 {
                    td.stage = b as i32;
                } else {
                    out[0] = u64_p(td.ri.cast_mut());
                    out[1] = u64_p(td.resid);
                    out[2] = u64_p(td.elem_quals);
                }
            }
            221 => {
                let fact = (&*pc_u64::<CSiftAggJoinShape>(b)).fact;
                let relid =
                    join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(fact.cast()))?[0] >> 32;
                let want = if c == 1 { "array" } else { "object" };
                out[0] = u64::from(crate::ile::jsonb::planned_expr_typeof_checked(
                    PgRef::from_raw(p_u64(a)),
                    PgRef::from_raw(fact.cast()),
                    relid as u32,
                    in_u64[0],
                    want,
                )?);
            }
            222 => {
                let jp = in_u64[0];
                let other: *mut u8 = p_u64(in_u64[1]);
                let co = in_u64[2];
                let jk = (c & 0xff) as u8;
                let keeps_td = (c & (1 << 8)) != 0;
                let keeps_other = (c & (1 << 9)) != 0;
                let td_outer = (c & (1 << 10)) != 0;
                let jd: u64 = if in_i32[0] >= 0 {
                    u64_p(
                        (&raw const (&*pc_u64::<CSiftAggJoinShape>(b)).dim[in_i32[0] as usize])
                            .cast_mut()
                            .cast::<c_void>(),
                    )
                } else {
                    0
                };
                let other_unparam = join_host::complex::tail::path_info(other.cast())?[3] == 0;
                let pne = other_unparam && dim_guard::join_dim_provably_non_empty(&HOST, a, jp, co)?;
                let (mut hof, mut scov, mut odne, mut mso, mut mhi) = (false, false, false, false, false);
                if jk == 1 {
                    let hp = join_host::structs::tail::hash_path(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(jp)))?;
                    hof = hp[1] != 0;
                    if td_outer && !keeps_td && !pne && !hof && jd != 0 {
                        scov = dim_guard_tree::shape_strict_clauses_cover(&HOST, a, jd, hp[0], true)?;
                    }
                    if !td_outer && !keeps_td && hof {
                        odne = other_unparam && dim_guard::dim_provably_non_empty(&HOST, a, co, true)?;
                    }
                } else if jk == 2 {
                    let mp =
                        join_host::structs::tail::merge_path(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(jp)))?;
                    mso = mp[1] != 0;
                    mhi = mp[2] != 0 && mp[0] != 0;
                    if !td_outer && !keeps_td && mhi && !pne && jd != 0 {
                        scov = dim_guard_tree::shape_strict_clauses_cover(&HOST, a, jd, mp[0], false)?;
                    }
                }
                let (mode, any_row) = td_classify_above_join(TdClassifyAboveJoinArgs {
                    join_kind: jk,
                    keeps_td_side: keeps_td,
                    keeps_other_side: keeps_other,
                    td_outer,
                    provably_non_empty: pne,
                    hash_outer_first: hof,
                    has_single_dim: jd != 0,
                    strict_clauses_cover: scov,
                    other_dim_non_empty: odne,
                    merge_sorts_outer: mso,
                    merge_has_innersort_and_clauses: mhi,
                });
                out[0] = u64::from(mode as u8);
                out[1] = u64::from(any_row);
            }
            223 => {
                let r0 = join_host::structs::planner(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?;
                let q0 = join_host::structs::query_flags(r0[0])?;
                let q1 = join_host::structs::query_clauses(r0[0])?;
                let q2 = join_host::structs::query_limits(r0[0])?;
                let tf = f64::from_bits(
                    join_host::structs::planner_costs(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?[0],
                );
                if c == 0 {
                    let o: *mut u8 = p_u64(in_u64[0]);
                    let no_lim = q2[1] == 0 && tf <= 0.0;
                    out[0] = u64::from(no_lim);
                    out[1] = if b != 0 && no_lim {
                        td_upper_useful_paths(
                            sift_pg_base::pg::planner::live(p_u64::<u8>(a))?,
                            sift_pg_base::pg::planner::live(p_u64::<u8>(b))?,
                        )?
                    } else {
                        0
                    };
                    let partial_paths = |rel: *mut u8| -> Result<u64, SiftError> {
                        if !rel.is_null()
                            && ((join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast()))?
                                [0]
                                >> 19)
                                & 1)
                                != 0
                        {
                            Ok(join_host::structs::relation_paths(sift_pg_base::pg::borrow::PgRef::from_raw(
                                rel.cast(),
                            ))?[1])
                        } else {
                            Ok(0)
                        }
                    };
                    out[2] = partial_paths(p_u64(b))?;
                    out[3] = partial_paths(o)?;
                } else {
                    out[0] = u64::from(r0[1] == 0 && q2[1] == 0 && tf <= 0.0);
                    out[1] = u64::from(
                        b != 0
                            && join_host::structs::relation_paths(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(b)))?
                                [1]
                                == 0
                            && q1[0] == 0
                            && q1[2] == 0
                            && ((q0[0] >> 9) & 1) == 0,
                    );
                    out[2] = if b != 0 {
                        join_host::structs::relation_paths(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(b)))?[0]
                    } else {
                        0
                    };
                }
            }
            224 => {
                let nmain = (a as usize).min(SIFT_STAR_MAX_DIMS);
                let nt = (b as usize).min(16);
                let mut after = [0u32; SIFT_STAR_MAX_DIMS];
                let mut pre = [0u32; 16];
                let mut has_post = [false; 16];
                for i in 0..nmain {
                    after[i] = in_u64[i] as u32;
                }
                for t in 0..nt {
                    pre[t] = in_u64[nmain + t] as u32;
                    has_post[t] = (in_u64[nmain + t] >> 32) != 0;
                }
                let mut order = [0i32; SIFT_STAR_MAX_DIMS];
                let mut pos = [0i32; SIFT_STAR_MAX_DIMS];
                let mut stages = [0i32; 16];
                let min_stage_opt = td_schedule_dims(
                    nmain,
                    &after[..nmain],
                    &pre[..nt],
                    &has_post[..nt],
                    &mut order[..nmain],
                    &mut pos[..nmain],
                    &mut stages[..nt],
                );
                let ok = min_stage_opt.is_some();
                let min_stage = min_stage_opt.unwrap_or(nmain as i32);
                out[0] = u64::from(ok);
                out[1] = min_stage as u64;
                let ob = SIFT_STAR_MAX_DIMS * 4;
                for (i, &v) in order.iter().enumerate() {
                    if (i + 1) * 4 <= io_u8.len() {
                        io_u8[i * 4..(i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
                    }
                }
                for (i, &v) in stages.iter().enumerate() {
                    let off = ob + i * 4;
                    if off + 4 <= io_u8.len() {
                        io_u8[off..off + 4].copy_from_slice(&v.to_ne_bytes());
                    }
                }
            }
            225 => {
                let sh = &mut *p_u64::<CSiftAggJoinShape>(a);
                if c == 0 {
                    sh.td_empty_none = in_u64[0] as u32;
                    sh.td_empty_any_row = in_u64[1] as u32;
                } else if c == 1 {
                    sh.td_split = false;
                    sh.td_bad = false;
                    sh.td_after = in_u64[0] as i32;
                    sh.td_empty_none = 0;
                    sh.td_empty_any_row = 0;
                } else if c == 2 {
                    sh.td_bad = true;
                } else {
                    let n = in_i32.len().min(SIFT_STAR_MAX_DIMS);
                    let orig = sh.dim;
                    for p in 0..n {
                        sh.dim[p] = orig[in_i32[p] as usize];
                    }
                    sh.td_after = in_u64[0] as i32;
                    sh.td_empty_none = in_u64[1] as u32;
                    sh.td_empty_any_row = in_u64[2] as u32;
                    sh.td_split = true;
                }
            }
            226 => {
                let x_ptr = p_u64::<u8>(
                    join_host::structs::tail::aggregate_plan(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?[3],
                );
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                if c == 0 {
                    out[0] = u64::from(sh.td_empty_none);
                    out[1] = u64::from(sh.td_empty_any_row);
                } else if !x_ptr.is_null() {
                    let x = &mut *x_ptr.cast::<CSiftAggExt>();
                    x.quals_first = false;
                    x.empty_reads = in_u64[0] as u32;
                    x.dim_empty_none = in_u64[1] as u32;
                    x.dim_null_skips_fact = in_u64[2] as u32;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
