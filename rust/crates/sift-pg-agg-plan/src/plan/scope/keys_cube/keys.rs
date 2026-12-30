use super::*;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf;
use core::ffi::c_void;
use sift_vec::scope_plan::keys_engine::KeyCountOkPureArgs;
/* ---- Keys engine (`agg_plan_scope_b.c`) ---- */
pub fn refuse_plan(p: *mut CScopePlan, why: *const c_char) {
    unsafe {
        if (*p).why.is_null() {
            (*p).why = why;
        }
    }
}
pub fn condition_text(
    p: *const CScopePlan,
    c: *mut sift_abi::PgNode,
    inner: bool,
    prefix: bool,
) -> Result<String, SiftError> {
    unsafe {
        let pl = &*p;
        let ptr = if inner {
            cat::deparse(c, u64::from(pl.leg.rel), u64::from(prefix))?
        } else {
            cat::deparse_planning(pl.root.cast(), c, u64::from(prefix))?
        };
        Ok((crate::guard::cstr_or_empty(ptr.cast::<c_char>())).to_owned())
    }
}
pub fn pairs_predicate_ok(p: *mut CScopePlan, rest: u64, inner: bool) -> Result<bool, SiftError> {
    let pl = unsafe { &*p };
    let pred = copy_obj((pl.leg.pred) as usize as u64)?;
    let target_varno = if inner {
        1u64
    } else {
        scope_pg::relation_base(pl.pairs.cast())?.0
    };
    let _ = cat::change_vars(pred, 1, target_varno)?;
    for cl in crate::plan::scope::pg_leaf::list_ptrs(rest) {
        if pred == 0 || nodes::implied(list_make1(cl)?, pred)? == 0 {
            let txt = condition_text(p, cl as usize as *mut sift_abi::PgNode, inner, true)?;
            let msg = cstr_to_pg(&format!("the scope relation has another condition: {txt}"))?;
            refuse_plan(p, msg);
            return Ok(false);
        }
    }
    if pred != 0 && (rest == 0 || nodes::implied(pred, rest)? == 0) {
        let ex = nodes::ands_explicit(pred)?;
        let txt = condition_text(p, ex, inner, false)?;
        let msg = cstr_to_pg(&format!(
            "the pairs of the scope are the rows of its unique btree that satisfy {txt}: the statement does not state it"
        ))?;
        refuse_plan(p, msg);
        return Ok(false);
    }
    Ok(true)
}
pub fn scan_by_key_bad_walk(
    pairs_relid: u32,
    kv: *mut sift_abi::PgNode,
    in_agg: bool,
    n: u64,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 1 {
        let v0 = scope_pg::variable(n, 0)?;
        return Ok(v0[0] as u32 == pairs_relid
            && v0[2] == 0
            && (in_agg || !expr_eq(n as usize as *mut sift_abi::PgNode, kv)?));
    }
    let next_in_agg = in_agg || matches!(t, 21 | 22 | 23);
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        if scan_by_key_bad_walk(pairs_relid, kv, next_in_agg, item)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn keys_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            100 => {
                let p = &*u2p::<CScopePlan>(a);
                if c == 0 {
                    out[0] = p.layout.member_col as u64;
                    out[1] = u64::from(p.spec.map_each)
                        | (u64::from(!p.leaf.is_null()) << 1)
                        | (u64::from(p.layout.has_dsets) << 2);
                } else {
                    let p_id = scope_pg::relation_base(p.pairs.cast())?.0 as i32;
                    let pairs_2hop = crate::plan::views::ScopePlanView::new(p)
                        .lookup_rels()
                        .iter()
                        .any(|lr| {
                            lr.rel != p.pairs
                                && scope_pg::relation_shape(lr.rel.cast())
                                    .and_then(|s| bms_is_member(p_id, s.1))
                                    .unwrap_or(false)
                        });
                    out[0] = scope_pg::relation_base(p.pairs.cast())?.1;
                    out[1] = (p.pairs_query) as usize as u64;
                    out[2] = if pairs_2hop {
                        0
                    } else {
                        scope_pg::relation_shape(p.pairs.cast())?.2
                    };
                    out[3] = u64::from(p.spec.key_type)
                        | ((p.leg.key as u16 as u64) << 32)
                        | (u64::from(p.spec.by_key) << 48)
                        | (u64::from(p.outer) << 49)
                        | (u64::from(p.route) << 50);
                }
            }
            101 => {
                let r = if c != 0 {
                    cat::tail::unfiltered_aggregate_kind(u2p(a))?
                } else {
                    cat::tail::aggregate_kind(u2p(a))?
                };
                out[..2].copy_from_slice(&[r.0, r.1]);
            }
            102 => out[0] = index_col(u2p(a), u2p(b))? as i64 as u64,
            103 => {
                let mut dk = 0u8;
                out[0] = scalar_dim(u2p(a), u2p(b), &mut dk)? as i64 as u64;
            }
            104 => out[0] = measure_of(u2p(a), u2p(b))? as i64 as u64,
            105 => {
                let coll_bad = (nodes::type_collatable(a)? & 1) != 0
                    && c != 0
                    && nodes::deterministic(c as u32 as u64)? == 0;
                let opf = cat::tail::type_operators(a, 0x200)?.0 as u32;
                out[0] = u64::from(
                    !coll_bad && opf != 0 && nodes::operator_strategy(b, u64::from(opf))? == 3,
                );
            }
            106 => {
                let scope = (*u2p::<CScopePlan>(a)).scope;
                let ops = &*scope.cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>();
                out[0] = u64::from(ops.key_codes.is_some_and(|f| f(b as u32, c as u32)));
            }
            107 => out[0] = pairs_attno(u2p(a), u2p(b))? as i64 as u64,
            108 => {
                let p = u2p::<CScopePlan>(a);
                let leg_key = (*p).leg.key;
                let vs = (nodes::pull_vars(b as usize as *mut sift_abi::PgNode)?) as usize as u64;
                for v in crate::plan::scope::pg_leaf::list_ptrs(vs) {
                    let att = if c != 0 {
                        scope_pg::variable(v, 0)?[1] as i16
                    } else {
                        pairs_attno(p, u2p(v))?
                    };
                    if att != leg_key {
                        out[0] = 1;
                        break;
                    }
                }
            }
            109 => out[0] = u64::from(pairs_predicate_ok(u2p(a), b, c != 0)?),
            110 => {
                let p = u2p::<CScopePlan>(a);
                let msg = match c {
                1 => c"the scope key is not bound by an equality or an IN list of constants or parameters".as_ptr(),
                2 => c"the scope key is bound more than once".as_ptr(),
                3 => {
                    let txt = condition_text(p, b as usize as *mut sift_abi::PgNode, false, true)?;
                    cstr_to_pg(&format!("the scope relation has another condition: {txt}"))?
                }
                _ => c"the sub-select over the scope relation has a condition outside it".as_ptr(),
            };
                refuse_plan(p, msg);
            }
            111 => {
                let p = &mut *u2p::<CScopePlan>(a);
                p.key_expr = u2p(b);
                p.spec.key_given = true;
                p.spec.key_array = c != 0;
            }
            112 => {
                let mut d = 0.0f64;
                if const_double(u2p(a), &mut d)? {
                    out[0] = 1;
                    out[1] = d.to_bits();
                }
            }
            113 => {
                let p = &*u2p::<CScopePlan>(a);
                if mm_test(&p.layout.bin_meas.w, c as u32) {
                    out[0] = 1;
                    out[1] = p.layout.bin_cut[c as usize][0].to_bits();
                    out[2] = p.layout.bin_cut[c as usize][1].to_bits();
                }
            }
            114 => {
                let p = &*u2p::<CScopePlan>(a);
                let r6 = scope_pg::planner_query(p.root.cast())?;
                let tlist = scope_pg::query_shape(r6.0)?[3];
                let gc = (r6.2) as usize as u64;
                if c == 0 {
                    let mut kv = core::ptr::null_mut::<sift_abi::PgNode>();
                    for item in crate::plan::scope::pg_leaf::list_ptrs(gc) {
                        let g = cat::sort_expression(item, tlist)?;
                        if key_var(p, g)? {
                            kv = g.cast();
                        }
                    }
                    out[0] = kv as usize as u64;
                    if !kv.is_null() {
                        let ckeys = if !p.key_expr.is_null()
                            && tag((p.key_expr) as usize as u64)? == 2
                        {
                            crate::plan::host::scope::summary::scope_const_keys(p.key_expr.cast())?
                                as u32
                        } else {
                            0
                        };
                        out[1] = u64::from(p.spec.key_array) | (u64::from(ckeys) << 8);
                        out[2] = (p.key_expr) as usize as u64;
                        out[3] = u64::from(p.spec.key_type);
                    }
                } else {
                    let upper = scope_pg::upper_targets(p.root.cast())?.0;
                    let pairs_id = scope_pg::relation_base(p.pairs.cast())?.0 as u32;
                    let kv = in_u64[0] as usize as *mut sift_abi::PgNode;
                    let mut bad = false;
                    for item in crate::plan::scope::pg_leaf::list_ptrs(gc) {
                        let g = cat::sort_expression(item, tlist)?;
                        if !key_var(p, g)?
                            && scan_by_key_bad_walk(pairs_id, kv, true, g as usize as u64)?
                        {
                            bad = true;
                            break;
                        }
                    }
                    if !bad {
                        let o_exprs = nodes::pathtarget_exprs(
                            scope_pg::relation_paths(b as usize as *mut sift_abi::PgNode)?.0,
                        )?;
                        let hv = nodes::grouppathextradata_havingqual(
                            in_u64[1] as usize as *mut sift_abi::PgNode,
                        )?;
                        let u_exprs = if !upper.is_null() {
                            nodes::pathtarget_exprs(upper as usize as u64)?
                        } else {
                            0
                        };
                        bad = scan_by_key_bad_walk(pairs_id, kv, false, o_exprs)?
                            || scan_by_key_bad_walk(pairs_id, kv, false, hv)?
                            || scan_by_key_bad_walk(pairs_id, kv, false, u_exprs)?;
                    }
                    out[0] = u64::from(!bad);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn pairs_col(p: *const CScopePlan, att: i16) -> Result<i16, SiftError> {
    let pl = unsafe { &*p };
    if pl.pairs_member_att != 0 {
        return Ok(if att == pl.pairs_member_att {
            pl.leg.member
        } else {
            0
        });
    }
    if pl.pairs_query.is_null() {
        return Ok(att);
    }
    let tl = scope_pg::query_shape(pl.pairs_query.cast())?[3];
    if att < 1 || i32::from(att) > list_len(tl)? {
        return Ok(0);
    }
    let te = list_nth(tl, i32::from(att) - 1)?;
    let ex = nodes::target_entry_fields(te)?.0;
    Ok(if tag(ex)? == 1 {
        scope_pg::variable(ex, 0)?[1] as i16
    } else {
        0
    })
}
pub fn pairs_attno(p: *const CScopePlan, v: *const sift_abi::PgNode) -> Result<i16, SiftError> {
    let pl = unsafe { &*p };
    let v0 = scope_pg::variable((v.cast_mut()) as usize as u64, 0)?;
    let pid = scope_pg::relation_base(pl.pairs.cast())?.0;
    if v0[0] == pid && v0[2] == 0 {
        pairs_col(p, v0[1] as i16)
    } else {
        Ok(0)
    }
}
pub fn key_var(p: *const CScopePlan, n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() || tag((n.cast_mut()) as usize as u64)? != 1 {
        return Ok(false);
    }
    Ok(pairs_attno(p, n)? == unsafe { (*p).leg.key })
}
pub fn key_count(p: *const CScopePlan, a: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ar = nodes::aggref_args_fields(a.cast_mut())?;
    if list_len(ar.0)? != 1 {
        return Ok(false);
    }
    let arg = nodes::target_entry_fields(list_nth(ar.0, 0)?)?.0;
    if arg == 0 {
        return Ok(false);
    }
    let kr = cat::tail::aggregate_kind(a.cast_mut())?;
    if kr.0 == 0 || kr.1 != 6 || !key_var(p, u2p(arg))? {
        return Ok(false);
    }
    let ty = expr_type_mod_coll(arg)?.0;
    let coll = (ar.2 >> 32) as u32;
    Ok((nodes::type_collatable(u64::from(ty))? & 1) == 0
        || coll == 0
        || nodes::deterministic(u64::from(coll))? != 0)
}
pub fn distinct_count(
    p: *mut CScopePlan,
    a: *const sift_abi::PgNode,
    g: *mut CSiftAggCall,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    let Some((slot, fc, vt, at)) = run_distinct_count(&h, p2u(p), p2u(a))? else {
        return Ok(false);
    };
    unsafe {
        let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        call.kind = 6;
        call.arg = plain_agg_col(slot, vt, 0);
        call.restype = at;
        call.fclause = fc;
        *g = call;
    }
    Ok(true)
}
pub fn key_count_ok(p: *const CScopePlan, nparts: i32) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        let cols = crate::guard::opt_slice(pl.spec.col, pl.spec.ncols.max(0) as usize);
        let aggs = crate::guard::opt_slice(pl.spec.agg, pl.spec.naggs.max(0) as usize);
        let mut ak = Vec::with_capacity(aggs.len());
        let mut af = Vec::with_capacity(aggs.len());
        let mut am = Vec::with_capacity(aggs.len());
        for a in aggs {
            ak.push(a.kind as i32);
            af.push(a.fclause);
            am.push(nodes::keymap_type(u64::from(a.arg.typid))? != 0);
        }
        let keys_bound = pl.spec.key_given || pl.spec.key_rel;
        let keys_listed = pl.spec.key_given && pl.spec.key_array;
        Ok(key_count_ok_pure(KeyCountOkPureArgs {
            cols,
            agg_kinds: &ak,
            agg_fclauses: &af,
            agg_is_keymap: &am,
            has_dim_usage: pl.spec.has_dim_usage,
            map_each: pl.spec.map_each,
            has_entity_month: pl.layout.has_entity_month,
            map_agg_mask: pl.spec.map_agg_mask,
            by_key: pl.spec.by_key,
            keys_bound,
            keys_listed,
            nparts,
        }))
    }
}
pub fn runtime_stable_expr(r: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let n = r;
    Ok(nodes::has_vars(n)? == 0
        && nodes::volatile(n)? == 0
        && nodes::subplans(n)? == 0
        && nodes::agg(n)? == 0)
}
pub fn key_bound(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let given = unsafe { (*p).spec.key_given };
    if !given {
        refuse_plan(
            p,
            c"the scope key is not bound by an equality or an IN list of constants or parameters"
                .as_ptr(),
        );
    }
    Ok(given)
}
pub fn key_filter(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    run_key_filter(&h, p2u(p))
}
pub fn case_count(
    a: *const sift_abi::PgNode,
    kind: u32,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let ar = nodes::aggref_args_fields(a.cast_mut())?;
    let arg = if list_len(ar.0)? == 1 {
        nodes::target_entry_fields(list_nth(ar.0, 0)?)?.0 as usize as *mut sift_abi::PgNode
    } else {
        core::ptr::null_mut()
    };
    if ar.1 != 0 || (kind != 1 && (kind != 2 || ar.2 as u32 != OID_INT8)) {
        return Ok(ptr::null());
    }
    let cr = cat::tail::case_count_predicate(arg, u64::from(kind == 2))?;
    if !cr.0.is_null()
        && tag((cr.1) as usize as u64)? == 2
        && scope_pg::constant((cr.1) as usize as u64, 0)?[0] == 0
    {
        Ok(cr.0)
    } else {
        Ok(ptr::null())
    }
}
pub fn bin_filter(
    p: *mut CScopePlan,
    n: *const sift_abi::PgNode,
    meas: *mut i32,
    mask: *mut i32,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    let Some((m, mk)) = run_bin_filter(&h, p2u(p), p2u(n))? else {
        return Ok(false);
    };
    unsafe {
        *meas = m;
        *mask = mk;
    }
    Ok(true)
}
pub fn scan_by_key_ok(
    p: *const CScopePlan,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgGroupPathExtra,
    by_key: &mut bool,
    key_var_out: &mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    let (ok, bk, kv) = run_scan_by_key_ok(&h, p2u(p), p2u(out), p2u(extra))?;

    *by_key = bk;
    *key_var_out = u2p(kv);

    Ok(ok)
}
pub unsafe extern "C" fn sift_agg_scope_bin_filter(
    p: *mut CScopePlan,
    n: *const c_void,
    meas: *mut c_int,
    mask: *mut c_int,
) -> bool {
    unsafe { scope_pg_call(false, || bin_filter(p, n.cast(), meas, mask)) }
}
pub unsafe extern "C" fn sift_agg_scope_runtime_stable_expr(r: *mut c_void) -> bool {
    unsafe { scope_pg_call(false, || runtime_stable_expr(r.cast())) }
}
/* ---- Route-match engine (`agg_plan_scope_a.c`) ---- */
pub fn rm_ext(
    legs_ptr: *mut CSiftScopeLeg,
    op: u32,
    a: *mut sift_abi::PgNode,
    b: u64,
    c: i32,
    _in_u64: &[u64],
    in_i32: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            101 | 102 | 104 | 105 | 106 => {
                let (mut k, mut why) = (0u64, ptr::null());
                out[0] = match op {
                    101 => u64::from(is_int_eq_op((a) as usize as u64)?),
                    102 => u64::from(plain_rel_rte(a, c, b as u32)?),
                    104 => u64::from(key_clause(
                        (a) as usize as u64,
                        c,
                        in_i32[0] as i16,
                        &mut k,
                    )?),
                    105 => u64::from(
                        (scope_pg::query_features(a)?.0 & 8) != 0
                            || nodes::query_reads_rls(a)? != 0,
                    ),
                    _ => {
                        (sift_agg_scope_match_two_paths(
                            a.cast_const().cast(),
                            u2p(b),
                            true,
                            &mut why,
                        )) as usize as u64
                    }
                };
                out[1] = k;
            }
            103 => {
                let mut all = true;
                for item_a in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(a.cast()) {
                    let cp = copy_obj(item_a as usize as u64)?;
                    let _ = cat::change_vars(cp, 1, c as u64)?;
                    let mut found = false;
                    for item in crate::plan::scope::pg_leaf::list_ptrs(b) {
                        if expr_eq(
                            item as usize as *mut sift_abi::PgNode,
                            cp as usize as *mut sift_abi::PgNode,
                        )? {
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        all = false;
                        break;
                    }
                }
                out[0] = u64::from(all);
            }
            107 => {
                let leg = &*a.cast::<CSiftScopeLeg>();
                out[0] = u64::from(leg.rel);
                out[1] = (leg.member as u16 as u64) | ((leg.key as u16 as u64) << 16);
                out[2] = (leg.pred) as usize as u64;
            }
            108 => {
                let r0 = scope_pg::range_entry(a)?.0;
                if (r0 & 0xF) != 6 {
                    out[0] = 0;
                } else {
                    let r2 = scope_pg::range_details(a)?;
                    let jtype = (r2.0 >> 8) as u32;
                    let av = r2.3;
                    if jtype != 0 || c > list_len(av)? {
                        out[0] = 1;
                    } else {
                        out[0] = 2;
                        out[1] = list_nth(av, c - 1)?;
                    }
                }
            }
            109 => {
                let q0 = scope_pg::query_shape(a)?;
                let q1 = scope_pg::query_clauses(a)?;
                let q2 = scope_pg::query_features(a)?;
                let base_ok = (q0[0] & 1) != 0
                    && (q2.0 & 8) == 0
                    && nodes::query_reads_rls(a)? == 0
                    && q1.0.is_null()
                    && q0[2] != 0;
                let agg_ok =
                    c == 0 || ((q2.0 & 1) == 0 && q2.1 == 0 && q2.2 == 0 && q1.2.is_null());
                out[0] = u64::from(base_ok && agg_ok);
            }
            110 => {
                let p = &mut *a.cast::<CScopePlan>();
                let owner = if p.summary.is_null() {
                    p.irel
                } else {
                    p.summary
                };
                let nlegs = crate::plan::host::scope::summary::scope_legs(
                    owner.cast(),
                    c as u64,
                    legs_ptr.cast(),
                )? as i32;
                let rte = if p.pairs.is_null() {
                    core::ptr::null_mut::<sift_abi::PgNode>()
                } else {
                    (rte_fetch(
                        p.root.cast(),
                        scope_pg::relation_base(p.pairs.cast())?.0 as u32,
                    )?)
                    .cast()
                };
                let ops = &*p
                    .scope
                    .cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>();
                if p.route
                    && !p.pairs.is_null()
                    && !p.pairs_raw.is_null()
                    && nlegs > 0
                    && !rte.is_null()
                    && ((scope_pg::range_entry(rte.cast())?.0 & 0xF) == 2
                        || !cte_query(p.root, rte.cast())?.is_null())
                    && crate::plan::host::scope::summary::spec_pairs_multiset(
                        owner.cast(),
                        c as u64,
                    )? == 0
                {
                    let lay_ok = if !p.summary.is_null() {
                        ops.derived_layout
                            .is_some_and(|f| f(p.irel.cast(), p.summary.cast(), &mut p.layout))
                    } else {
                        ops.layout
                            .is_some_and(|f| f(p.irel.cast(), c, &mut p.layout))
                    };
                    if lay_ok && fact_attno(p, p.layout.member_col)? == in_i32[0] as i16 {
                        let leg0 = &*legs_ptr;
                        let kt = cat::tail::attribute_type(u64::from(leg0.rel), leg0.key as u64)?[0]
                            as u32;
                        if is_int_type(kt) && ops.key_codes.is_some_and(|f| f(kt, kt)) {
                            out[0] = 1;
                            out[1] = (p.pairs_raw) as usize as u64;
                            out[2] = (legs_ptr.cast::<c_void>()) as usize as u64;
                            out[3] = nlegs as u64;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn any_sublink_lhs(sl: u64) -> Result<u64, SiftError> {
    let h = PgScopeHost::new(&|op, a, b, c, iu, ii, ib| {
        rm_ext(
            ptr::null_mut(),
            op,
            a as usize as *mut sift_abi::PgNode,
            b,
            c,
            iu,
            ii,
            ib,
        )
    });
    run_any_sublink_lhs(&h, sl)
}
pub fn route_match_query(
    p: *mut CScopePlan,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
    keys_out: *mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    let legs_ptr = legs.as_mut_ptr();
    let _ext = PgScopeHost::bind(|op, a, b, c, iu, ii, ib| {
        rm_ext(
            legs_ptr,
            op,
            a as usize as *mut sift_abi::PgNode,
            b,
            c,
            iu,
            ii,
            ib,
        )
    });
    let h = PgScopeHost::new(&_ext);
    if let Some(k) = run_route_match_query(
        &h,
        (p.cast::<c_void>()) as usize as u64,
        ord,
        fact_att,
        pairs_att,
    )? {
        unsafe { *keys_out = u2p(k) };
        return Ok(true);
    }
    Ok(false)
}
pub fn route_member_matches(
    p: *mut CScopePlan,
    dim: *const sift_abi::PgNode,
    fact_att: i16,
    ord_out: &mut i32,
) -> Result<bool, SiftError> {
    unsafe {
        let _ = crate::plan::host::scope::summary::scope_open(p.cast())?;
        let n = crate::plan::host::scope::summary::scope_count(p.cast())? as i32;
        let mut ok = false;
        let pl = &mut *p;
        let ops = &*pl
            .scope
            .cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>();
        for o in 0..n {
            let owner = if pl.summary.is_null() {
                pl.irel
            } else {
                pl.summary
            };
            let lay_ok = if !pl.summary.is_null() {
                ops.derived_layout
                    .is_some_and(|f| f(pl.irel.cast(), pl.summary.cast(), &mut pl.layout))
            } else {
                ops.layout
                    .is_some_and(|f| f(pl.irel.cast(), o, &mut pl.layout))
            };
            if !lay_ok
                || fact_attno(pl, pl.layout.member_col)? != fact_att
                || crate::plan::host::scope::summary::spec_pairs_multiset(owner.cast(), o as u64)?
                    != 0
            {
                continue;
            }
            let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
            let nlegs = crate::plan::host::scope::summary::scope_legs(
                owner.cast(),
                o as u64,
                legs.as_mut_ptr().cast(),
            )? as i32;
            let mut has_dim = false;
            if nlegs > 0 && !dim.is_null() && legs[0].rel != 0 {
                let drelids = scope_pg::relation_shape(dim.cast_mut())?.1;
                for r in crate::plan::scope::pg_leaf::bms_members(drelids) {
                    let rte = rte_fetch(pl.root.cast(), r as u32)?;
                    if (scope_pg::range_entry(rte)?.0 & 0xF) == 5
                        && scope_pg::range_relation(rte)?.0 as u32 == legs[0].rel
                    {
                        has_dim = true;
                    }
                }
            }
            if !has_dim {
                *ord_out = o;
                ok = true;
                break;
            }
        }
        let _ = crate::plan::host::scope::summary::scope_close(p.cast())?;
        Ok(ok)
    }
}
pub fn route_find(
    p: *mut CScopePlan,
    ix: *mut sift_abi::PgNode,
    fact_att: i16,
    summary: *mut u32,
    match_fn: unsafe extern "C" fn(*mut CScopePlan, *mut c_void) -> bool,
    arg: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        if !ix.is_null()
            && crate::plan::host::scope::summary::scope_index_usable(p.cast(), ix)? != 0
            && match_fn(p, arg.cast())
        {
            sift_pg_base::guard::write_opt(summary, 0);
            return Ok(true);
        }
        if !summary.is_null() {
            let scope_am = cat::tail::catalog_state()?.0 as u32;
            let fact = (*p).fact;
            let ixs = scope_pg::relation_size(fact.cast())?[2];
            for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
                let cand = item as usize as *mut sift_abi::PgNode;
                let ci = nodes::indexoptinfo_indexoid_fields(cand)?;
                let nkey = ((ci.2 >> 8) & 0xFFFF) as u16 as i16;
                let k0 = if nkey >= 1 {
                    nodes::indexoptinfo_indexkeys_fields(cand, 0)?.0 as i16
                } else {
                    0
                };
                if ci.1 as u32 == scope_am
                    && (nkey < 1 || k0 == 0 || k0 == fact_att)
                    && crate::plan::host::scope::summary::scope_candidate(
                        p.cast(),
                        fact.cast(),
                        cand,
                    )? != 0
                    && (*p).index == ix.cast()
                    && match_fn(p, arg.cast())
                {
                    *summary = ci.0 as u32;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub fn route_members(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    dim: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    fact_att: i16,
    ords: *mut c_int,
    summaries: *mut u32,
    cap: i32,
) -> Result<i32, SiftError> {
    unsafe {
        let guc = pg_leaf::guc_snapshot()?.0;
        if cap <= 0 || (guc & 1) == 0 {
            return Ok(0);
        }
        let f3 = scope_pg::relation_shape(fact)?;
        let f_id = scope_pg::relation_base(fact)?.0 as u32;
        if (f3.0 & 1) == 0 || !plain_table(rte_fetch(root.cast(), f_id)?)? {
            return Ok(0);
        }
        if !dim.is_null() {
            let d0 = scope_pg::relation_base(dim)?;
            let d3 = scope_pg::relation_shape(dim)?;
            if (d3.0 & 1) != 0
                && d0.1 == 0
                && (scope_pg::range_entry(rte_fetch(root.cast(), d0.0 as u32)?)?.0 & 0xF) == 5
            {
                return Ok(0);
            }
        }
        let (mut n, cap_u) = (0usize, cap as usize);
        let mut p: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
        p.scope = scope.cast();
        p.root = root;
        p.fact = fact.cast();
        p.index = ix.cast();
        p.route = true;
        let mut o_val = 0i32;
        if !ix.is_null()
            && crate::plan::host::scope::summary::scope_index_usable(
                (&raw const p).cast_mut().cast(),
                ix,
            )? != 0
            && route_member_matches(&mut p, dim, fact_att, &mut o_val)?
        {
            *ords.add(n) = o_val;
            *summaries.add(n) = 0;
            n += 1;
            if n >= cap_u {
                return Ok(n as i32);
            }
        }
        let scope_am = cat::tail::catalog_state()?.0 as u32;
        let ixs = scope_pg::relation_size(fact)?[2];
        for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
            let cand = item as usize as *mut sift_abi::PgNode;
            let ci = nodes::indexoptinfo_indexoid_fields(cand)?;
            let nkey = ((ci.2 >> 8) & 0xFFFF) as u16 as i16;
            let k0 = if nkey >= 1 {
                nodes::indexoptinfo_indexkeys_fields(cand, 0)?.0 as i16
            } else {
                0
            };
            let mut cp: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
            cp.scope = scope.cast();
            cp.root = root;
            cp.fact = fact.cast();
            cp.index = ix.cast();
            cp.route = true;
            if ci.1 as u32 == scope_am
                && (nkey < 1 || k0 == 0 || k0 == fact_att)
                && crate::plan::host::scope::summary::scope_candidate(
                    (&raw const cp).cast_mut().cast(),
                    fact,
                    cand,
                )? != 0
                && cp.index == ix.cast()
                && route_member_matches(&mut cp, dim, fact_att, &mut o_val)?
            {
                *ords.add(n) = o_val;
                *summaries.add(n) = ci.0 as u32;
                n += 1;
                if n >= cap_u {
                    break;
                }
            }
        }
        Ok(n as i32)
    }
}
#[derive(Debug)]
pub struct SiftAggScopeRouteMemberArgs {
    pub scope: *const sift_abi::handles::SiftScopeOps,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub fact: *mut sift_abi::HostRelOptInfo,
    pub dim: *mut sift_abi::HostRelOptInfo,
    pub ix: *mut sift_abi::HostIndexOptInfo,
    pub fact_att: i16,
    pub ord: *mut c_int,
    pub summary: *mut u32,
}
pub unsafe fn sift_agg_scope_route_member(
    SiftAggScopeRouteMemberArgs {
        scope,
        root,
        fact,
        dim,
        ix,
        fact_att,
        ord,
        summary,
    }: SiftAggScopeRouteMemberArgs,
) -> bool {
    let scope: *const sift_abi::PgNode = scope.cast();
    let fact: *mut sift_abi::PgNode = fact.cast();
    let dim: *mut sift_abi::PgNode = dim.cast();
    let ix: *mut sift_abi::PgNode = ix.cast();
    unsafe {
        scope_pg_call(false, || {
            Ok(route_members(scope, root, fact, dim, ix, fact_att, ord, summary, 1)? > 0)
        })
    }
}
