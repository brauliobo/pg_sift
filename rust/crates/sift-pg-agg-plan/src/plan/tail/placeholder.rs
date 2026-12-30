#![cfg(feature = "host-pg")]
use crate::plan::abi::rewrite::{
    ANYOID, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, group_exprs_ptr, is_pg_count_agg_impl, query_is_simple_arm_impl,
    tree_any, ungroup_expr_impl,
};
use crate::plan::bridge::pg::{
    copy_node, copy_object, expr_kid_ptrs, expr_replace_kids, expr_type_mod_coll, lappend,
    lappend_int, lappend_oid, list_copy, list_len, list_make1_oid, list_member_int, list_nth,
    list_nth_oid, list_ptrs, make_and_qual, make_arg_list, make_string_node, make_tlist_entry,
    make_var, pg_equal, pstrdup_bytes, rt_fetch, run_pg, tag_of,
};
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
fn has_cte_ref_walk(n: *mut PgNode) -> Result<bool, SiftError> {
    tree_any(n, 0x10, &|nd, t| {
        t == TAG_RTE && (nodes::rte(nd)[0] & 0xFF) == 6
    })
}
fn to_arm_mut(n: *mut PgNode, rti: u32, cols: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    if tag_of(n) == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return copy_node(list_nth(cols, (v0[1] as i64 as i32) - 1)?.cast());
        }
    }
    let kids = expr_kid_ptrs(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(u64_p(to_arm_mut(k, rti, cols)?));
    }
    Ok(expr_replace_kids(n, &nkids)? as usize as *mut PgNode)
}
fn to_comb_mut(
    n: *mut PgNode,
    rti: u32,
    keys: &[*mut PgNode],
    aggs: &[*mut PgNode],
    combs: &[*mut PgNode],
    ok: &mut bool,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    for (idx, &k) in keys.iter().enumerate() {
        if pg_equal(k, n)? {
            let (et, etm, ec) = expr_type_mod_coll(n)?;
            return make_var(rti, (idx + 1) as i16, et, etm, ec, 0);
        }
    }
    let t = tag_of(n);
    if t == TAG_AGGREF {
        for (idx, &a) in aggs.iter().enumerate() {
            if pg_equal(a, n)? {
                return copy_object(combs[idx]);
            }
        }
    }
    if t == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    let kids = expr_kid_ptrs(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_comb_mut(k, rti, keys, aggs, combs, ok)?);
    }
    expr_replace_kids(n, &nkids)
}
fn collect_plain_arms(s: *mut PgNode) -> Result<(bool, u64), SiftError> {
    let mut refs = ptr::null_mut::<PgNode>();
    if !collect_union_arms_impl(
        s,
        read::query_set_operations(s).cast(),
        true,
        true,
        0,
        ptr::null_mut(),
        ptr::null_mut(),
        unsafe { &mut *(&raw mut refs).cast() },
    )? {
        return Ok((false, 0));
    }
    let rt = read::query_rtable(s).cast::<c_void>();
    for r in list_ptrs(refs.cast()) {
        let sub = nodes::rte_source(rt_fetch(read::range_index(r) as u32, rt.cast())?.cast())[0]
            as usize as *mut PgNode;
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
    let (ap, bp) = (a as usize as *mut PgNode, b as usize as *mut PgNode);
    match op {
        100 => {
            let (q0, q1, q2) = (nodes::query(ap), nodes::grouping(ap), nodes::ordering(ap));
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(ap)?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = read::query_target_list(ap).cast::<c_void>();
            let ge = throwing::sort_expression(b, tl.cast())?;
            out[0] = copy_object(ungroup_expr_impl(ap, ge)? as usize as *mut PgNode)?;
            out[1] = nodes::sort_group(b)[0];
        }
        103 => {
            let s0 = nodes::set_operation(ap);
            let s1 = nodes::set_columns(ap);
            out = [
                s0[3],
                s1[0],
                s1[1],
                list_len(s0[3] as usize as *mut PgNode) as u64,
            ];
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
            out[0] = list_len(a1[0] as usize as *mut PgNode) as u64;
            out[1] = list_len(a1[1] as usize as *mut PgNode) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(ap)?),
        111 => {
            let ct = nodes::cte(a);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(
                !rec && rc == 1 && mat != 1 && tag_of(ct[1] as usize as *mut PgNode) == TAG_QUERY,
            );
            out[1] = ct[1];
        }
        112 => {
            let cp = copy_node(ap)?;
            let argt = if c == 1 {
                ANYOID
            } else {
                list_nth_oid(nodes::aggregate_options(ap)[0], 0)?
            };
            let fnm = if c == 0 {
                b"sum\0".as_slice()
            } else {
                b"count\0".as_slice()
            };
            let fnoid =
                catalog::lookup_function(fnm.as_ptr().cast_mut().cast(), u64::from(argt))? as u32;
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
                let te = list_nth((read::agg_args(cp)).cast(), 0)?.cast::<c_void>();
                set::target_expr(te.cast(), b);
            } else {
                let att = if c > 0 { c } else { -c } as i16;
                let v = make_var(b as u32, att, ag_type, -1, ag_coll, 0)?;
                set::agg_args(cp, make_arg_list(v)?);
                set::agg_filter(cp, 0);
                set::agg_transition(cp, u64::MAX, 0);
                set::agg_types(cp, nodes::aggregate_options(cp)[0], 0);
                if c > 0 {
                    let fnoid = catalog::lookup_function(
                        b"sum\0".as_ptr().cast_mut().cast(),
                        u64::from(ag_type),
                    )? as u32;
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
            let keys: Vec<_> = list_ptrs(in_u64[0] as usize as *const PgNode).collect();
            let aggs: Vec<_> = list_ptrs(in_u64[1] as usize as *const PgNode).collect();
            let combs: Vec<_> = list_ptrs(in_u64[2] as usize as *const PgNode).collect();
            let mut ok = true;
            let (q0, q1) = (nodes::query(ap), nodes::grouping(ap));
            out[1] = to_comb_mut(
                q0[3] as usize as *mut PgNode,
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            out[2] = to_comb_mut(
                q1[2] as usize as *mut PgNode,
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            let gep = unsafe { group_exprs_ptr(ap.cast()) };
            if !gep.is_null() {
                let ge = unsafe { (*gep).cast::<PgNode>() };
                out[3] = to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?;
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte = rt_fetch(c as u32, read::query_rtable(ap).cast())?.cast::<c_void>();
            let ct = nodes::cte(b);
            let s = copy_node(ct[1] as usize as *mut PgNode)?;
            let (_, arms) = collect_plain_arms(s)?;
            set::cte_refs(bp, ((ct[3] as i64) - 1) as u64);
            set::rte_kind(rte.cast(), 2);
            set::subquery(rte.cast(), s);
            set::cte_name(rte.cast(), ptr::null_mut());
            set::cte_reference(rte.cast(), 0, 0);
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
                in_u64[1] as usize as *mut sift_abi::PgList,
                in_u64[2] as usize as *mut PgNode,
                in_u64[3] as usize as *mut PgNode,
            );
            let (q1, q2) = (nodes::grouping(ap), nodes::ordering(ap));
            let clauses = if c != 0 { q2[0] } else { q1[0] };
            let lm = read::range_index(list_nth(arms.cast(), 0)?.cast::<c_void>()) as u32;
            let (mut stl, mut names) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
            let klen = list_len(keys);
            let nk = klen + i32::from(!de.is_null());
            for (i, col) in list_ptrs(in_u64[5] as usize as *const PgNode).enumerate() {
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
                    stl.cast(),
                    make_tlist_entry(v, rn, pstrdup_bytes(s.as_bytes())?, false)?,
                )?
                .cast();
                names = lappend(names.cast(), make_string_node(s.as_bytes())?)?.cast();
            }
            set::target_list(bp, stl.cast());
            let srt = read::query_rtable(bp).cast::<c_void>();
            let key_vec: Vec<_> = list_ptrs(keys).collect();
            let cl_vec: Vec<_> = list_ptrs(clauses as usize as *const PgNode).collect();
            let pt_vec: Vec<_> = list_ptrs(in_u64[4] as usize as *const PgNode).collect();
            let q_qual = read::from_quals(read::query_jointree(ap));
            for rf in list_ptrs(arms.cast()) {
                let arm = rt_fetch(read::range_index(rf) as u32, srt.cast())?.cast::<c_void>();
                let orig_sub = nodes::rte_source(arm.cast())[0] as usize as *mut PgNode;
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
                        u64_p(to_arm_mut(key, rti, acols.cast())?),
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
                    let dex = to_arm_mut(de, rti, acols.cast())?;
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
                        make_tlist_entry(u64_p(to_arm_mut(pt, rti, acols.cast())?), rn, nm, false)?,
                    )?)
                    .cast();
                }
                set::target_list(aq, atl.cast());
                set::group_clause(aq, agc.cast());
                if !q_qual.is_null() {
                    let aq_q = read::from_quals(read::query_jointree(aq));
                    set::query_quals(
                        aq,
                        make_and_qual(aq_q.cast(), to_arm_mut(q_qual.cast(), rti, acols.cast())?)?,
                    );
                }
                set::has_aggs(aq, 1);
                set::subquery(arm.cast(), aq);
                set::alias_columns(arm.cast(), list_copy(names.cast())?, 0);
            }
            let qrte = rt_fetch(rti, read::query_rtable(ap).cast())?.cast::<c_void>();
            set::alias_columns(qrte.cast(), names.cast(), 0);
            set::target_list(ap, in_u64[6] as usize as *mut PgNode);
            set::having(a, in_u64[7]);
            set::query_quals(ap, 0);
            let gep = unsafe { group_exprs_ptr(ap.cast()) };
            if !gep.is_null() {
                unsafe { *gep = in_u64[8] as *mut sift_pg_sys::List };
            }
            if c != 0 {
                set::group_clause(ap, copy_node(q2[0] as usize as *mut PgNode)?);
                set::distinct_clause(ap, 0);
                set::has_aggs(ap, 1);
            }
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe fn sift_agg_cte_drop_restated_at(
    sl: *mut PgNode,
    ctes: *mut PgNode,
    level: c_int,
) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                4,
                &host,
                &[
                    (sl) as usize as u64,
                    (ctes) as usize as u64,
                    i64::from(level) as u64,
                ],
                &mut out,
            )?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_cte_drop_restated(sl: *mut c_void, ctes: *mut c_void) -> bool {
    unsafe { sift_agg_cte_drop_restated_at(sl.cast(), ctes.cast(), 2) }
}
pub unsafe extern "C" fn sift_agg_cte_lineage_rewrite(q: *mut c_void) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(5, &host, &[(q) as usize as u64], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_union_partials(q: *mut c_void) -> bool {
    if q.is_null() || (nodes::query(q.cast())[0] & 1) == 0 {
        return false;
    }
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(1, &up_ext_dispatch, q.cast())
        })
    }
}
