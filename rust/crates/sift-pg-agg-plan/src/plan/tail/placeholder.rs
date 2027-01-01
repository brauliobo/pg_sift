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
    list_make1_oid, list_member_int, list_nth, list_nth_oid, list_ptrs, make_and_qual, make_arg_list, make_string_node,
    make_tlist_entry, make_var, pg_equal, pstrdup_bytes, rt_fetch, run_pg, tag_of,
};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pt::{PlanRestHost, PtRestHost};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::RTEKind;

fn has_cte_ref_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    tree_any(n.node(), 0x10, &|nd, t| {
        t == TAG_RTE && (nodes::rte(unsafe { PgRef::from_raw(nd.cast()) })[0] & 0xFF) == 6
    })
}
fn to_arm_mut<'pg>(n: NodeOpt<'pg>, rti: u32, cols: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    if tag_of(n.node()) == TAG_VAR {
        let v0 = nodes::var(n.node());
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return Ok(unsafe { borrow_node(copy_node(list_nth(cols.node(), (v0[1] as i64 as i32) - 1)?.cast())?) });
        }
    }
    Ok(unsafe {
        borrow_node(crate::pg::node_ptr(super::replace_expr_kids(n, &mut |k| {
            Ok(u64_p(to_arm_mut(k, rti, cols)?.node()))
        })?))
    })
}
fn to_comb_mut(
    n: NodeOpt<'_>,
    rti: u32,
    keys: &[NodeOpt<'_>],
    aggs: &[NodeOpt<'_>],
    combs: &[NodeOpt<'_>],
    ok: &mut bool,
) -> Result<u64, SiftError> {
    if n.is_none() {
        return Ok(0);
    }
    for (idx, &k) in keys.iter().enumerate() {
        if pg_equal(k.node(), n.node())? {
            let (et, etm, ec) = expr_type_mod_coll(n.node())?;
            return make_var(rti, (idx + 1) as i16, et, etm, ec, 0);
        }
    }
    let t = tag_of(n.node());
    if t == TAG_AGGREF {
        for (idx, &a) in aggs.iter().enumerate() {
            if pg_equal(a.node(), n.node())? {
                return copy_object(combs[idx].node());
            }
        }
    }
    if t == TAG_VAR {
        let v0 = nodes::var(n.node());
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    super::replace_expr_kids(n, &mut |k| to_comb_mut(k, rti, keys, aggs, combs, ok))
}
fn collect_plain_arms(s: NodeOpt<'_>) -> Result<(bool, u64), SiftError> {
    let mut refs = ptr::null_mut::<PgNode>();
    if !collect_union_arms_impl(s.node(), read::query_set_operations(s.node()).cast(), true, 0, &mut refs)? {
        return Ok((false, 0));
    }
    let rt = read::query_rtable(s.node()).cast::<c_void>();
    for r in list_ptrs(refs.cast()) {
        let sub = crate::pg::node_ptr(
            nodes::rte_source(unsafe { PgRef::from_raw(rt_fetch(read::range_index(r) as u32, rt.cast())?.cast()) })[0],
        );
        if !query_is_simple_arm_impl(sub, false, true) {
            return Ok((false, 0));
        }
    }
    Ok((true, (refs) as usize as u64))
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
    match op {
        100 => {
            let (q0, q1, q2) = (nodes::query(ap), nodes::grouping(ap), nodes::ordering(ap));
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(unsafe { borrow_node(ap) })?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = read::query_target_list(ap).cast::<c_void>();
            let ge = throwing::sort_expression(b, tl.cast())?;
            out[0] = copy_object(crate::pg::node_ptr(ungroup_expr_impl(ap, ge)?))?;
            out[1] = nodes::sort_group(b)[0];
        }
        103 => {
            let s0 = nodes::set_operation(ap);
            let s1 = nodes::set_columns(ap);
            out = [s0[3], s1[0], s1[1], list_len(crate::pg::node_ptr(s0[3])) as u64];
        }
        105 => {
            let q0 = nodes::query(ap);
            let gsets = read::query_grouping_sets(ap).cast::<c_void>();
            let mut ok = true;
            if !gsets.is_null() {
                let exp = throwing::group_sets(gsets.cast(), (q0[0] >> 20) & 1, (-1i64) as u64)?;
                for set in list_ptrs(exp.cast()) {
                    if !list_member_int(u64_p(set), b as i32)? {
                        ok = false;
                    }
                }
            }
            out[0] = u64::from(ok);
        }
        107 => {
            let a1 = nodes::aggregate_options(ap);
            out[0] = list_len(crate::pg::node_ptr(a1[0])) as u64;
            out[1] = list_len(crate::pg::node_ptr(a1[1])) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(unsafe { borrow_node(ap) })?),
        111 => {
            let ct = nodes::cte(a);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(!rec && rc == 1 && mat != 1 && tag_of(crate::pg::node_ptr(ct[1])) == TAG_QUERY);
            out[1] = ct[1];
        }
        112 => {
            let cp = copy_node(ap)?;
            let argt = if c == 1 { ANYOID } else { list_nth_oid(nodes::aggregate_options(ap)[0], 0)? };
            let fnm = if c == 0 { b"sum\0".as_slice() } else { b"count\0".as_slice() };
            let fnoid = catalog::lookup_function(fnm.as_ptr().cast(), u64::from(argt))? as u32;
            let rett = catalog::function_info(u64::from(fnoid))?.2 as u32;
            set::agg_function(cp, u64::from(fnoid), u64::from(rett));
            set::agg_collations(cp, 0, nodes::aggregate(cp)[1] >> 32);
            out[0] = u64_p(cp);
        }
        113 => {
            let cp = copy_node(ap)?;
            let a0 = nodes::aggregate(ap);
            let ag_type = (a0[0] >> 32) as u32;
            let ag_coll = a0[1] as u32;
            if c == 0 {
                let te = list_first((read::agg_args(cp)).cast())?.cast::<c_void>();
                set::target_expr(te.cast(), b);
            } else {
                let att = if c > 0 { c } else { -c } as i16;
                let v = make_var(b as u32, att, ag_type, -1, ag_coll, 0)?;
                set::agg_args(cp, make_arg_list(v)?);
                set::agg_filter(cp, 0);
                set::agg_transition(cp, u64::MAX, 0);
                set::agg_types(cp, nodes::aggregate_options(cp)[0], 0);
                if c > 0 {
                    let fnoid = catalog::lookup_function(b"sum\0".as_ptr().cast(), u64::from(ag_type))? as u32;
                    let rett = catalog::function_info(u64::from(fnoid))?.2 as u32;
                    set::agg_function(cp, u64::from(fnoid), u64::from(rett));
                    set::agg_types(cp, list_make1_oid(ag_type)?, 0);
                    set::agg_collations(cp, 0, 0);
                }
            }
            out[0] = cp as usize as u64;
            out[1] = u64::from(is_pg_count_agg_impl(ap)?);
        }
        114 => {
            let keys: Vec<_> =
                list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[0])).map(|p| unsafe { borrow_node(p) }).collect();
            let aggs: Vec<_> =
                list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[1])).map(|p| unsafe { borrow_node(p) }).collect();
            let combs: Vec<_> =
                list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[2])).map(|p| unsafe { borrow_node(p) }).collect();
            let mut ok = true;
            let (q0, q1) = (nodes::query(ap), nodes::grouping(ap));
            out[1] = to_comb_mut(
                unsafe { borrow_node(crate::pg::node_ptr(q0[3])) },
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            out[2] = to_comb_mut(
                unsafe { borrow_node(crate::pg::node_ptr(q1[2])) },
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            if let Some((_, _, expr)) = group_entry(unsafe { PgRef::from_raw(ap.cast()) }) {
                let ge = crate::pg::opt_abi(expr);
                out[3] = to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?;
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte = rt_fetch(c as u32, read::query_rtable(ap).cast())?.cast::<c_void>();
            let ct = nodes::cte(b);
            let s = copy_node(crate::pg::node_ptr(ct[1]))?;
            let (_, arms) = collect_plain_arms(unsafe { borrow_node(s) })?;
            set::cte_refs(bp, ((ct[3] as i64) - 1) as u64);
            let rte_entry = unsafe { live(rte)? };
            set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
            set::subquery(rte.cast(), s);
            set::cte_name(rte.cast(), ptr::null_mut());
            set::cte_reference(rte_entry, 0);
            out[0] = u64_p(s);
            out[1] = arms;
        }
        116 => {
            let (mut ct, mut ctm, mut cc) = (0u64, ptr::null_mut::<PgNode>(), 0u64);
            for col in list_ptrs(bp) {
                let (et, etm, ec) = expr_type_mod_coll(col)?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm.cast(), etm)?.cast();
                cc = lappend_oid(cc, ec)?;
            }
            set::set_types(ap, ct, ctm.cast());
            set::set_collations(ap, cc);
        }
        117 => {
            let (rti, arms, keys, de) = (
                in_u64[0] as u32,
                crate::pg::u64_ptr::<sift_abi::PgList>(in_u64[1]),
                crate::pg::node_ptr(in_u64[2]),
                crate::pg::node_ptr(in_u64[3]),
            );
            let (q1, q2) = (nodes::grouping(ap), nodes::ordering(ap));
            let clauses = if c != 0 { q2[0] } else { q1[0] };
            let lm = read::range_index(list_first(arms.cast())?.cast::<c_void>()) as u32;
            let (mut stl, mut names) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
            let klen = list_len(keys);
            let nk = klen + i32::from(!de.is_null());
            for (i, col) in list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[5])).enumerate() {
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
                stl = lappend(stl.cast(), make_tlist_entry(v, rn, pstrdup_bytes(s.as_bytes())?, false)?)?.cast();
                names = lappend(names.cast(), make_string_node(s.as_bytes())?)?.cast();
            }
            set::target_list(bp, stl.cast());
            let srt = read::query_rtable(bp).cast::<c_void>();
            let key_vec: Vec<_> = list_ptrs(keys).collect();
            let cl_vec: Vec<_> = list_ptrs(crate::pg::u64_const::<PgNode>(clauses)).collect();
            let pt_vec: Vec<_> = list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[4])).collect();
            let q_qual = read::from_quals(read::query_jointree(ap));
            for rf in list_ptrs(arms.cast()) {
                let arm = rt_fetch(read::range_index(rf) as u32, srt.cast())?.cast::<c_void>();
                let arm_entry = unsafe { live(arm)? };
                let orig_sub = crate::pg::node_ptr(nodes::rte_source(Some(arm_entry))[0]);
                let mut acols = ptr::null_mut::<PgNode>();
                for te in list_ptrs(read::query_target_list(orig_sub).cast()) {
                    let t = nodes::target_entry(u64_p(te));
                    if (t[2] >> 32) == 0 {
                        acols = lappend(acols.cast(), t[0])?.cast();
                    }
                }
                let aq = copy_node(orig_sub)?;
                let (mut atl, mut agc) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                let mut rn = 0i16;
                for (&key, &cl) in key_vec.iter().zip(&cl_vec) {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("k{rn}").as_bytes())?;
                    let te = make_tlist_entry(
                        u64_p(to_arm_mut(unsafe { borrow_node(key) }, rti, unsafe { borrow_node(acols) })?.node()),
                        rn,
                        nm,
                        false,
                    )?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = copy_node(cl)?;
                    let g0 = nodes::sort_group(u64_p(g));
                    set::sort_operators(g, rn as u64, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    atl = lappend(atl.cast(), te)?.cast();
                    agc = lappend(agc.cast(), u64_p(g))?.cast();
                }
                if !de.is_null() {
                    rn += 1;
                    let dex = to_arm_mut(unsafe { borrow_node(de) }, rti, unsafe { borrow_node(acols) })?.node();
                    let nm = pstrdup_bytes(format!("d{rn}").as_bytes())?;
                    let te = make_tlist_entry(u64_p(dex), rn, nm, false)?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = crate::plan::host::pg::make_or_copy(7, ptr::null_mut())?;
                    let ops = catalog::sort_operators(u64::from(expr_type_mod_coll(dex)?.0), 1)?;
                    set::sort_operators(g, rn as u64, (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32));
                    set::hashable(g, ops[2]);
                    atl = lappend(atl.cast(), te)?.cast();
                    agc = (lappend(agc.cast(), u64_p(g))?).cast();
                }
                for &pt in &pt_vec {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("a{rn}").as_bytes())?;
                    atl = (lappend(
                        atl.cast(),
                        make_tlist_entry(
                            u64_p(to_arm_mut(unsafe { borrow_node(pt) }, rti, unsafe { borrow_node(acols) })?.node()),
                            rn,
                            nm,
                            false,
                        )?,
                    )?)
                    .cast();
                }
                set::target_list(aq, atl.cast());
                set::group_clause(aq, agc.cast());
                if !q_qual.is_null() {
                    let aq_q = read::from_quals(read::query_jointree(aq));
                    set::query_quals(
                        aq,
                        make_and_qual(
                            aq_q.cast(),
                            to_arm_mut(unsafe { borrow_node(q_qual) }, rti, unsafe { borrow_node(acols) })?.node(),
                        )?,
                    );
                }
                set::has_aggs(aq, 1);
                set::subquery(arm.cast(), aq);
                set::alias_columns(arm_entry, unsafe { PgListRef::from_raw(list_copy(names.cast())?.cast()) });
            }
            let qrte = rt_fetch(rti, read::query_rtable(ap).cast())?.cast::<c_void>();
            unsafe {
                set::alias_columns(live(qrte)?, PgListRef::from_raw(names.cast()));
            }
            set::target_list(ap, crate::pg::node_ptr(in_u64[6]));
            set::having(a, in_u64[7]);
            set::query_quals(ap, 0);
            if let Some((_, entry, _)) = group_entry(unsafe { PgRef::from_raw(ap.cast()) }) {
                set::group_exprs(entry, in_u64[8]);
            }
            if c != 0 {
                set::group_clause(ap, copy_node(crate::pg::node_ptr(q2[0]))?);
                set::distinct_clause(ap, 0);
                set::has_aggs(ap, 1);
            }
        }
        _ => {}
    }
    Ok(out)
}
fn cte_drop_restated_at(sl: NodeOpt<'_>, ctes: NodeOpt<'_>, level: c_int) -> Result<bool, SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(
        4,
        &host,
        &[sl.node() as usize as u64, ctes.node() as usize as u64, i64::from(level) as u64],
        &mut out,
    )?;
    Ok(out[0] != 0)
}
pub unsafe extern "C" fn sift_agg_cte_drop_restated(sl: *mut c_void, ctes: *mut c_void) -> bool {
    unsafe { run_pg(false, || cte_drop_restated_at(borrow_node(sl), borrow_node(ctes), 2)) }
}
pub fn sift_agg_cte_lineage_rewrite(q: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(5, &host, &[(q) as usize as u64], &mut out)?;
    Ok(out[0] != 0)
}
pub fn sift_agg_union_partials(q: *mut c_void) -> Result<bool, sift_host::SiftError> {
    if q.is_null() || (nodes::query(q.cast())[0] & 1) == 0 {
        return Ok(false);
    }
    PlanRestHost::run_query_entry(1, &up_ext_dispatch, q.cast())
}
