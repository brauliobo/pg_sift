#![cfg(feature = "host-pg")]
use crate::hooks::sift_agg_forced;
use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::safety_pred::agg_query_aggs_may_raise;
use crate::ile::unique_key::sift_agg_unique_key;
use crate::plan::abi::rewrite::{
    CSiftAggKey, RELOPT_UPPER_REL, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, REWRITE_TAG_PARAM as TAG_PARAM,
    REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH, REWRITE_TAG_RELABEL as TAG_RELABEL,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_SUBPLAN as TAG_SUBPLAN,
    REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_PARAM_ROWS, SIFT_AGG_ROWS_ALL, TAG_COLLATE_EXPR,
    TAG_SUBQ_PATH,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, make_query_impl};
use crate::plan::bridge::pg::{
    bms_is_member, copy_object, expr_kids, expr_type_mod_coll, lappend, lcons, list_copy_head,
    list_len, list_make1, list_make1_oid, list_make2, list_make3, list_nth, list_to_vec,
    make_ands_explicit, make_int4_const, make_int8_const, make_null_test, make_opclause,
    make_tlist_entry, pg_equal, run_pg, tag_of,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::consts::F_COUNT_ANY;
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::host::snapshot;
use crate::plan::node::datum::sift_agg_key_generic;
use crate::plan::tail::order_paths::free_spec_pub;
use core::ffi::c_void;
use sift_abi::pg::{BOOLOID, INT8OID};
use sift_cost::plan_cost::{topk_limit_plus_offset, topk_path_force_skip};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
fn limit_plus_offset(q: u64, max_k: i64, with_ties: bool) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    let q2 = nodes::ordering(q);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(12)
        || b(4)
        || (!with_ties && !b(18))
        || q2[2] == 0
        || tag_of(q2[2]) != TAG_CONST
        || ((nodes::constant(q2[2])[2] >> 32) & 1) != 0
    {
        return Ok(0);
    }
    let limit = read::const_value(q2[2]) as i64;
    let mut offset = 0i64;
    if q2[3] != 0 {
        if tag_of(q2[3]) != TAG_CONST || ((nodes::constant(q2[3])[2] >> 32) & 1) != 0 {
            return Ok(0);
        }
        offset = read::const_value(q2[3]) as i64;
    }
    Ok(topk_limit_plus_offset(limit, offset, max_k))
}
fn not_given_walk(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_PARAM {
        return Ok(nodes::parameter(n)[0] != 0);
    }
    if t == TAG_VAR || t == TAG_SUBLINK || t == TAG_SUBPLAN {
        return Ok(true);
    }
    for k in expr_kids(n, false)? {
        if not_given_walk(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn given_count(n: u64) -> Result<bool, SiftError> {
    Ok(
        n == 0
            || tag_of(n) == TAG_CONST
            || (!not_given_walk(n)? && pg_try(55, &[n, 0, 0])?[0] == 0),
    )
}
pub fn rows_count_of_impl(q: u64) -> Result<u64, SiftError> {
    let f = nodes::query(q)[0];
    let q2 = nodes::ordering(q);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if !b(13) || b(12) || b(4) || !b(18) || q2[2] == 0 {
        return Ok(0);
    }
    let pair = list_make2(q2[2], q2[3])?;
    if !crate::ile::safety_pred::node_has_extern_param_impl(pair as *mut _)?
        || !given_count(q2[2])?
        || !given_count(q2[3])?
    {
        return Ok(0);
    }
    Ok(pair)
}
pub fn topk_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    if ((f >> 13) & 1) == 0 || ((f >> 3) & 1) != 0 {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().topk_k as i64;
    let k = limit_plus_offset(q, lim, false)?;
    Ok(if k == 0 && rows_count_of_impl(q)? != 0 {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}
pub fn rows_k_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    let k = if ((f >> 13) & 1) == 0 {
        0
    } else {
        limit_plus_offset(q, i64::from(SIFT_AGG_ROWS_ALL - 1), true)?
    };
    Ok(if k == 0 && rows_count_of_impl(q)? != 0 {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}
pub fn limit_of_impl(q: u64) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13)
        || b(3)
        || !b(9)
        || b(10)
        || b(11)
        || b(5)
        || b(8)
        || b(17)
        || invoke::call!(agg_query_aggs_may_raise, bool_ptr, q)? != 0
    {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().lock_k as i64;
    limit_plus_offset(q, lim, false)
}
pub fn order_items_impl(
    q: u64,
    clauses: u64,
    scan_tlist: u64,
    s: *mut CSiftAggSpec,
) -> Result<bool, SiftError> {
    unsafe {
        let max_items = snapshot::expression_limits().topk_items as i32;
        if list_len(clauses) > max_items {
            return Ok(false);
        }
        let tl = read::query_target_list(q);
        let stl = list_to_vec(scan_tlist)?;
        let sp = &mut *s;
        for sgc in list_to_vec(clauses)? {
            let e = pg_try(57, &[sgc, tl, 0, 0])?[0];
            let et = tag_of(e);
            let arg = if et == TAG_COLLATE_EXPR {
                nodes::arguments(e)[0]
            } else if et == TAG_RELABEL {
                nodes::relabel(e)[0]
            } else {
                0
            };
            let ce = if arg != 0 && expr_type_mod_coll(arg)?.0 == expr_type_mod_coll(e)?.0 {
                arg
            } else {
                e
            };
            let mut pos = -1i32;
            for (i, &te) in stl.iter().enumerate() {
                if pg_equal(read::tle_expr(te), ce)? {
                    pos = i as i32;
                    break;
                }
            }
            let sg = nodes::sort_group(sgc);
            let sortop = sg[2] as u32;
            if pos < 0 || sortop == 0 {
                return Ok(false);
            }
            if pos < sp.nkeys {
                let kp = sp.key.add(pos as usize);
                if invoke::call!(sift_agg_key_generic, bool_ptr_ptr, p2u(s), p2u(kp))? != 0 {
                    return Ok(false);
                }
            }
            let idx = sp.ntopk as usize;
            sp.topk_item[idx] = CSiftAggTopKItem {
                pos,
                sortop,
                collid: expr_type_mod_coll(e)?.2,
                nulls_first: (sg[3] & 1) != 0,
            };
            sp.ntopk += 1;
        }
        Ok(true)
    }
}
pub fn topk_paths_impl(root: u64, input_rel: u64, output_rel: u64) -> Result<(), SiftError> {
    unsafe {
        let parse = read::planner_parse(root);
        let k = topk_of_impl(parse)?;
        let target = nodes::upper_target(root, snapshot::planner_constants().ordered);
        let kind = ((nodes::relation(input_rel as *const _)[0] >> 16) & 0xFF) as u32;
        if k == 0 || target == 0 || kind != RELOPT_UPPER_REL {
            return Ok(());
        }
        let force = snapshot::planner_settings().flags & 2 != 0;
        let group_methods = snapshot::plan_methods().group as u64;
        let paths = list_to_vec(read::relopt_pathlist(input_rel))?;
        let mut cheapest = f64::MAX;
        if force {
            for &p in &paths {
                if tag_of(p) == TAG_CUSTOM_PATH {
                    let tc = f64::from_bits(read::path_total(p));
                    if tc < cheapest {
                        cheapest = tc;
                    }
                }
            }
        }
        let target_exprs = read::target_exprs(target);
        let sort_clause = read::query_sort_clause(parse);
        let sort_pks = read::planner_sort_keys(root);
        for &path in &paths {
            if tag_of(path) != TAG_CUSTOM_PATH {
                continue;
            }
            let p1 = nodes::path_cost(path as *const _);
            let tc = f64::from_bits(p1[2]);
            if topk_path_force_skip(force, tc, cheapest) {
                continue;
            }
            let p0 = nodes::path(path as *const _);
            let p2 = nodes::path_children(path as *const _);
            let pt_exprs = read::target_exprs(p0[2]);
            if p2[1] != group_methods || !pg_equal(pt_exprs, target_exprs)? {
                continue;
            }
            let s: *mut CSiftAggSpec = crate::ile::host_spec::spec_unpack_impl(
                list_nth(p2[2], 0)? as *mut _,
                core::ptr::null_mut(),
            )?
            .cast();
            let sp = &mut *s;
            let par_aware = ((p0[0] >> 16) & 1) != 0;
            let (pavgs, hnum) = (sift_agg_spec_path_avgs(s), sift_agg_has_numeric_paths(s));
            let mut top = 0u64;
            if sp.nsets == 0
                && sp.topk == 0
                && sp.nord == 0
                && sp.nparts == 0
                && !par_aware
                && pavgs == 0
                && !hnum
                && order_items_impl(parse, sort_clause, list_nth(p2[2], 1)?, s)?
            {
                sp.topk = k;
                sp.topk_count = u2p(rows_count_of_impl(parse)?);
                sp.having = list_nth(p2[2], 2)? != 0;
                top = pg_try(126, &[path, 0, 0, 7])?[0];
                set::path_parent(top, output_rel, target);
                let rows_in = f64::from_bits(p1[0]);
                let clamped = f64::from_bits(pg_try(103, &[rows_in.to_bits(), 0, 0, 3])?[0]);
                set::path_keys(top, sort_pks, clamped.min(f64::from(k)).to_bits());
                let new_tc = tc + sift_agg_forced(0.0001 * rows_in);
                set::path_cost(top, p1[1], new_tc.to_bits());
                let pk = crate::ile::host_spec::spec_pack_impl(s)? as u64;
                let priv_l = list_make3(pk, list_nth(p2[2], 1)?, list_nth(p2[2], 2)?)?;
                set::custom_private(top, priv_l);
            }
            free_spec_pub(s)?;
            if top != 0 {
                let _ = pg_try(103, &[output_rel, top, 0, 0])?;
            }
        }
        Ok(())
    }
}
fn constant_for(rel: u64, pk: u64, rti: u32) -> Result<bool, SiftError> {
    let ec = nodes::pathkey(pk)[3];
    let members = pg_try(124, &[ec, u64::from(rti)])?[0];
    let subroot = read::relopt_subroot(rel);
    let sub_tl = read::query_target_list(read::planner_parse(subroot));
    let sub_tl_len = list_len(sub_tl);
    for em in list_to_vec(members)? {
        let e = nodes::member(em);
        let x = pg_try(41, &[e[0], 0, 5])?[0];
        let xt = tag_of(x);
        if xt == TAG_CONST && bms_is_member(rti as i32, e[3])? {
            return Ok(true);
        }
        if xt == TAG_VAR {
            let v0 = nodes::var(x);
            let att = v0[1] as i64 as i32;
            if (v0[0] as u32) == rti && (v0[2] as u32) == 0 && att > 0 && att <= sub_tl_len {
                let te_e = read::tle_expr(list_nth(sub_tl, att - 1)?);
                if tag_of(pg_try(41, &[te_e, 0, 5])?[0]) == TAG_CONST {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn make_zero_or_one(is_zero: u64, loc: i32) -> Result<u64, SiftError> {
    let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())? as u64;
    let ce = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())? as u64;
    set::when_results(w, is_zero, make_int8_const(0)?);
    set::case_type(ce, u64::from(INT8OID), (loc as u32 as u64) << 32);
    set::case_args(ce, list_make1(w)?);
    set::case_results(ce, 0, make_int8_const(1)?);
    Ok(ce)
}
fn pg_hooks_ext(
    _op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 if b == 2 => {
            let mut sub = if tag_of(a) == TAG_SUBQ_PATH {
                nodes::path_children(a as *const _)[0]
            } else {
                0
            };
            if sub != 0 && tag_of(sub) == TAG_PROJ_PATH {
                sub = nodes::path_children(sub as *const _)[0];
            }
            let gm = snapshot::plan_methods().group as u64;
            out[0] = u64::from(
                sub != 0
                    && tag_of(sub) == TAG_CUSTOM_PATH
                    && nodes::path_children(sub as *const _)[1] == gm,
            );
            out[1] = read::path_keys(a);
        }
        8 => {
            let eo = nodes::operator(c);
            let key = CSiftAggKey {
                expr: u2p(b),
                opno: eo[0] as u32,
                collid: (eo[2] >> 32) as u32,
                null_safe: false,
            };
            out[0] = invoke::call!(
                sift_agg_unique_key,
                bool_u32_u32_int_int_ptr,
                a,
                1,
                1,
                0,
                p2u(&raw const key)
            )?;
        }
        9 => {
            let (cnt, eqc, ckey, prest, crest) = (
                in_u64[0],
                copy_object(in_u64[1])?,
                in_u64[2],
                in_u64[3],
                in_u64[4],
            );
            let e_args = read::op_args(eqc);
            let l = pg_try(41, &[list_nth(e_args, 0)?, 0, 5])?[0];
            let r = pg_try(41, &[list_nth(e_args, 1)?, 0, 5])?[0];
            let l_lvl = 1u64.wrapping_sub(nodes::var(l)[2] & 0xFFFF_FFFF);
            let r_lvl = 1u64.wrapping_sub(nodes::var(r)[2] & 0xFFFF_FFFF);
            set::var_level(l, l_lvl, read::var_location(l));
            set::var_level(r, r_lvl, read::var_location(r));
            let q0 = nodes::query(a);
            let q3 = nodes::dependencies(a);
            let q4 = nodes::statement(a);
            let can_set_tag = (q0[0] >> 21) & 1;
            let parents = make_query_impl(
                copy_object(q0[1])?,
                copy_object(q3[2])?,
                copy_object(read::from_list(q0[2]))?,
                make_ands_explicit(lcons(eqc, copy_object(prest)?)?)?,
                list_make1(make_tlist_entry(make_int4_const(1)?, 1, 0, false)?)?,
            )?;
            set::can_set_tag(parents, can_set_tag);
            let esl = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
            set::sublink_type(esl, 0);
            set::sublink_body(esl, parents, 0);
            set::sublink_location(esl, (-1i64) as u64);
            let cd = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())? as u64;
            let arg = make_tlist_entry(copy_object(ckey)?, 1, 0, false)?;
            let args = list_make1(arg)?;
            let ctype = (nodes::var(ckey)[2] >> 32) as u32;
            set::agg_function(cd, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            set::agg_types(
                cd,
                list_make1_oid(ctype)?,
                list_make1(add_sort_clause_impl(arg, args, true)?)?,
            );
            set::agg_args(cd, args);
            set::agg_location(cd, 0, (-1i64) as u64);
            set::agg_numbers(cd, (-1i64) as u64, (-1i64) as u64);
            let s0 = nodes::query(b);
            let s3 = nodes::dependencies(b);
            let cnt_t = nodes::target_entry(cnt);
            let keys = make_query_impl(
                copy_object(s0[1])?,
                copy_object(s3[2])?,
                copy_object(read::from_list(s0[2]))?,
                make_ands_explicit(lappend(copy_object(crest)?, esl)?)?,
                list_make1(make_tlist_entry(cd, 1, cnt_t[3], false)?)?,
            )?;
            set::can_set_tag(keys, can_set_tag);
            set::has_aggs(keys, 1);
            set::has_sublinks(keys, 1);
            if c != 0 {
                let minus = pg_try(
                    73,
                    &[
                        1,
                        p2u(b"-\0".as_ptr()),
                        u64::from(INT8OID),
                        u64::from(INT8OID),
                        3,
                    ],
                )?[0] as u32;
                let xsl = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
                set::sublink_type(xsl, 3);
                set::sublink_body(xsl, keys, 0);
                set::sublink_location(xsl, (-1i64) as u64);
                let ne = make_opclause(minus, INT8OID, cnt_t[0], xsl, 0)?;
                set::operator_function(ne, pg_try(70, &[u64::from(minus)])?[0]);
                set::target_expr(cnt, ne);
                set::query_quals(a, make_ands_explicit(prest)?);
            } else {
                set::statement(keys, q3[3], (q4[1] & 0xFFFF_FFFF) | (q4[2] << 32));
                set::replace_query(a, keys);
            }
            out[0] = 1;
        }
        10 => {
            let gd = (nodes::query(a)[0] >> 20) & 1;
            let gs = read::query_grouping_sets(a);
            out[0] = pg_try(57, &[gs, gd, 256, 6])?[0];
        }
        11 => {
            let a0 = nodes::aggregate(a);
            let loc = nodes::aggregate_position(a)[1] as i64 as i32;
            let gt = expr_type_mod_coll(b)?.0;
            let is_row = pg_try(78, &[u64::from(gt), 0, 0, 0, 0])?[3] != 0;
            if a0[3] == 0 && !is_row {
                let nt = make_null_test(copy_object(b)?, false, loc)?;
                out[0] = make_zero_or_one(nt, loc)?;
            } else {
                let cnt = copy_object(a)?;
                set::agg_types(cnt, nodes::aggregate_options(cnt)[0], 0);
                let te = list_nth(read::agg_args(cnt), 0)?;
                let rn = read::tle_resno(te);
                set::target_position(te, rn, 0);
                set::agg_numbers(cnt, (-1i64) as u64, (-1i64) as u64);
                let iz = crate::plan::bridge::pg::make_named_binop(
                    false,
                    b"=\0",
                    INT8OID,
                    INT8OID,
                    BOOLOID,
                    cnt,
                    make_int8_const(0)?,
                )?;
                out[0] = make_zero_or_one(iz, loc)?;
            }
        }
        12 => out[0] = u64::from(constant_for(a, b, c as u32)?),
        13 => {
            let np = crate::plan::host::pg::make_or_copy(24, b as *mut _)? as u64;
            set::path_keys(np, list_copy_head(c, in_i32[0])?, 0);
            let _ = pg_try(103, &[a, np, 0, 0])?;
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe extern "C" fn sift_agg_rows_count_of(q: *const c_void) -> *mut c_void {
    u2p(unsafe { run_pg(0u64, || rows_count_of_impl(p2u(q))) })
}
pub unsafe extern "C" fn sift_agg_topk_of(q: *const c_void) -> u32 {
    unsafe { run_pg(0, || topk_of_impl(p2u(q))) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_limit_of(q: *mut c_void) -> u32 {
    unsafe { run_pg(0, || limit_of_impl(p2u(q))) }
}
pub unsafe extern "C" fn sift_agg_topk_items(
    q: *const c_void,
    scan_tlist: *const sift_abi::PgList,
    s: *mut CSiftAggSpec,
) -> bool {
    unsafe {
        run_pg(false, || {
            let sc = read::query_sort_clause(p2u(q));
            order_items_impl(p2u(q), sc, p2u(scan_tlist), s)
        })
    }
}
pub unsafe fn sift_agg_topk_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    unsafe {
        run_pg((), || {
            topk_paths_impl(p2u(root), p2u(input_rel), p2u(output_rel))
        })
    };
}
pub unsafe extern "C" fn sift_agg_subquery_ordered(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rti: u32,
) {
    let qpks = nodes::planner_params(root.cast())[0];
    let subroot = nodes::partitions(rel.cast())[3];
    if qpks == 0 || subroot == 0 {
        return;
    }
    unsafe {
        run_pg((), || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let pl = read::relopt_pathlist(p2u(rel));
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                37,
                &host,
                &[p2u(root), p2u(rel), u64::from(rti), qpks, pl],
                &mut out,
            )?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_invert_parents(q: *mut c_void) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(35, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_distinct_key_presence(q: *mut c_void) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(36, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
