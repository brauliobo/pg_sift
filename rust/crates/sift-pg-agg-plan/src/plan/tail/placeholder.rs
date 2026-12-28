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
    copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll, lappend, lappend_int,
    lappend_oid, list_copy, list_len, list_make1_oid, list_member_int, list_nth, list_nth_oid,
    list_to_vec, make_and_qual, make_arg_list, make_string_node, make_tlist_entry, make_var,
    pg_equal, pstrdup_bytes, rt_fetch, run_pg, tag_of,
};
use crate::plan::bridge::pt::{PlanRestHost, PtRestHost};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
fn has_cte_ref_walk(n: *mut c_void) -> Result<bool, SiftError> {
    tree_any(n, 0x10, &|nd, t| {
        t == TAG_RTE && (nodes::rte(nd)[0] & 0xFF) == 6
    })
}
fn to_arm_mut(n: *mut c_void, rti: u32, cols: *mut c_void) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    if tag_of(n) == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return copy_object(list_nth(cols, (v0[1] as i64 as i32) - 1)?.cast());
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_arm_mut(k as usize as *mut c_void, rti, cols)?);
    }
    expr_replace_kids(n, &nkids)
}
fn to_comb_mut(
    n: *mut c_void,
    rti: u32,
    keys: &[u64],
    aggs: &[u64],
    combs: &[u64],
    ok: &mut bool,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    for (idx, &k) in keys.iter().enumerate() {
        if pg_equal(k as usize as *mut c_void, n)? {
            let (et, etm, ec) = expr_type_mod_coll(n)?;
            return make_var(rti, (idx + 1) as i16, et, etm, ec, 0);
        }
    }
    let t = tag_of(n);
    if t == TAG_AGGREF {
        for (idx, &a) in aggs.iter().enumerate() {
            if pg_equal(a as usize as *mut c_void, n)? {
                return copy_object(combs[idx] as usize as *mut c_void);
            }
        }
    }
    if t == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_comb_mut(
            k as usize as *mut c_void,
            rti,
            keys,
            aggs,
            combs,
            ok,
        )?);
    }
    expr_replace_kids(n, &nkids)
}
fn collect_plain_arms(s: *mut c_void) -> Result<(bool, u64), SiftError> {
    let mut refs = ptr::null_mut::<c_void>();
    if !collect_union_arms_impl(crate::plan::bridge::ast_helpers::CollectUnionArmsImplArgs {
        sq: s,
        node: read::query_set_operations(s).cast(),
        want_all: true,
        rej_sb: true,
        max_arms: 0,
        arm_ok_fn: ptr::null_mut(),
        arm_ok_arg: ptr::null_mut(),
        refs: &mut refs,
    })? {
        return Ok((false, 0));
    }
    let rt = read::query_rtable(s).cast::<c_void>();
    for r in list_to_vec(refs.cast())? {
        let sub = nodes::rte_source(
            rt_fetch(read::range_index(r as usize as *mut c_void) as u32, rt)?.cast(),
        )[0] as usize as *mut c_void;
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
    match op {
        100 => {
            let q0 = nodes::query(a as usize as *mut c_void);
            let q1 = nodes::grouping(a as usize as *mut c_void);
            let q2 = nodes::ordering(a as usize as *mut c_void);
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(a as usize as *mut c_void)?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = read::query_target_list(a as usize as *mut c_void).cast::<c_void>();
            let ge = throwing::sort_expression(b, tl)?;
            out[0] = copy_object(
                ungroup_expr_impl(a as usize as *mut c_void, ge)? as usize as *mut c_void
            )?;
            out[1] = nodes::sort_group(b)[0];
        }
        103 => {
            let s0 = nodes::set_operation(a as usize as *mut c_void);
            let s1 = nodes::set_columns(a as usize as *mut c_void);
            out = [
                s0[3],
                s1[0],
                s1[1],
                list_len(s0[3] as usize as *mut c_void) as u64,
            ];
        }
        105 => {
            let q0 = nodes::query(a as usize as *mut c_void);
            let gsets = read::query_grouping_sets(a as usize as *mut c_void).cast::<c_void>();
            let mut ok = true;
            if !gsets.is_null() {
                let exp = throwing::group_sets(gsets, (q0[0] >> 20) & 1, (-1i64) as u64)?;
                for set in list_to_vec(exp.cast())? {
                    if !list_member_int(set, b as i32)? {
                        ok = false;
                    }
                }
            }
            out[0] = u64::from(ok);
        }
        107 => {
            let a1 = nodes::aggregate_options(a as usize as *mut c_void);
            out[0] = list_len(a1[0] as usize as *mut c_void) as u64;
            out[1] = list_len(a1[1] as usize as *mut c_void) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(a as usize as *mut c_void)?),
        111 => {
            let ct = nodes::cte(a);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(
                !rec && rc == 1 && mat != 1 && tag_of(ct[1] as usize as *mut c_void) == TAG_QUERY,
            );
            out[1] = ct[1];
        }
        112 => {
            let cp = copy_object(a as usize as *mut c_void)?;
            let argt = if c == 1 {
                ANYOID
            } else {
                list_nth_oid(nodes::aggregate_options(a as usize as *mut c_void)[0], 0)?
            };
            let fnm = if c == 0 {
                b"sum\0".as_slice()
            } else {
                b"count\0".as_slice()
            };
            let fnoid =
                catalog::lookup_function(fnm.as_ptr().cast_mut().cast(), u64::from(argt))? as u32;
            let rett = catalog::function_info(u64::from(fnoid))?.2 as u32;
            set::agg_function(
                cp as usize as *mut c_void,
                u64::from(fnoid),
                u64::from(rett),
            );
            set::agg_collations(
                cp as usize as *mut c_void,
                0,
                nodes::aggregate(cp as usize as *mut c_void)[1] >> 32,
            );
            out[0] = cp;
        }
        113 => {
            let cp = copy_object(a as usize as *mut c_void)? as usize as *mut c_void;
            let a0 = nodes::aggregate(a as usize as *mut c_void);
            let ag_type = (a0[0] >> 32) as u32;
            let ag_coll = a0[1] as u32;
            if c == 0 {
                let te = list_nth((read::agg_args(cp)).cast(), 0)?.cast::<c_void>();
                set::target_expr(te, b);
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
            out[1] = u64::from(is_pg_count_agg_impl(a as usize as *mut c_void)?);
        }
        114 => {
            let keys = list_to_vec(in_u64[0] as usize as *mut PgList)?;
            let aggs = list_to_vec(in_u64[1] as usize as *mut PgList)?;
            let combs = list_to_vec(in_u64[2] as usize as *mut PgList)?;
            let mut ok = true;
            let q0 = nodes::query(a as usize as *mut c_void);
            let q1 = nodes::grouping(a as usize as *mut c_void);
            out[1] = to_comb_mut(
                q0[3] as usize as *mut c_void,
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            out[2] = to_comb_mut(
                q1[2] as usize as *mut c_void,
                b as u32,
                &keys,
                &aggs,
                &combs,
                &mut ok,
            )?;
            let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
            if !gep.is_null() {
                let ge = unsafe { (*gep).cast::<c_void>() };
                out[3] = to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?;
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte = rt_fetch(
                c as u32,
                read::query_rtable(a as usize as *mut c_void).cast(),
            )?
            .cast::<c_void>();
            let ct = nodes::cte(b);
            let s = copy_object(ct[1] as usize as *mut c_void)?;
            let (_, arms) = collect_plain_arms(s as usize as *mut c_void)?;
            set::cte_refs(b as usize as *mut c_void, ((ct[3] as i64) - 1) as u64);
            set::rte_kind(rte, 2);
            set::subquery(rte, s as usize as *mut c_void);
            set::cte_name(rte, ptr::null_mut());
            set::cte_reference(rte, 0, 0);
            out[0] = s;
            out[1] = arms;
        }
        116 => {
            let (mut ct, mut ctm, mut cc) = (0u64, ptr::null_mut::<c_void>(), 0u64);
            for col in list_to_vec(b as usize as *mut PgList)? {
                let (et, etm, ec) = expr_type_mod_coll(col as usize as *mut c_void)?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm, etm)?;
                cc = lappend_oid(cc, ec)?;
            }
            set::set_types(a as usize as *mut c_void, ct, ctm);
            set::set_collations(a as usize as *mut c_void, cc);
        }
        117 => {
            let (rti, arms, keys, de) = (
                in_u64[0] as u32,
                in_u64[1] as usize as *mut sift_abi::PgList,
                in_u64[2] as usize as *mut c_void,
                in_u64[3] as usize as *mut c_void,
            );
            let q1 = nodes::grouping(a as usize as *mut c_void);
            let q2 = nodes::ordering(a as usize as *mut c_void);
            let clauses = if c != 0 { q2[0] } else { q1[0] };
            let lm = read::range_index(list_nth(arms.cast(), 0)?.cast::<c_void>()) as u32;
            let (mut stl, mut names) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
            let klen = list_len(keys);
            let nk = klen + i32::from(!de.is_null());
            for (i, col) in list_to_vec(in_u64[5] as usize as *mut PgList)?
                .into_iter()
                .enumerate()
            {
                let rn = (i + 1) as i16;
                let ch = if (i as i32) < klen {
                    'k'
                } else if (i as i32) < nk {
                    'd'
                } else {
                    'a'
                };
                let s = format!("{ch}{rn}");
                let (et, etm, ec) = expr_type_mod_coll(col as usize as *mut c_void)?;
                let v = make_var(lm, rn, et, etm, ec, 0)?;
                stl = lappend(
                    stl,
                    make_tlist_entry(v, rn, pstrdup_bytes(s.as_bytes())?, false)?,
                )?;
                names = lappend(names, make_string_node(s.as_bytes())?)?;
            }
            set::target_list(b as usize as *mut c_void, stl);
            let srt = read::query_rtable(b as usize as *mut c_void).cast::<c_void>();
            let key_vec = list_to_vec(keys.cast())?;
            let cl_vec = list_to_vec(clauses as usize as *mut PgList)?;
            let pt_vec = list_to_vec(in_u64[4] as usize as *mut PgList)?;
            let q_qual = read::from_quals(read::query_jointree(a as usize as *mut c_void));
            for rf in list_to_vec(arms)? {
                let arm = rt_fetch(read::range_index(rf as usize as *mut c_void) as u32, srt)?
                    .cast::<c_void>();
                let orig_sub = nodes::rte_source(arm)[0] as usize as *mut c_void;
                let mut acols = ptr::null_mut::<c_void>();
                for te in list_to_vec(read::query_target_list(orig_sub))? {
                    let t = nodes::target_entry(te);
                    if (t[2] >> 32) == 0 {
                        acols = lappend(acols, t[0])?;
                    }
                }
                let aq = copy_object(orig_sub)? as usize as *mut c_void;
                let (mut atl, mut agc) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
                let mut rn = 0i16;
                for (ki, &key) in key_vec.iter().enumerate() {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("k{rn}").as_bytes())?;
                    let te = make_tlist_entry(
                        to_arm_mut(key as usize as *mut c_void, rti, acols)?,
                        rn,
                        nm,
                        false,
                    )?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = copy_object(cl_vec[ki] as usize as *mut c_void)?;
                    let g0 = nodes::sort_group(g);
                    set::sort_operators(
                        g as usize as *mut c_void,
                        rn as u64,
                        (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32),
                    );
                    atl = lappend(atl, te)?;
                    agc = lappend(agc, g)?;
                }
                if !de.is_null() {
                    rn += 1;
                    let dex = to_arm_mut(de, rti, acols)?;
                    let nm = pstrdup_bytes(format!("d{rn}").as_bytes())?;
                    let te = make_tlist_entry(dex, rn, nm, false)?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = crate::plan::host::pg::make_or_copy(7, ptr::null_mut())?;
                    let ops = catalog::sort_operators(
                        u64::from(expr_type_mod_coll(dex as usize as *mut c_void)?.0),
                        1,
                    )?;
                    set::sort_operators(g, rn as u64, (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32));
                    set::hashable(g, ops[2]);
                    atl = lappend(atl, te)?;
                    agc = lappend(agc, g as usize as u64)?;
                }
                for &pt in &pt_vec {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("a{rn}").as_bytes())?;
                    atl = lappend(
                        atl,
                        make_tlist_entry(
                            to_arm_mut(pt as usize as *mut c_void, rti, acols)?,
                            rn,
                            nm,
                            false,
                        )?,
                    )?;
                }
                set::target_list(aq, atl);
                set::group_clause(aq, agc);
                if !q_qual.is_null() {
                    let aq_q = read::from_quals(read::query_jointree(aq));
                    set::query_quals(
                        aq,
                        make_and_qual(
                            aq_q,
                            to_arm_mut(q_qual, rti, acols)? as usize as *mut c_void,
                        )?,
                    );
                }
                set::has_aggs(aq, 1);
                set::subquery(arm, aq);
                set::alias_columns(arm, list_copy(names)?, 0);
            }
            let qrte = rt_fetch(rti, read::query_rtable(a as usize as *mut c_void).cast())?
                .cast::<c_void>();
            set::alias_columns(qrte, names, 0);
            set::target_list(a as usize as *mut c_void, in_u64[6] as usize as *mut c_void);
            set::having(a, in_u64[7]);
            set::query_quals(a as usize as *mut c_void, 0);
            let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
            if !gep.is_null() {
                unsafe { *gep = in_u64[8] as *mut sift_pg_sys::List };
            }
            if c != 0 {
                set::group_clause(
                    a as usize as *mut c_void,
                    copy_object(q2[0] as usize as *mut c_void)? as usize as *mut c_void,
                );
                set::distinct_clause(a as usize as *mut c_void, 0);
                set::has_aggs(a as usize as *mut c_void, 1);
            }
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe fn sift_agg_cte_drop_restated_at(
    sl: *mut c_void,
    ctes: *mut c_void,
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
    unsafe { sift_agg_cte_drop_restated_at(sl, ctes, 2) }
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
    if q.is_null() || (nodes::query(q)[0] & 1) == 0 {
        return false;
    }
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(1, &up_ext_dispatch, q)
        })
    }
}
