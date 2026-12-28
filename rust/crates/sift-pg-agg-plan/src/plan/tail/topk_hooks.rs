#![cfg(feature = "host-pg")]
use crate::hooks::sift_agg_forced;
use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::host_spec;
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
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::F_COUNT_ANY;
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::snapshot;
use crate::plan::node::datum::sift_agg_key_generic;
use crate::plan::tail::order_paths::free_spec_pub;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BOOLOID, INT8OID};
use sift_cost::plan_cost::{topk_limit_plus_offset, topk_path_force_skip};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
fn limit_plus_offset(
    q: *mut sift_abi::PgNode,
    max_k: i64,
    with_ties: bool,
) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    let q2 = nodes::ordering(q);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(12)
        || b(4)
        || (!with_ties && !b(18))
        || q2[2] == 0
        || tag_of(q2[2] as usize as *mut sift_abi::PgNode) != TAG_CONST
        || ((nodes::constant(q2[2] as usize as *mut sift_abi::PgNode)[2] >> 32) & 1) != 0
    {
        return Ok(0);
    }
    let limit = read::const_value(q2[2] as usize as *mut sift_abi::PgNode) as i64;
    let mut offset = 0i64;
    if q2[3] != 0 {
        if tag_of(q2[3] as usize as *mut sift_abi::PgNode) != TAG_CONST
            || ((nodes::constant(q2[3] as usize as *mut sift_abi::PgNode)[2] >> 32) & 1) != 0
        {
            return Ok(0);
        }
        offset = read::const_value(q2[3] as usize as *mut sift_abi::PgNode) as i64;
    }
    Ok(topk_limit_plus_offset(limit, offset, max_k))
}
fn not_given_walk(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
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
        if not_given_walk(k as usize as *mut sift_abi::PgNode)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn given_count(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(n.is_null()
        || tag_of(n) == TAG_CONST
        || (!not_given_walk(n)? && throwing::volatile(n)? == 0))
}
pub fn rows_count_of_impl(q: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let f = nodes::query(q)[0];
    let q2 = nodes::ordering(q);
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if !b(13) || b(12) || b(4) || !b(18) || q2[2] == 0 {
        return Ok(ptr::null_mut());
    }
    let pair = list_make2(q2[2], q2[3])?;
    if !crate::ile::safety_pred::node_has_extern_param_impl(pair)?
        || !given_count(q2[2] as usize as *mut sift_abi::PgNode)?
        || !given_count(q2[3] as usize as *mut sift_abi::PgNode)?
    {
        return Ok(ptr::null_mut());
    }
    Ok(pair)
}
pub fn topk_of_impl(q: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    if ((f >> 13) & 1) == 0 || ((f >> 3) & 1) != 0 {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().topk_k as i64;
    let k = limit_plus_offset(q, lim, false)?;
    Ok(if k == 0 && !rows_count_of_impl(q)?.is_null() {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}
pub fn rows_k_of_impl(q: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    let f = nodes::query(q)[0];
    let k = if ((f >> 13) & 1) == 0 {
        0
    } else {
        limit_plus_offset(q, i64::from(SIFT_AGG_ROWS_ALL - 1), true)?
    };
    Ok(if k == 0 && !rows_count_of_impl(q)?.is_null() {
        SIFT_AGG_PARAM_ROWS
    } else {
        k
    })
}
pub fn limit_of_impl(q: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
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
        || invoke::bool_ptr(agg_query_aggs_may_raise as *mut sift_abi::PgNode, q)? != 0
    {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().lock_k as i64;
    limit_plus_offset(q, lim, false)
}
pub fn order_items_impl(
    q: *mut sift_abi::PgNode,
    clauses: *mut sift_abi::PgNode,
    scan_tlist: *mut sift_abi::PgNode,
    s: *mut CSiftAggSpec,
) -> Result<bool, SiftError> {
    unsafe {
        let max_items = snapshot::expression_limits().topk_items as i32;
        if list_len(clauses) > max_items {
            return Ok(false);
        }
        let tl = read::query_target_list(q).cast::<c_void>();
        let stl = list_to_vec(scan_tlist.cast())?;
        let sp = &mut *s;
        for sgc in list_to_vec(clauses.cast())? {
            let e = throwing::sort_expression(sgc, tl.cast())?;
            let et = tag_of(e);
            let arg = if et == TAG_COLLATE_EXPR {
                nodes::arguments(e)[0] as usize as *mut sift_abi::PgNode
            } else if et == TAG_RELABEL {
                nodes::relabel(e)[0] as usize as *mut sift_abi::PgNode
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let ce = if !arg.is_null() && expr_type_mod_coll(arg)?.0 == expr_type_mod_coll(e)?.0 {
                arg
            } else {
                e
            };
            let mut pos = -1i32;
            for (i, &te) in stl.iter().enumerate() {
                if pg_equal(
                    (read::tle_expr(te as usize as *mut sift_abi::PgNode)).cast(),
                    ce,
                )? {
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
                if invoke::bool_ptr_ptr(
                    sift_agg_key_generic as *mut sift_abi::PgNode,
                    s.cast(),
                    kp.cast(),
                )? != 0
                {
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
pub fn topk_paths_impl(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let parse = read::planner_parse(root).cast::<c_void>();
        let k = topk_of_impl(parse.cast())?;
        let target = nodes::upper_target(root, snapshot::planner_constants().ordered);
        let kind = ((nodes::relation(input_rel.cast())[0] >> 16) & 0xFF) as u32;
        if k == 0 || target == 0 || kind != RELOPT_UPPER_REL {
            return Ok(());
        }
        let force = snapshot::planner_settings().flags & 2 != 0;
        let group_methods = snapshot::plan_methods().group;
        let paths = list_to_vec(read::relopt_pathlist(input_rel))?;
        let mut cheapest = f64::MAX;
        if force {
            for &p in &paths {
                if tag_of(p as usize as *mut sift_abi::PgNode) == TAG_CUSTOM_PATH {
                    let tc = f64::from_bits(read::path_total(p as usize as *mut sift_abi::PgNode));
                    if tc < cheapest {
                        cheapest = tc;
                    }
                }
            }
        }
        let target_exprs =
            read::target_exprs(target as usize as *mut sift_abi::PgNode).cast::<c_void>();
        let sort_clause = read::query_sort_clause(parse).cast::<c_void>();
        let sort_pks = read::planner_sort_keys(root).cast::<c_void>();
        for &path in &paths {
            if tag_of(path as usize as *mut sift_abi::PgNode) != TAG_CUSTOM_PATH {
                continue;
            }
            let p1 = nodes::path_cost(path as *const _);
            let tc = f64::from_bits(p1[2]);
            if topk_path_force_skip(force, tc, cheapest) {
                continue;
            }
            let p0 = nodes::path(path as *const _);
            let p2 = nodes::path_children(path as *const _);
            let pt_exprs =
                read::target_exprs(p0[2] as usize as *mut sift_abi::PgNode).cast::<c_void>();
            if p2[1] as usize as *mut sift_abi::PgNode != group_methods.cast()
                || !pg_equal(pt_exprs.cast(), target_exprs.cast())?
            {
                continue;
            }
            let s: *mut CSiftAggSpec = host_spec::spec_unpack_impl(
                list_nth(p2[2] as usize as *mut sift_abi::PgNode, 0)?,
                ptr::null_mut(),
            )?
            .cast();
            let sp = &mut *s;
            let par_aware = ((p0[0] >> 16) & 1) != 0;
            let (pavgs, hnum) = (sift_agg_spec_path_avgs(s), sift_agg_has_numeric_paths(s));
            let mut top = ptr::null_mut::<sift_abi::PgNode>();
            if sp.nsets == 0
                && sp.topk == 0
                && sp.nord == 0
                && sp.nparts == 0
                && !par_aware
                && pavgs == 0
                && !hnum
                && order_items_impl(
                    parse.cast(),
                    sort_clause.cast(),
                    list_nth(p2[2] as usize as *mut sift_abi::PgNode, 1)?.cast(),
                    s,
                )?
            {
                sp.topk = k;
                sp.topk_count = rows_count_of_impl(parse.cast())?.cast();
                sp.having = !list_nth(p2[2] as usize as *mut sift_abi::PgNode, 2)?.is_null();
                top = (catalog::copy_custom(path as usize as *mut sift_abi::PgNode)?).cast();
                set::path_parent(top.cast(), output_rel, target);
                let rows_in = f64::from_bits(p1[0]);
                let clamped = f64::from_bits(catalog::clamp_rows(rows_in.to_bits())?);
                set::path_keys(
                    top.cast(),
                    sort_pks.cast(),
                    clamped.min(f64::from(k)).to_bits(),
                );
                let new_tc = tc + sift_agg_forced(0.0001 * rows_in);
                set::path_cost(top.cast(), p1[1], new_tc.to_bits());
                let pk = host_spec::spec_pack_impl(s)?;
                let priv_l = list_make3(
                    pk,
                    list_nth(p2[2] as usize as *mut sift_abi::PgNode, 1)?.cast(),
                    list_nth(p2[2] as usize as *mut sift_abi::PgNode, 2)?.cast(),
                )?;
                set::custom_private(top.cast(), priv_l);
            }
            free_spec_pub(s)?;
            if !top.is_null() {
                let _ = catalog::add_path(output_rel, top.cast())?;
            }
        }
        Ok(())
    }
}
fn constant_for(
    rel: *mut sift_abi::PgNode,
    pk: *mut sift_abi::PgNode,
    rti: u32,
) -> Result<bool, SiftError> {
    let ec = nodes::pathkey(pk)[3] as usize as *mut sift_abi::PgNode;
    let members = catalog::equivalent_members(ec, u64::from(rti))?;
    let subroot = read::relopt_subroot(rel);
    let sub_tl = read::query_target_list(read::planner_parse(subroot)).cast::<c_void>();
    let sub_tl_len = list_len(sub_tl.cast());
    for em in list_to_vec(members.cast())? {
        let e = nodes::member(em as usize as *mut sift_abi::PgNode);
        let x = throwing::strip_relabel(e[0] as usize as *mut sift_abi::PgNode)?;
        let xt = tag_of(x);
        if xt == TAG_CONST
            && bms_is_member(rti as i32, e[3] as usize as *mut sift_abi::PgBitmapset)?
        {
            return Ok(true);
        }
        if xt == TAG_VAR {
            let v0 = nodes::var(x);
            let att = v0[1] as i64 as i32;
            if (v0[0] as u32) == rti && (v0[2] as u32) == 0 && att > 0 && att <= sub_tl_len {
                let te_e = read::tle_expr(list_nth(sub_tl.cast(), att - 1)?.cast::<c_void>())
                    .cast::<c_void>();
                if tag_of(throwing::strip_relabel(te_e.cast())?) == TAG_CONST {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn make_zero_or_one(is_zero: u64, loc: i32) -> Result<u64, SiftError> {
    let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut())?;
    let ce = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
    set::when_results(w, is_zero, make_int8_const(0)?);
    set::case_type(ce, u64::from(INT8OID), (loc as u32 as u64) << 32);
    set::case_args(ce, list_make1(w)?);
    set::case_results(ce, 0, make_int8_const(1)?);
    Ok(ce as usize as u64)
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
            let mut sub = if tag_of(a as usize as *mut sift_abi::PgNode) == TAG_SUBQ_PATH {
                nodes::path_children(a as *const _)[0] as usize as *mut sift_abi::PgNode
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            if !sub.is_null() && tag_of(sub) == TAG_PROJ_PATH {
                sub = nodes::path_children(sub.cast())[0] as usize as *mut sift_abi::PgNode;
            }
            let gm = snapshot::plan_methods().group;
            out[0] = u64::from(
                !sub.is_null()
                    && tag_of(sub) == TAG_CUSTOM_PATH
                    && nodes::path_children(sub.cast())[1] as usize as *mut sift_abi::PgNode
                        == gm.cast(),
            );
            out[1] = crate::plan::host::client::fd_get(
                a as usize as *mut sift_abi::PgNode,
                fields::FD_PATH_PATHKEYS,
            );
        }
        8 => {
            let eo = nodes::operator(c as usize as *mut sift_abi::PgNode);
            let key = CSiftAggKey {
                expr: u2p(b),
                opno: eo[0] as u32,
                collid: (eo[2] >> 32) as u32,
                null_safe: false,
            };
            out[0] = invoke::bool_u32_u32_int_int_ptr(
                sift_agg_unique_key as *mut sift_abi::PgNode,
                a,
                1,
                1,
                0,
                (&raw const key).cast_mut().cast(),
            )?;
        }
        9 => {
            let (cnt, eqc, ckey, prest, crest) = (
                in_u64[0],
                copy_object(in_u64[1] as usize as *mut sift_abi::PgNode)? as usize
                    as *mut sift_abi::PgNode,
                in_u64[2] as usize as *mut sift_abi::PgNode,
                in_u64[3] as usize as *mut sift_abi::PgNode,
                in_u64[4] as usize as *mut sift_abi::PgNode,
            );
            let e_args = (read::op_args(eqc)).cast::<c_void>();
            let l = throwing::strip_relabel(list_nth(e_args.cast(), 0)?.cast())?;
            let r = throwing::strip_relabel(list_nth(e_args.cast(), 1)?.cast())?;
            let l_lvl = 1u64.wrapping_sub(nodes::var(l)[2] & 0xFFFF_FFFF);
            let r_lvl = 1u64.wrapping_sub(nodes::var(r)[2] & 0xFFFF_FFFF);
            set::var_level(l, l_lvl, read::var_location(l));
            set::var_level(r, r_lvl, read::var_location(r));
            let q0 = nodes::query(a as usize as *mut sift_abi::PgNode);
            let q3 = nodes::dependencies(a as usize as *mut sift_abi::PgNode);
            let q4 = nodes::statement(a as usize as *mut sift_abi::PgNode);
            let can_set_tag = (q0[0] >> 21) & 1;
            let parents = make_query_impl(
                copy_object(q0[1] as usize as *mut sift_abi::PgNode)? as usize
                    as *mut sift_abi::PgNode,
                copy_object(q3[2] as usize as *mut sift_abi::PgNode)?,
                copy_object((read::from_list(q0[2] as usize as *mut sift_abi::PgNode)).cast())?
                    as usize as *mut sift_abi::PgNode,
                make_ands_explicit(lcons(eqc, copy_object(prest)?)?)?,
                list_make1(
                    make_tlist_entry(make_int4_const(1)?, 1, ptr::null_mut(), false)? as usize
                        as *mut sift_abi::PgNode,
                )?,
            )?;
            set::can_set_tag(parents, can_set_tag);
            let esl = (crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?) as usize as u64;
            set::sublink_type(esl, 0);
            set::sublink_body(esl, parents, 0);
            set::sublink_location(esl, (-1i64) as u64);
            let cd = crate::plan::host::pg::make_or_copy(20, ptr::null_mut())?;
            let arg = make_tlist_entry(copy_object(ckey)?, 1, ptr::null_mut(), false)? as usize
                as *mut sift_abi::PgNode;
            let args = list_make1(arg)?;
            let ctype = (nodes::var(ckey)[2] >> 32) as u32;
            set::agg_function(cd, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            set::agg_types(
                cd,
                list_make1_oid(ctype)?,
                (list_make1(
                    add_sort_clause_impl(arg, args, true)? as usize as *mut sift_abi::PgNode
                )?) as usize as u64,
            );
            set::agg_args(cd, args);
            set::agg_location(cd, 0, (-1i64) as u64);
            set::agg_numbers(cd, (-1i64) as u64, (-1i64) as u64);
            let s0 = nodes::query(b as usize as *mut sift_abi::PgNode);
            let s3 = nodes::dependencies(b as usize as *mut sift_abi::PgNode);
            let cnt_t = nodes::target_entry(cnt);
            let keys = make_query_impl(
                copy_object(s0[1] as usize as *mut sift_abi::PgNode)? as usize
                    as *mut sift_abi::PgNode,
                copy_object(s3[2] as usize as *mut sift_abi::PgNode)?,
                copy_object((read::from_list(s0[2] as usize as *mut sift_abi::PgNode)).cast())?
                    as usize as *mut sift_abi::PgNode,
                make_ands_explicit(lappend(
                    copy_object(crest)? as usize as *mut sift_abi::PgNode,
                    esl,
                )?)?,
                list_make1(make_tlist_entry(
                    cd as usize as u64,
                    1,
                    cnt_t[3] as usize as *mut sift_abi::PgNode,
                    false,
                )? as usize as *mut sift_abi::PgNode)?,
            )?;
            set::can_set_tag(keys, can_set_tag);
            set::has_aggs(keys, 1);
            set::has_sublinks(keys, 1);
            if c != 0 {
                let minus = catalog::lookup_operator(
                    1,
                    b"-\0".as_ptr().cast_mut().cast(),
                    u64::from(INT8OID),
                    u64::from(INT8OID),
                )? as u32;
                let xsl =
                    (crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?) as usize as u64;
                set::sublink_type(xsl, 3);
                set::sublink_body(xsl, keys, 0);
                set::sublink_location(xsl, (-1i64) as u64);
                let ne = make_opclause(minus, INT8OID, cnt_t[0], xsl, 0)?;
                set::operator_function(ne, catalog::operator_info(u64::from(minus))?[0]);
                set::target_expr(cnt as usize as *mut sift_abi::PgNode, ne);
                set::query_quals(
                    a as usize as *mut sift_abi::PgNode,
                    make_ands_explicit(prest)?,
                );
            } else {
                set::statement(keys, q3[3], (q4[1] & 0xFFFF_FFFF) | (q4[2] << 32));
                set::replace_query(a as usize as *mut sift_abi::PgNode, keys);
            }
            out[0] = 1;
        }
        10 => {
            let gd = (nodes::query(a as usize as *mut sift_abi::PgNode)[0] >> 20) & 1;
            let gs =
                read::query_grouping_sets(a as usize as *mut sift_abi::PgNode).cast::<c_void>();
            out[0] = (throwing::group_sets(gs.cast(), gd, 256)?) as usize as u64;
        }
        11 => {
            let a0 = nodes::aggregate(a as usize as *mut sift_abi::PgNode);
            let loc =
                nodes::aggregate_position(a as usize as *mut sift_abi::PgNode)[1] as i64 as i32;
            let gt = expr_type_mod_coll(b as usize as *mut sift_abi::PgNode)?.0;
            let is_row = catalog::type_base(u64::from(gt))?.3 != 0;
            if a0[3] == 0 && !is_row {
                let nt = make_null_test(
                    copy_object(b as usize as *mut sift_abi::PgNode)?,
                    false,
                    loc,
                )?;
                out[0] = make_zero_or_one(nt, loc)?;
            } else {
                let cnt = copy_object(a as usize as *mut sift_abi::PgNode)?;
                set::agg_types(
                    cnt as usize as *mut sift_abi::PgNode,
                    nodes::aggregate_options(cnt as usize as *mut sift_abi::PgNode)[0],
                    0,
                );
                let te = list_nth(
                    (read::agg_args(cnt as usize as *mut sift_abi::PgNode)).cast(),
                    0,
                )?
                .cast::<c_void>();
                let rn = read::tle_resno(te);
                set::target_position(te as usize as u64, rn, 0);
                set::agg_numbers(
                    cnt as usize as *mut sift_abi::PgNode,
                    (-1i64) as u64,
                    (-1i64) as u64,
                );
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
        12 => {
            out[0] = u64::from(constant_for(
                a as usize as *mut sift_abi::PgNode,
                b as usize as *mut sift_abi::PgNode,
                c as u32,
            )?)
        }
        13 => {
            let np = crate::plan::host::pg::make_or_copy(24, b as *mut _)?;
            set::path_keys(
                np,
                list_copy_head(c as usize as *mut sift_abi::PgNode, in_i32[0])?,
                0,
            );
            let _ = catalog::add_path(a as usize as *mut sift_abi::PgNode, np)?;
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe fn sift_agg_rows_count_of(q: *const sift_abi::handles::Query) -> *mut sift_abi::PgList {
    let q: *const sift_abi::PgNode = q.cast();
    unsafe {
        run_pg(ptr::null_mut::<sift_abi::PgNode>(), || {
            (rows_count_of_impl(q.cast_mut())).map(|p| p.cast())
        })
        .cast()
    }
}
pub unsafe fn sift_agg_topk_of(q: *const sift_abi::handles::Query) -> u32 {
    let q: *const sift_abi::PgNode = q.cast();
    unsafe { run_pg(0, || topk_of_impl(q.cast_mut())) }
}
pub unsafe extern "C" fn sift_agg_limit_of(q: *mut c_void) -> u32 {
    unsafe { run_pg(0, || limit_of_impl(q.cast())) }
}
pub unsafe fn sift_agg_topk_items(
    q: *const sift_abi::handles::Query,
    scan_tlist: *const sift_abi::PgList,
    s: *mut CSiftAggSpec,
) -> bool {
    let q: *const sift_abi::PgNode = q.cast();
    unsafe {
        run_pg(false, || {
            let sc = read::query_sort_clause(q.cast_mut()).cast::<c_void>();
            order_items_impl(q.cast_mut(), sc.cast(), scan_tlist.cast_mut().cast(), s)
        })
    }
}
pub unsafe fn sift_agg_subquery_ordered(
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
            let pl = read::relopt_pathlist(rel).cast::<c_void>();
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                37,
                &host,
                &[
                    (root) as usize as u64,
                    (rel) as usize as u64,
                    u64::from(rti),
                    qpks,
                    (pl) as usize as u64,
                ],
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
            run_plan_tail_entry(35, &host, &[(q) as usize as u64], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_distinct_key_presence(q: *mut c_void) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&pg_hooks_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(36, &host, &[(q) as usize as u64], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
