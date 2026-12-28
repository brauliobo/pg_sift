use sift_abi::PgNode;
#[cfg(feature = "host-pg")]
pub mod cover;
#[cfg(feature = "host-pg")]
pub mod window;
use crate::guard;
use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg, CSiftScopeSemi};
use crate::plan::consts::{OID_DATE, OID_TIMESTAMP};
use crate::plan::host::client;
use crate::plan::host::fields;
use crate::plan::pb::cost;
use crate::plan::scope::dim_compose::{scope_ec_equality, scope_unique_col};
use crate::plan::scope::keys_cube::keys::{
    any_sublink_lhs, key_bound, key_count_ok, pairs_attno, runtime_stable_expr,
};
use crate::plan::scope::match_driver::{
    sift_agg_scope_folded_semi, sift_agg_scope_match_two_paths, sift_agg_scope_pairs_joined,
    sift_agg_scope_pairs_ok, sift_agg_scope_rel_is_semi,
};
use crate::plan::scope::matching::pairs::{member_equality, plain_relation};
use crate::plan::scope::matching::{
    key_clause, only_varno, plain_rel_rte, plain_select, pred_exact,
};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, PgScopeHost, TryAuxCtx, bms_add, bms_copy, bms_del,
    bms_free, bms_intersect, bms_is_member, bms_is_subset, bms_next, bms_overlap, bms_singleton,
    bms_union, copy_obj, expr_eq, expr_type_mod_coll, init_aux_scope_plan, lappend, lappend_int,
    list_len, list_make1, list_member, list_nth, list_nth_oid, make_time_const, p2u,
    pg_alloc_typed, pg_free, pg_only_host, rel_at, rte_fetch, scope_pg_call, strip_relabel, tag,
    text_datum_to_string, u2p,
};
use crate::plan::scope::plan_driver::sift_agg_scope_compile_summary_rel;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_ok, index_col, opfamily};
use crate::plan::scope::route_plan::route_keys_eval;
use crate::plan::scope::union_probe::sift_agg_scope_match_union_probe;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::window::{
    classify_month_group, classify_period_interval_op, eval_range_bounds, normalize_interval,
    parse_time_grain, shift_ts_safe, time_type_ok, unwrap_date_cast_bound, unwrap_date_trunc_bound,
};
use sift_vec::scope_plan::cover_engine::{
    run_compile_member_cover, run_cover_semi, run_match_mat_cte, run_nested_arm, run_outer_join,
    run_topk_in_reach, semi_ok_check,
};
use sift_vec::scope_plan::periods_engine::{
    run_compile_periods, run_period_col, run_period_rel_rows, run_periods_begin, run_try_periods,
};
use sift_vec::scope_plan::rewrite_keyrels::run_try_key_rels;
const OID_INTERVAL: u32 = 1186;
use crate::plan::consts::{OID_DATERANGE, OID_JSONB, OID_TSRANGE, OID_TSTZRANGE};
const PG_CATALOG_NS: u32 = 11;
use crate::abi::consts::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE,
};
use crate::plan::consts::{F_ELEM_CONTAINED_BY_RANGE, F_RANGE_CONTAINS_ELEM};
const SCOPE_BOUND_UTC_ONLY: i32 = 0x100;
pub use sift_pg_core::sys::root::col::abi::PgInterval;
const ZERO_INTERVAL: PgInterval = PgInterval {
    time: 0,
    day: 0,
    month: 0,
};
#[inline]
pub fn is_int_type(t: u32) -> bool {
    t == 20 || t == 21 || t == 23
}
#[inline]
pub fn is_var_att(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    if t != 1 {
        return Ok(false);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok(v[0] as i32 == varno && v[1] as i16 == attno && v[2] == 0)
}
#[inline]
pub fn is_not_null(n: u64, varno: i32, attno: i16) -> Result<bool, SiftError> {
    if tag(n)? != 6 {
        return Ok(false);
    }
    let nt = nodes::nulltest_arg_fields(n)?;
    Ok(nt.1 == 1 && nt.2 == 0 && is_var_att(nt.0, varno, attno)?)
}
#[inline]
pub fn is_int_eq_op(op: u64) -> Result<bool, SiftError> {
    let o = nodes::op_expr_fields(op)?;
    if list_len(o.0)? != 2 {
        return Ok(false);
    }
    let l = list_nth(o.0, 0)?;
    let r = list_nth(o.0, 1)?;
    let lt = expr_type_mod_coll(l)?.0;
    let rt = expr_type_mod_coll(r)?.0;
    Ok(is_int_type(lt) && is_int_type(rt) && nodes::operator_strategy(o.1, 1976)? == 3)
}
pub fn eval_const_node(expr: u64, like: u64) -> Result<u64, SiftError> {
    Ok(cat::eval_const(expr as usize as *mut PgNode, like)?)
}
/* ---- Periods engine (`agg_plan_scope_a.c`) ---- */
fn periods_ext(
    tc: Option<&TryAuxCtx>,
    op: u32,
    a: *mut PgNode,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            100 => {
                if b != 0 && tag(b)? == 1 {
                    let p = a.cast::<CScopePlan>();
                    let tc_col = (*p).layout.time_col;
                    if index_col(p, u2p(b))? == tc_col {
                        out[0] = 1;
                    }
                }
            }
            101 => {
                let p = &*a.cast::<CScopePlan>();
                let pr_id = if p.period_rel.is_null() {
                    0
                } else {
                    scope_pg::relation_base(p.period_rel.cast())?.0
                };
                let psv_att = if p.period_shift_var.is_null() {
                    0
                } else {
                    scope_pg::variable((p.period_shift_var.cast_mut()) as usize as u64, 0)?[1]
                };
                out[0] = match c {
                    0 => pr_id,
                    1 => (p.root) as usize as u64,
                    _ => psv_att,
                };
                out[1] = match c {
                    0 => (p.period_or) as usize as u64,
                    1 => u64::from(p.spec.time_type),
                    _ => u64::from(p.period_shift_neg),
                };
                out[2] = if c == 0 {
                    p.spec.nperiods as u64
                } else {
                    (p.period_rel) as usize as u64
                };
                out[3] = if c == 0 {
                    u64::from(!p.leaf.is_null())
                        | ((p.ndim_rels as u16 as u64) << 8)
                        | ((p.layout.time_col as u16 as u64) << 24)
                } else {
                    0
                };
            }
            102 => {
                let p = &*a.cast::<CScopePlan>();
                out[0] = match c {
                    0 => (p.lo_exprs) as usize as u64,
                    1 => (p.period_exprs) as usize as u64,
                    _ => scope_pg::relation_base(p.fact.cast())?.1,
                };
                if c == 0 {
                    out[1] = (p.hi_exprs) as usize as u64;
                    out[2] = (p.lo_strats) as usize as u64;
                    out[3] = (p.hi_strats) as usize as u64;
                }
            }
            103 => {
                let p = &mut *a.cast::<CScopePlan>();
                p.lo_exprs = u2p(in_u64[0]);
                p.hi_exprs = u2p(in_u64[1]);
                p.lo_strats = u2p(in_u64[2]);
                p.hi_strats = u2p(in_u64[3]);
            }
            104 => {
                let p = &mut *a.cast::<CScopePlan>();
                p.spec.period_labels = u2p(b);
                p.spec.nperiods = c;
                p.spec.nlabels = in_i32[0];
                p.spec.grouped_const = true;
            }
            105 => {
                let p = &mut *a.cast::<CScopePlan>();
                let nl = lappend((p.period_exprs) as usize as u64, b)?;
                p.period_exprs = u2p(nl);
                out[0] = (list_len(nl)? - 1) as u64;
            }
            106 => {
                (*a.cast::<CScopePlan>()).period_or = u2p(b);
            }
            107 => {
                let relid = scope_pg::relation_base(b as usize as *mut PgNode)?.0 as u32;
                let rte = rte_fetch(a, relid)?.cast::<PgNode>();
                let r0 = scope_pg::range_entry(rte.cast())?;
                let k = r0.0 & 0xF;
                let body = if k == 3 {
                    cost::cte_root_rs(a.cast(), rte)
                } else {
                    ptr::null_mut()
                };
                out[0] = (if k == 1 || k == 3 { k } else { 0 }) | (r0.0 & !0xFu64);
                out[1] = if k == 1 { r0.1 } else { 0 };
                out[2] = if body.is_null() {
                    0
                } else {
                    client::fd_get(body.cast(), fields::FD_PLANNERINFO_PARSE)
                };
            }
            108 => {
                let p = &*a.cast::<CScopePlan>();
                let pr_id = scope_pg::relation_base(p.period_rel.cast())?.0;
                let f_ji = scope_pg::relation_shape(p.fact.cast())?.2;
                let nji = list_len(f_ji)?;
                let (mut quals, mut ok) = (0u64, true);
                for i in 0..nji {
                    let ri = list_nth(f_ji, i)?;
                    let rinfo = nodes::restrict_info_fields(ri)?;
                    if bms_is_member(pr_id as i32, rinfo.2)? {
                        let mr = cat::cat_ap_var_mut_cb(
                            rinfo.0,
                            3,
                            pr_id,
                            0,
                            ptr::null_mut(),
                            b,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                        )?;
                        if mr.1 == 0 {
                            ok = false;
                        }
                        quals = lappend(quals, mr.0)?;
                    }
                }
                out[0] = u64::from(ok);
                out[1] = quals;
            }
            109 => {
                out[0] = u64::from(compile_window_qual(a.cast(), u2p(b))?);
            }
            110 => {
                let tt = c as u32;
                out[0] = make_time_const(tt, (a as usize as u64) as i64)?;
                out[1] = make_time_const(tt, b as i64)?;
            }
            111 => {
                let p = &mut *a.cast::<CScopePlan>();
                let n = c.max(0) as usize;
                let arr = pg_alloc_typed::<PgInterval>(n, false)?;
                let sl = guard::opt_slice_mut(arr, n);
                for i in 0..n {
                    sl[i] = PgInterval {
                        time: in_u64[i] as i64,
                        day: in_i32[i * 2 + 1],
                        month: in_i32[i * 2],
                    };
                }
                p.spec.period_shift = arr.cast();
                p.spec.has_period_shift = true;
                p.spec.month_shifted = true;
            }
            112 => {
                let cv = scope_pg::constant((a) as usize as u64, 0)?[2];
                let r = cat::tail::copy_interval(cv)?;
                if r.0 != 0 {
                    out[0] = 1;
                    out[1] = r.1;
                    out[2] = r.2;
                }
            }
            113 => {
                let cv = scope_pg::constant((a) as usize as u64, 0)?[2];
                let sp = cat::tail::text_cstring(cv)?;
                let r = cat::tail::parse_date(sp)?;
                pg_free(sp)?;
                if r.0 != 0 {
                    out[0] = cat::make_const(u64::from(OID_DATE), 0, 4, r.1, 1, u64::MAX)? as usize
                        as u64;
                }
            }
            114 => {
                let ts = in_u64[0] as i64;
                if shift_ts_safe(ts, in_i32[0], in_i32[1], in_u64[1] as i64).is_some() {
                    let r = cat::tail::timestamp_plus_interval(
                        ts as u64,
                        in_i32[0] as i64 as u64,
                        in_i32[1] as i64 as u64,
                        in_u64[1],
                    )?;
                    let target_ty = in_i32[2] as u32;
                    out[0] = if target_ty == OID_DATE {
                        cat::make_const(u64::from(OID_DATE), 0, 4, r.1, 1, u64::MAX)? as usize
                            as u64
                    } else {
                        cat::make_const(u64::from(OID_TIMESTAMP), 0, 8, r.0, 1, u64::MAX)? as usize
                            as u64
                    };
                }
            }
            115 => {
                out[0] = cat::null_const((a) as usize as u64, u64::MAX, b)?;
            }
            116 => {
                let ca = scope_pg::constant((a) as usize as u64, 0)?;
                let cb = scope_pg::constant(b, 0)?;
                out[0] = if ca[1] as u32 == OID_JSONB {
                    cat::tail::jsonb_equal(ca[2], cb[2])?
                } else {
                    let byval = ca[3] & 1;
                    let len = (ca[3] >> 16) as u16 as i16 as i64 as u64;
                    cat::tail::image_equal(ca[2], cb[2], byval, len)?
                };
            }
            117 => {
                let p = &*a.cast::<CScopePlan>();
                let vrow = (in_i32[0] as u32 as u64) | ((in_i32[1] as u32 as u64) << 32);
                let pr_id = if p.period_rel.is_null() {
                    0
                } else {
                    scope_pg::relation_base(p.period_rel.cast())?.0
                };
                let copied = copy_obj(b)?;
                let mr = cat::cat_ap_var_mut_cb(
                    copied,
                    4,
                    pr_id,
                    0,
                    ptr::null_mut(),
                    vrow,
                    in_u64.as_ptr().cast_mut().cast(),
                    in_u64.as_ptr().wrapping_add(c as usize).cast_mut().cast(),
                    c as u64,
                )?;
                let subst = mr.0 as usize as *mut PgNode;
                if mr.1 != 0
                    && !subst.is_null()
                    && nodes::volatile(subst)? == 0
                    && nodes::subplans(subst)? == 0
                    && nodes::has_param(subst.cast())? == 0
                    && nodes::planned_raises(p.root.cast(), subst.cast())? == 0
                {
                    let folded = (nodes::eval_const(subst)?) as usize as u64;
                    out[0] = if tag(folded)? == 2 {
                        folded
                    } else {
                        eval_const_node(folded, folded)?
                    };
                }
            }
            118 => {
                if let Some(tc) = tc {
                    let mut p =
                        init_aux_scope_plan(tc, in_i32[0], in_i32[1], outer_join(tc.root)?)?;
                    p.period_rel = a.cast();
                    let pairs_ji = if p.pairs.is_null() {
                        0
                    } else {
                        scope_pg::relation_shape(p.pairs.cast())?.2
                    };
                    let fact_ji = if p.fact.is_null() {
                        0
                    } else {
                        scope_pg::relation_shape(p.fact.cast())?.2
                    };
                    if !p.fact.is_null()
                        && !p.pairs.is_null()
                        && pairs_ji == 0
                        && fact_ok(tc.root, p.fact.cast())?
                        && sift_agg_scope_pairs_ok(&mut p)
                        && sift_agg_scope_pairs_joined(&mut p)
                        && !p.outer
                        && fact_ji != 0
                    {
                        let v_id = scope_pg::relation_base(a)?.0 as i32;
                        let two = bms_add(bms_singleton(v_id)? as usize as u64, in_i32[0])?;
                        let mut joined = true;
                        for i in 0..list_len(fact_ji)? {
                            let ri = list_nth(fact_ji, i)?;
                            let req = nodes::restrict_info_fields(ri)?.2;
                            joined &= bms_is_subset(req, two)?;
                        }
                        if joined && sift_agg_scope_compile_summary_rel(&mut p, tc.extra, tc.out) {
                            add_path_parts(
                                list_make1(
                                    ((&raw const p).cast_mut().cast::<c_void>()) as usize as u64,
                                )?,
                                tc.input_rel,
                                tc.out,
                                tc.extra,
                            )?;
                            out[0] = 1;
                        }
                    }
                }
            }
            119 => {
                let cv = scope_pg::constant((a) as usize as u64, 0)?[2];
                let s = text_datum_to_string(cv)?;
                out[0] = s.len() as u64;
                if s.len() <= io_u8.len() {
                    io_u8[..s.len()].copy_from_slice(s.as_bytes());
                }
            }
            120 => {
                (*a.cast::<CScopePlan>()).spec.time_type = b as u32;
            }
            121 => {
                out[0] = 0;
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn period_col(p: *mut CScopePlan, n: *const PgNode) -> Result<i32, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| {
        periods_ext(None, op, a as usize as *mut PgNode, b, c, iu, ii, ib)
    });
    run_period_col(&h, p2u(p), p2u(n))
}
pub fn periods_begin(p: *mut CScopePlan) -> Result<(), SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| {
        periods_ext(None, op, a as usize as *mut PgNode, b, c, iu, ii, ib)
    });
    run_periods_begin(&h, p2u(p))
}
pub fn period_rel_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const PgNode,
) -> Result<u64, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| {
        periods_ext(None, op, a as usize as *mut PgNode, b, c, iu, ii, ib)
    });
    run_period_rel_rows(&h, (root) as usize as u64, (rel.cast_mut()) as usize as u64)
}
pub fn compile_periods(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| {
        periods_ext(None, op, a as usize as *mut PgNode, b, c, iu, ii, ib)
    });
    run_compile_periods(&h, p2u(p))
}
pub fn try_periods(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    let (rels, folded) = unsafe { (((*tc.semi).rels) as usize as u64, (*tc.semi).folded) };
    let _ext = PgScopeHost::bind(|op, a, b, c, iu, ii, ib| {
        periods_ext(Some(tc), op, a as usize as *mut PgNode, b, c, iu, ii, ib)
    });
    let h = PgScopeHost::new(&_ext);
    run_try_periods(&h, p2u(tc.root), rels, folded)
}
pub unsafe extern "C" fn sift_agg_scope_period_col(p: *mut CScopePlan, n: *const c_void) -> c_int {
    unsafe { scope_pg_call(0, || period_col(p, n.cast())) }
}
/* ---- Key-rels engine (`agg_plan_scope_a.c`) ---- */
fn key_side_out_walk(root: u64, rels: u64, grp_exprs: u64, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 21 {
        let ar = nodes::aggref_args_fields(n as usize as *mut PgNode)?;
        let a_args = nodes::varnos(ptr::null_mut(), ar.0)?;
        let bad = bms_overlap(rels, a_args)?
            || (ar.1 != 0 && bms_overlap(rels, nodes::varnos(ptr::null_mut(), ar.1)?)?);
        if bad {
            return Ok(true);
        }
        if (ar.3 & 3) != 0 {
            let kids = cat::walk_expr_children(n)?;
            for i in 0..list_len(kids)? {
                let ch = list_nth(kids, i)?;
                if bms_overlap(rels, nodes::varnos(ptr::null_mut(), ch)?)? {
                    return Ok(true);
                }
            }
        }
        return Ok(false);
    }
    let vnos = nodes::varnos(root as usize as *mut PgNode, n)?;
    let ov = bms_overlap(vnos, rels)?;
    let sub = ov && bms_is_subset(vnos, rels)?;
    bms_free(vnos)?;
    if sub && t != 28 && t != 29 && t != 49 {
        let ok = list_member(grp_exprs, n)? && nodes::node_quiet(n)? != 0;
        return Ok(!ok);
    }
    if t == 1 && bms_is_member(scope_pg::variable(n, 0)?[0] as i32, rels)? {
        return Ok(true);
    }
    let kids = cat::walk_expr_children(n)?;
    for i in 0..list_len(kids)? {
        if key_side_out_walk(root, rels, grp_exprs, list_nth(kids, i)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn try_key_rels(
    scope: *const PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out_rel: *mut PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let all_base = scope_pg::planner_query(root.cast())?.1;
    let in_relids = scope_pg::relation_shape(input_rel.cast())?.1;
    let rels = bms_intersect(in_relids, all_base)?;
    let having = nodes::grouppathextradata_havingqual(extra.cast())?;
    let _ext = PgScopeHost::bind(|op, a, b, c, in_u64, in_i32, _| {
        let mut res = [0u64; 4];
        match op {
            200 => {
                let rel = rel_at(a as usize as *mut PgNode, c)?;
                let mut ok = !rel.is_null()
                    && plain_relation(u2p(a), rel.cast())?
                    && scope_pg::relation_shape(rel)?.3 != 0
                    && nodes::rel_security_ok(a as usize as *mut PgNode, rel)? != 0;
                if ok {
                    let br = scope_pg::relation_base(rel)?.1;
                    for i in 0..list_len(br)? {
                        let cl = nodes::restrict_info_fields(list_nth(br, i)?)?.0 as usize
                            as *mut PgNode;
                        if nodes::volatile(cl)? != 0 || nodes::subplans(cl)? != 0 {
                            ok = false;
                            break;
                        }
                    }
                }
                res[0] = u64::from(ok);
            }
            201 => {
                res[0] = u64::from(if c == 0 {
                    scope_ec_equality(a, b as u32)?
                } else {
                    let r = rel_at(a as usize as *mut PgNode, in_i32[0])?;
                    !r.is_null() && scope_unique_col(r, in_i32[1] as i16, b)?
                });
            }
            202 => {
                let grps = in_u64[2];
                let out_tgt = scope_pg::relation_paths(in_u64[0] as usize as *mut PgNode)?.0;
                let out_exprs = nodes::pathtarget_exprs(out_tgt)?;
                let mut bad = key_side_out_walk(a, b, grps, out_exprs)?;
                if !bad && in_u64[1] != 0 {
                    bad = key_side_out_walk(a, b, grps, in_u64[1])?;
                }
                if !bad {
                    for i in 0..list_len(grps)? {
                        if key_side_out_walk(a, b, grps, list_nth(grps, i)?)? {
                            bad = true;
                            break;
                        }
                    }
                }
                res[0] = u64::from(!bad);
            }
            203 => {
                let fact = rel_at(root.cast(), c)?;
                if b == 0 {
                    res[0] = u64::from(
                        !fact.is_null()
                            && fact_ok(root, fact.cast())?
                            && scope_pg::relation_shape(fact)?.2 == 0,
                    );
                } else if b == 1 {
                    let mut p: CScopePlan = unsafe { MaybeUninit::zeroed().assume_init() };
                    p.scope = scope.cast();
                    p.root = root;
                    p.fact = fact.cast();
                    p.pairs = rel_at(root.cast(), in_i32[0])?.cast();
                    res[0] = u64::from(
                        !p.pairs.is_null()
                            && scope_pg::relation_shape(p.pairs.cast())?.2 == 0
                            && unsafe { sift_agg_scope_pairs_ok(&mut p) }
                            && unsafe { sift_agg_scope_pairs_joined(&mut p) },
                    );
                } else {
                    let krels = in_u64[0] as usize as *mut PgNode;
                    let pcol = in_u64[1] as usize as *mut PgNode;
                    let rvar = in_u64[2];
                    let mut p: CScopePlan = unsafe { MaybeUninit::zeroed().assume_init() };
                    p.scope = scope.cast();
                    p.root = root;
                    p.fact = fact.cast();
                    p.pairs = rel_at(root.cast(), in_i32[0])?.cast();
                    p.key_rel_group_exprs = u2p(in_u64[3]);
                    let rv0 = scope_pg::variable(rvar, 0)?;
                    let rv1 = scope_pg::variable(rvar, 1)?;
                    let krel = if scope_pg::bms_membership(krels.cast()) == 1 {
                        rel_at(root.cast(), rv0[0] as i32)?
                    } else {
                        cat::join_rel(root.cast(), krels)?
                    };
                    if unsafe { sift_agg_scope_pairs_ok(&mut p) }
                        && unsafe { sift_agg_scope_pairs_joined(&mut p) }
                        && !krel.is_null()
                        && scope_pg::relation_shape(krel)?.3 != 0
                    {
                        let pt = cat::empty_target()?;
                        let mv = cat::make_var(rv0[0], rv1[0], rv1[1], rv1[2], rv0[1])?;
                        let _ = cat::add_column(pt, mv)?;
                        for i in 0..list_len((p.key_rel_group_exprs) as usize as u64)? {
                            let ge =
                                copy_obj(list_nth((p.key_rel_group_exprs) as usize as u64, i)?)?
                                    as usize as *mut PgNode;
                            let _ = cat::add_column(pt, ge)?;
                        }
                        let _ = cat::cost_target(root.cast(), pt)?;
                        let kcheapest = scope_pg::relation_shape(krel)?.3;
                        p.key_path = cat::project_path(root.cast(), krel, kcheapest, pt)?.cast();
                        if unsafe { sift_agg_scope_compile_summary_rel(&mut p, extra, out_rel) } {
                            let keys_listed = p.spec.key_given && p.spec.key_array;
                            p.spec.key_rel = true;
                            let ok = sift_vec::scope_plan::rewrite_keyrels::side_keys_scope_ok(
                                sift_vec::scope_plan::rewrite_keyrels::SideKeysScopeOkArgs {
                                    pairs_att_matches: pairs_attno(&p, pcol)? == p.leg.key,
                                    root_type: rv1[0] as u32,
                                    key_type: p.spec.key_type,
                                    semi: p.semi,
                                    once: p.once,
                                    by_month: p.spec.by_month,
                                    by_key: p.spec.by_key,
                                    nkey_rel_groups: p.spec.nkey_rel_groups,
                                    keys_listed,
                                    key_count_ok: key_count_ok(&p, 1)?,
                                },
                            );
                            if ok {
                                add_path_parts(
                                    list_make1(
                                        ((&raw const p).cast_mut().cast::<c_void>()) as usize
                                            as u64,
                                    )?,
                                    input_rel,
                                    out_rel,
                                    extra,
                                )?;
                                res[0] = 1;
                            }
                        }
                    }
                }
            }
            204 => {
                let p_parse = scope_pg::planner_query(a as usize as *mut PgNode)?.0;
                let tlist = scope_pg::query_shape(p_parse)?[3];
                let gc = (scope_pg::planner_query(a as usize as *mut PgNode)?.2) as usize as u64;
                let mut l = 0u64;
                for i in 0..list_len(gc)? {
                    let sgc = list_nth(gc, i)?;
                    let e = cat::sort_expression(sgc, tlist)?;
                    l = lappend(l, e as usize as u64)?;
                }
                res[0] = l;
            }
            _ => {}
        }
        Ok(res)
    });
    let h = PgScopeHost::new(&_ext);
    run_try_key_rels(&h, p2u(root), rels, p2u(out_rel), having)
}
pub use crate::plan::scope::periods::cover::*;
pub use crate::plan::scope::periods::window::*;
