#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    ANYOID, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RTE as TAG_RTE,
    REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, group_entry, is_pg_count_agg_impl, query_is_simple_arm_impl, tree_any, ungroup_expr_impl,
};
use crate::plan::bridge::pg::{
    copy_node, copy_object, expr_type_mod_coll, lappend, lappend_int, lappend_oid, list_copy, list_first, list_len,
    list_make1_oid, list_member_int, list_nth_oid, list_ptrs, make_and_qual, make_arg_list, make_string_node,
    make_tlist_entry, make_var, pg_equal, pstrdup_bytes, rt_fetch, tag_of,
};

use crate::plan::bridge::pt::{PlanRestHost, PtRestHost};
use crate::plan::cte::leaf::{self, child, node_list};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::RTEKind;

fn has_cte_ref_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    tree_any(n, 0x10, &|nd, t| t == TAG_RTE && (nodes::rte(crate::pg::tagged(nd).and_then(PgRef::cast))[0] & 0xFF) == 6)
}
fn to_arm_mut<'pg>(n: NodeOpt<'pg>, rti: u32, cols: &[NodeOpt<'pg>]) -> Result<NodeOpt<'pg>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    if tag_of(crate::pg::planner_node(&n.as_ptr())) == TAG_VAR {
        let v0 = nodes::var(crate::pg::tagged(n).and_then(|node| node.cast()));
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return expressions::copy_node(cols.get((v0[1] as i64 as i32 - 1) as usize).copied().flatten());
        }
    }
    super::replace_expr_kids(n, &mut |k| to_arm_mut(k, rti, cols))
}
fn to_comb_mut<'pg>(
    n: NodeOpt<'pg>,
    rti: u32,
    keys: &[NodeOpt<'pg>],
    aggs: &[NodeOpt<'pg>],
    combs: &[NodeOpt<'pg>],
    ok: &mut bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    for (idx, &k) in keys.iter().enumerate() {
        if pg_equal(crate::pg::planner_node(&k.as_ptr()), crate::pg::planner_node(&n.as_ptr()))? {
            let (et, etm, ec) = expr_type_mod_coll(n)?;
            return crate::plan::cte::tree::make_var(rti, (idx + 1) as i16, et, etm, ec, 0);
        }
    }
    let t = tag_of(crate::pg::planner_node(&n.as_ptr()));
    if t == TAG_AGGREF {
        for (idx, &a) in aggs.iter().enumerate() {
            if pg_equal(crate::pg::planner_node(&a.as_ptr()), crate::pg::planner_node(&n.as_ptr()))? {
                return expressions::copy_node(combs[idx]);
            }
        }
    }
    if t == TAG_VAR {
        let v0 = nodes::var(crate::pg::tagged(n).and_then(|node| node.cast()));
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    super::replace_expr_kids(n, &mut |k| to_comb_mut(k, rti, keys, aggs, combs, ok))
}
fn collect_plain_arms(s: NodeOpt<'_>) -> Result<(bool, u64), SiftError> {
    let mut refs = sift_pg_base::pg::borrow::PgListRef::NIL;
    if !collect_union_arms_impl(
        s,
        unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(
                read::query_set_operations(crate::pg::tagged(s).and_then(|node| node.cast())).cast(),
            )
        },
        true,
        0,
        &mut refs,
    )? {
        return Ok((false, 0));
    }
    let rt = read::query_rtable(crate::pg::tagged(s).and_then(|node| node.cast())).cast::<c_void>();
    for r in list_ptrs(refs.as_ptr().cast()) {
        let sub = crate::pg::node_ptr(
            nodes::rte_source(rt_fetch(
                read::range_index(crate::pg::planner_node(&r)) as u32,
                crate::pg::planner_list(&rt.cast()),
            ))[0],
        );
        if !query_is_simple_arm_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sub) }, false, true) {
            return Ok((false, 0));
        }
    }
    Ok((true, crate::pg::p2u(refs.as_ptr())))
}
fn up_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _in_i32: &[i32],
    _io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (ap, bp) = (crate::pg::node_ptr(a), crate::pg::node_ptr(b));
    // SAFETY: every operation receives the node it reads as `a`, or null.
    let node = unsafe { borrow_node(ap) };
    match op {
        100 => {
            let query = unsafe { PgRef::from_raw(ap.cast()) };
            let (q0, q1, q2) = (nodes::query(query), nodes::grouping(query), nodes::ordering(query));
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(node)?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = read::query_target_list(crate::pg::planner_node(&ap)).cast::<c_void>();
            let ge = crate::plan::host::pg::sort_expression(crate::pg::node_ptr(b), tl.cast())?;
            out[0] = copy_object(unsafe {
                ungroup_expr_impl(
                    sift_pg_base::pg::borrow::PgRef::from_raw(ap),
                    sift_pg_base::pg::borrow::PgRef::from_raw(ge),
                )?
            })?;
            out[1] = nodes::sort_group(b)[0];
        }
        103 => {
            let s0 = nodes::set_operation(crate::pg::planner_node(&ap));
            let s1 = nodes::set_columns(crate::pg::planner_node(&ap));
            out = [s0[3], s1[0], s1[1], list_len(crate::pg::planner_node(&crate::pg::node_ptr(s0[3]))) as u64];
        }
        105 => {
            let q0 = nodes::query(unsafe { PgRef::from_raw(ap.cast()) });
            let gsets = read::query_grouping_sets(crate::pg::planner_node(&ap)).cast::<c_void>();
            let mut ok = true;
            if !gsets.is_null() {
                let exp = crate::plan::host::pg::group_sets(gsets.cast(), (q0[0] >> 20) & 1, ((-1i64) as u64) as i64)?;
                for set in list_ptrs(exp.cast()) {
                    if !list_member_int(u64_p(set), b as i32)? {
                        ok = false;
                    }
                }
            }
            out[0] = u64::from(ok);
        }
        107 => {
            let a1 = nodes::aggregate_options(crate::pg::planner_node(&ap));
            out[0] = list_len(crate::pg::planner_node(&crate::pg::node_ptr(a1[0]))) as u64;
            out[1] = list_len(crate::pg::planner_node(&crate::pg::node_ptr(a1[1]))) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(node)?),
        111 => {
            let ct = nodes::cte(a);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(
                !rec && rc == 1
                    && mat != 1
                    && tag_of(crate::pg::planner_node(&crate::pg::node_ptr(ct[1]))) == TAG_QUERY,
            );
            out[1] = ct[1];
        }
        112 => {
            let cp = copy_node(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ap) })?;
            let argt = if c == 1 {
                ANYOID
            } else {
                list_nth_oid(nodes::aggregate_options(crate::pg::planner_node(&ap))[0], 0)?
            };
            let fnm = if c == 0 { b"sum\0".as_slice() } else { b"count\0".as_slice() };
            let fnoid = crate::plan::host::pg::lookup_function(u64::from(argt), fnm.as_ptr().cast_mut().cast())? as u32;
            let rett = catalog::function_info(u64::from(fnoid))?.2 as u32;
            set::agg_function(crate::pg::required_node(&crate::pg::node_raw(cp))?, u64::from(fnoid), u64::from(rett));
            set::agg_collations(
                crate::pg::required_node(&crate::pg::node_raw(cp))?,
                0,
                nodes::aggregate(crate::pg::planner_node(&crate::pg::node_raw(cp)))[1] >> 32,
            );
            out[0] = u64_p(crate::pg::node_raw(cp));
        }
        113 => {
            let cp = copy_node(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ap) })?;
            let a0 = nodes::aggregate(crate::pg::planner_node(&ap));
            let ag_type = (a0[0] >> 32) as u32;
            let ag_coll = a0[1] as u32;
            if c == 0 {
                let te = list_first(crate::pg::planner_list(
                    &(read::agg_args(crate::pg::planner_node(&crate::pg::node_raw(cp)))).cast(),
                ))
                .as_ptr()
                .cast::<c_void>();
                set::target_expr(crate::pg::required_node(&te.cast())?, b);
            } else {
                let att = if c > 0 { c } else { -c } as i16;
                let v = make_var(b as u32, att, ag_type, -1, ag_coll, 0)?;
                set::agg_args(crate::pg::required_node(&crate::pg::node_raw(cp))?, (make_arg_list(v)?).as_ptr());
                set::agg_filter(crate::pg::required_node(&crate::pg::node_raw(cp))?, 0);
                set::agg_transition(crate::pg::required_node(&crate::pg::node_raw(cp))?, u64::MAX, 0);
                set::agg_types(
                    crate::pg::required_node(&crate::pg::node_raw(cp))?,
                    nodes::aggregate_options(crate::pg::planner_node(&crate::pg::node_raw(cp)))[0],
                    0,
                );
                if c > 0 {
                    let fnoid = crate::plan::host::pg::lookup_function(
                        u64::from(ag_type),
                        b"sum\0".as_ptr().cast_mut().cast(),
                    )? as u32;
                    let rett = catalog::function_info(u64::from(fnoid))?.2 as u32;
                    let raw = crate::pg::node_raw(cp);
                    let agg = crate::pg::required_node(&raw)?;
                    set::agg_function(agg, u64::from(fnoid), u64::from(rett));
                    set::agg_types(agg, list_make1_oid(ag_type)?, 0);
                    set::agg_collations(agg, 0, 0);
                }
            }
            out[0] = crate::pg::p2u(crate::pg::node_raw(cp)) as u64;
            out[1] = u64::from(is_pg_count_agg_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ap) })?);
        }
        114 => {
            let &[keys, aggs, combs] = in_u64 else {
                return Err(SiftError::invalid("invalid combined aggregate inputs"));
            };
            let query = unsafe { PgRef::<sift_pg_sys::pg::Query>::from_raw(ap.cast()) };
            let [keys, aggs, combs] =
                unsafe { [keys, aggs, combs].map(|word| leaf::p_list_vec(borrow_node(crate::pg::node_ptr(word)))) };
            let mut ok = true;
            let q = crate::pg::opt_abi(query);
            out[1] = u64_p(to_comb_mut(child(q, leaf::FD_Q_TLIST), b as u32, &keys, &aggs, &combs, &mut ok)?.as_ptr());
            out[2] = u64_p(to_comb_mut(child(q, leaf::FD_Q_HAVING), b as u32, &keys, &aggs, &combs, &mut ok)?.as_ptr());
            if let Some((_, _, expr)) = group_entry(query) {
                let ge = crate::pg::opt_abi(expr);
                out[3] = u64_p(to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?.as_ptr());
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte =
                rt_fetch(c as u32, crate::pg::planner_list(&read::query_rtable(crate::pg::planner_node(&ap)).cast()))
                    .as_ptr()
                    .cast::<c_void>();
            let ct = nodes::cte(b);
            let cte = unsafe { borrow_node(bp) };
            let subquery = expressions::copy_node(child(cte, leaf::FD_CTE_QUERY))?;
            let (_, arms) = collect_plain_arms(subquery)?;
            let s = subquery.as_ptr();
            set::cte_refs(crate::pg::required_node(&bp)?, ((ct[3] as i64) - 1) as u64);
            let rte_entry = unsafe { live(rte)? };
            set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
            set::subquery(crate::pg::required_node(&rte.cast())?, s);
            set::cte_name(crate::pg::required_node(&rte.cast())?, ptr::null_mut());
            set::cte_reference(rte_entry, 0);
            out[0] = u64_p(s);
            out[1] = arms;
        }
        116 => {
            let (mut ct, mut ctm, mut cc) = (0u64, sift_pg_base::pg::borrow::PgIntList::NIL, 0u64);
            for col in list_ptrs(bp) {
                let (et, etm, ec) = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(col) })?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm, etm)?;
                cc = lappend_oid(cc, ec)?;
            }
            set::set_types(crate::pg::required_node(&ap)?, ct, ctm.as_ptr().cast());
            set::set_collations(crate::pg::required_node(&ap)?, cc);
        }
        117 => {
            let &[rti, arms, keys, dist, parts, columns, targets, having, grouped] = in_u64 else {
                return Err(SiftError::invalid("invalid union rewrite inputs"));
            };
            let rti = rti as u32;
            let query = unsafe { PgRef::<sift_pg_sys::pg::Query>::from_raw(ap.cast()) };
            let q = crate::pg::opt_abi(query);
            let [arms, keys, de, parts, columns] =
                unsafe { [arms, keys, dist, parts, columns].map(|word| borrow_node(crate::pg::node_ptr(word))) };
            let clauses = child(q, if c != 0 { leaf::FD_Q_DCLAUSE } else { leaf::FD_Q_GCLAUSE });
            let lm = read::range_index(crate::pg::planner_node(
                &list_first(crate::pg::planner_list(&arms.as_ptr().cast())).as_ptr().cast::<c_void>().cast(),
            )) as u32;
            let (mut stl, mut names) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
            let keys = node_list(keys);
            let klen = keys.len() as i32;
            let nk = klen + i32::from(de.is_some());
            for (i, col) in node_list(columns).iter().enumerate() {
                let rn = (i + 1) as i16;
                let ch = if (i as i32) < klen {
                    'k'
                } else if (i as i32) < nk {
                    'd'
                } else {
                    'a'
                };
                let s = format!("{ch}{rn}");
                let (et, etm, ec) = expr_type_mod_coll(col)?;
                let v = make_var(lm, rn, et, etm, ec, 0)?;
                stl = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(stl.cast()) },
                    make_tlist_entry(v, rn, pstrdup_bytes(s.as_bytes())?, false)?,
                )?
                .as_ptr()
                .cast();
                names = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(names.cast()) },
                    make_string_node(s.as_bytes())?,
                )?
                .as_ptr()
                .cast();
            }
            set::target_list(crate::pg::required_node(&bp)?, stl.cast());
            let srt = read::query_rtable(crate::pg::planner_node(&bp)).cast::<c_void>();
            let q_qual = child(child(q, leaf::FD_Q_JOINTREE), leaf::FD_FROM_QUALS);
            for rf in node_list(arms).iter() {
                let arm = rt_fetch(
                    read::range_index(crate::pg::tagged(rf).and_then(|node| node.cast())) as u32,
                    crate::pg::planner_list(&srt.cast()),
                )
                .as_ptr()
                .cast::<sift_abi::PgList>()
                .cast::<c_void>();
                let arm_entry = unsafe { live(arm)? };
                let source = child(crate::pg::opt_abi(Some(arm_entry)), leaf::FD_RTE_SUBQUERY);
                let orig_sub = source.as_ptr();
                let acols: Vec<_> = node_list(child(source, leaf::FD_Q_TLIST))
                    .iter()
                    .filter(|te| read::tle_resjunk(crate::pg::tagged(*te).and_then(|node| node.cast())) == 0)
                    .map(|te| child(te, leaf::FD_TE_EXPR))
                    .collect();
                let aq = copy_node(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(orig_sub) })?;
                let (mut atl, mut agc) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                let mut rn = 0i16;
                for (key, cl) in keys.iter().zip(node_list(clauses).iter()) {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("k{rn}").as_bytes())?;
                    let te = make_tlist_entry(u64_p(to_arm_mut(key, rti, &acols)?.as_ptr()), rn, nm, false)?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = copy_node(cl)?;
                    let g0 = nodes::sort_group(u64_p((g).as_ptr()));
                    set::sort_operators(
                        crate::pg::required_node(&crate::pg::node_raw(g))?,
                        rn as u64,
                        (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32),
                    );
                    atl = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(atl.cast()) }, te)?
                        .as_ptr()
                        .cast();
                    agc = lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(agc.cast()) },
                        u64_p((g).as_ptr()),
                    )?
                    .as_ptr()
                    .cast();
                }
                if de.is_some() {
                    rn += 1;
                    let dex = to_arm_mut(de, rti, &acols)?.as_ptr();
                    let nm = pstrdup_bytes(format!("d{rn}").as_bytes())?;
                    let te = make_tlist_entry(u64_p(dex), rn, nm, false)?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = crate::plan::host::pg::make_or_copy(7, ptr::null_mut())?;
                    let ops = catalog::sort_operators(
                        u64::from(expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(dex) })?.0),
                        1,
                    )?;
                    set::sort_operators(
                        crate::pg::required_node(&g)?,
                        rn as u64,
                        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
                    );
                    set::hashable(crate::pg::required_node(&g)?, ops[2]);
                    atl = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(atl.cast()) }, te)?
                        .as_ptr()
                        .cast();
                    agc = (lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(agc.cast()) }, u64_p(g))?)
                        .as_ptr()
                        .cast();
                }
                for pt in node_list(parts).iter() {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("a{rn}").as_bytes())?;
                    atl = (lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(atl.cast()) },
                        make_tlist_entry(u64_p(to_arm_mut(pt, rti, &acols)?.as_ptr()), rn, nm, false)?,
                    )?)
                    .as_ptr()
                    .cast();
                }
                set::target_list(crate::pg::required_node(&crate::pg::node_raw(aq))?, atl.cast());
                set::group_clause(crate::pg::required_node(&crate::pg::node_raw(aq))?, agc.cast());
                if q_qual.is_some() {
                    let aq_q = read::from_quals(crate::pg::planner_node(
                        &read::query_jointree(crate::pg::planner_node(&crate::pg::node_raw(aq))).cast(),
                    ));
                    set::query_quals(
                        crate::pg::required_node(&crate::pg::node_raw(aq))?,
                        make_and_qual(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(aq_q.cast()) }, unsafe {
                            sift_pg_base::pg::borrow::PgRef::from_raw(to_arm_mut(q_qual, rti, &acols)?.as_ptr())
                        })?,
                    );
                }
                set::has_aggs(crate::pg::required_node(&crate::pg::node_raw(aq))?, 1);
                set::subquery(crate::pg::required_node(&arm.cast())?, (aq).as_ptr());
                set::alias_columns(arm_entry, unsafe { PgListRef::from_raw(list_copy(names.cast())?.cast()) });
            }
            let qrte = rt_fetch(rti, crate::pg::planner_list(&read::query_rtable(crate::pg::planner_node(&ap)).cast()))
                .as_ptr()
                .cast::<c_void>();
            unsafe {
                set::alias_columns(live(qrte)?, PgListRef::from_raw(names.cast()));
            }
            set::target_list(crate::pg::required_node(&ap)?, crate::pg::node_ptr(targets));
            set::having(a, having);
            set::query_quals(crate::pg::required_node(&ap)?, 0);
            if let Some((_, entry, _)) = group_entry(query) {
                set::group_exprs(entry, grouped);
            }
            if c != 0 {
                set::group_clause(crate::pg::required_node(&ap)?, (copy_node(clauses)?).as_ptr());
                set::distinct_clause(crate::pg::required_node(&ap)?, 0);
                set::has_aggs(crate::pg::required_node(&ap)?, 1);
            }
        }
        _ => {}
    }
    Ok(out)
}
pub(crate) fn drop_restated(sl: NodeOpt<'_>, ctes: NodeOpt<'_>) -> Result<bool, SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(4, &host, &[u64_p(sl.as_ptr()), u64_p(ctes.as_ptr()), 2], &mut out)?;
    Ok(out[0] != 0)
}
pub fn sift_agg_cte_lineage_rewrite(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(5, &host, &[u64_p(q.as_ptr())], &mut out)?;
    Ok(out[0] != 0)
}
pub fn sift_agg_union_partials(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let Some(q) = q.filter(|query| query.command_type().0 == 1) else { return Ok(false) };
    PlanRestHost::run_query_entry(1, &up_ext_dispatch, q)
}
